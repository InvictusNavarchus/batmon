//! SQLite storage for both tiers.
//!
//! Two databases, one implementation. They differ only in which migration ladder
//! they run and how long their rows live: `battery.db` keeps a downsampled
//! record forever, `debug.db` keeps every second for a rolling window.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, named_params};

use crate::cycles::compute_estimated_cycles;
use crate::migrations::{DEBUG_MIGRATIONS, HISTORICAL_MIGRATIONS, Migration, migrate};
use crate::types::{PowerState, Sample};

/// Anything that can go wrong opening or using a store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("could not create database directory {path}: {source}")]
    CreateDir {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("retention must keep at least one row, got {rows}")]
    InvalidRetention { rows: i64 },
}

type Result<T> = std::result::Result<T, StoreError>;

/// Which of the two databases a store is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Database {
    /// `battery.db` — permanent, downsampled, tracks long-term wear.
    Historical,
    /// `debug.db` — one row per second, pruned to a rolling window.
    Debug,
}

impl Database {
    fn migrations(self) -> &'static [Migration] {
        match self {
            Self::Historical => HISTORICAL_MIGRATIONS,
            Self::Debug => DEBUG_MIGRATIONS,
        }
    }

    /// The schema version this build migrates the database to.
    #[must_use]
    pub fn latest_version(self) -> u32 {
        self.migrations()
            .last()
            .map_or(0, |migration| migration.version)
    }
}

/// The schema version recorded in an existing database file.
///
/// Opens read-only, so it never creates, migrates, or otherwise changes the
/// file. [`None`] when there is no file at `path`.
pub fn recorded_version(path: &Path) -> Result<Option<u32>> {
    if !path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    Ok(Some(conn.pragma_query_value(
        None,
        "user_version",
        |row| row.get(0),
    )?))
}

/// Whether [`Store::open`] would migrate an existing database at `path`.
///
/// A missing file is not a migration: opening it creates a fresh database.
pub fn needs_migration(path: &Path, database: Database) -> Result<bool> {
    Ok(recorded_version(path)?.is_some_and(|version| version < database.latest_version()))
}

/// Every column written by [`Store::insert`], in schema order.
const INSERT_SQL: &str = "INSERT INTO samples (
    ts, charge_pct, status, power_state, energy_wh, energy_full_wh, energy_design_wh,
    power_w, voltage_v, voltage_design_v, cycle_count, estimated_cycle_count,
    battery_temp_c, health_pct, is_charging, is_present, time_to_empty_s, time_to_full_s,
    cpu_temp_c, gpu_temp_c, system_drive_temp_c, cpu_pct, mem_pct, top_processes,
    cpu_freq_mhz, gpu_pct, gpu_power_w, load1, boot_id, uptime_s,
    iowait_pct, procs_blocked, dirty_kb, psi_io_some, psi_io_full,
    psi_mem_some, psi_mem_full, ac_online, battery_health, battery_id
) VALUES (
    :ts, :charge_pct, :status, :power_state, :energy_wh, :energy_full_wh, :energy_design_wh,
    :power_w, :voltage_v, :voltage_design_v, :cycle_count, :estimated_cycle_count,
    :battery_temp_c, :health_pct, :is_charging, :is_present, :time_to_empty_s, :time_to_full_s,
    :cpu_temp_c, :gpu_temp_c, :system_drive_temp_c, :cpu_pct, :mem_pct, :top_processes,
    :cpu_freq_mhz, :gpu_pct, :gpu_power_w, :load1, :boot_id, :uptime_s,
    :iowait_pct, :procs_blocked, :dirty_kb, :psi_io_some, :psi_io_full,
    :psi_mem_some, :psi_mem_full, :ac_online, :battery_health, :battery_id
)";

/// An open, migrated connection to one of the databases.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (creating if needed), apply the PRAGMAs, and migrate.
    pub fn open(path: &Path, database: Database) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| StoreError::CreateDir {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        Self::from_connection(Connection::open(path)?, database)
    }

    /// An anonymous in-memory database. Tests get isolation by construction.
    pub fn open_in_memory(database: Database) -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?, database)
    }

    fn from_connection(conn: Connection, database: Database) -> Result<Self> {
        // WAL with synchronous=NORMAL is the whole reason a 1 Hz recorder costs
        // almost nothing: commits reach the kernel page cache without an fsync
        // per tick, and durability rides on WAL checkpoints and normal dirty
        // page writeback instead. A crash cannot corrupt the file; it can only
        // lose the last few seconds, which is an acceptable trade for a tool
        // whose alternative is wearing out the drive it is monitoring.
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA wal_autocheckpoint = 100;
             PRAGMA busy_timeout = 5000;",
        )?;

        migrate(&conn, database.migrations())?;
        Ok(Self { conn })
    }

    /// The most recently inserted row, or [`None`] on an empty database.
    ///
    /// Ordered by `id` rather than `ts` deliberately: `id` is the insertion
    /// order and cannot be perturbed by a clock step.
    pub fn latest(&self) -> Result<Option<Sample>> {
        let mut statement = self
            .conn
            .prepare("SELECT * FROM samples ORDER BY id DESC LIMIT 1")?;
        let mut rows = statement.query([])?;

        match rows.next()? {
            Some(row) => Ok(Some(sample_from_row(row)?)),
            None => Ok(None),
        }
    }

    /// Durable observed-cycle total, retained even after a pack's debug rows expire.
    pub fn cycles_for(&self, id: &str) -> Result<f64> {
        Ok(self
            .conn
            .query_row(
                "SELECT estimated_cycle_count FROM battery_cycles WHERE battery_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0.0))
    }

    /// Append a sample, reconciling its total with the durable pack ledger.
    /// Return the persisted total so the caller keeps the same baseline.
    pub fn insert(&self, sample: &Sample) -> Result<Option<f64>> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let total = match (&sample.battery_id, sample.estimated_cycle_count) {
            (Some(id), Some(total)) => Some(total.max(self.cycles_for(id)?)),
            _ => sample.estimated_cycle_count,
        };
        tx.execute(
            INSERT_SQL,
            named_params! {
                ":ts": sample.ts,
                ":battery_id": sample.battery_id,
                ":battery_health": sample.battery_health,
                ":ac_online": sample.ac_online,
                ":charge_pct": sample.charge_pct,
                ":status": sample.status,
                ":power_state": sample.power_state.as_str(),
                ":energy_wh": sample.energy_wh,
                ":energy_full_wh": sample.energy_full_wh,
                ":energy_design_wh": sample.energy_design_wh,
                ":power_w": sample.power_w,
                ":voltage_v": sample.voltage_v,
                ":voltage_design_v": sample.voltage_design_v,
                ":cycle_count": sample.cycle_count,
                ":estimated_cycle_count": total,
                ":battery_temp_c": sample.battery_temp_c,
                ":health_pct": sample.health_pct,
                ":is_charging": sample.is_charging,
                ":is_present": sample.is_present,
                ":time_to_empty_s": sample.time_to_empty_s,
                ":time_to_full_s": sample.time_to_full_s,
                ":cpu_temp_c": sample.cpu_temp_c,
                ":gpu_temp_c": sample.gpu_temp_c,
                ":system_drive_temp_c": sample.system_drive_temp_c,
                ":cpu_pct": sample.cpu_pct,
                ":mem_pct": sample.mem_pct,
                ":top_processes": sample.top_processes,
                ":cpu_freq_mhz": sample.cpu_freq_mhz,
                ":gpu_pct": sample.gpu_pct,
                ":gpu_power_w": sample.gpu_power_w,
                ":load1": sample.load1,
                ":boot_id": sample.boot_id,
                ":uptime_s": sample.uptime_s,
                ":iowait_pct": sample.iowait_pct,
                ":procs_blocked": sample.procs_blocked,
                ":dirty_kb": sample.dirty_kb,
                ":psi_io_some": sample.psi_io_some,
                ":psi_io_full": sample.psi_io_full,
                ":psi_mem_some": sample.psi_mem_some,
                ":psi_mem_full": sample.psi_mem_full,
            },
        )?;
        if let (Some(id), Some(total)) = (&sample.battery_id, total) {
            tx.execute(
                "INSERT INTO battery_cycles (battery_id, estimated_cycle_count) VALUES (?1, ?2)
                ON CONFLICT(battery_id) DO UPDATE SET estimated_cycle_count =
                max(battery_cycles.estimated_cycle_count, excluded.estimated_cycle_count)",
                rusqlite::params![id, total],
            )?;
        }
        tx.commit()?;
        Ok(total)
    }

    /// Integrate the cycle count against this database's own last row, then append.
    ///
    /// `sample` is taken by mutable reference because the computed count has to
    /// be visible to the caller. The daemon's one-shot path relies on it: it
    /// writes the same sample to both databases, and the value stored in the
    /// flight recorder is the one integrated here.
    ///
    /// Callers choose the authoritative store, then copy the integrated sample
    /// to the other tier without integrating across its older baseline.
    /// Returns the previous row, if there was one.
    pub fn insert_integrating_cycles(&self, sample: &mut Sample) -> Result<Option<Sample>> {
        let previous = self.latest()?;
        sample.estimated_cycle_count = Some(
            if previous.as_ref().map(|p| &p.battery_id) == Some(&sample.battery_id) {
                compute_estimated_cycles(sample, previous.as_ref())
            } else {
                match &sample.battery_id {
                    Some(id) => self.cycles_for(id)?,
                    None => 0.0,
                }
            },
        );
        if sample.battery_id.is_none()
            && previous
                .as_ref()
                .is_some_and(|p| p.battery_id.is_some() || p.estimated_cycle_count.is_none())
        {
            sample.estimated_cycle_count = None;
        }
        sample.estimated_cycle_count = self.insert(sample)?;
        Ok(previous)
    }

    /// Keep only the newest `rows` rows, returning how many older ones went.
    ///
    /// Counted in insertion order, never by age. Time in which nothing was
    /// recorded — the machine off or suspended — adds
    /// no rows and so pushes nothing out. Pruning by wall-clock age instead
    /// erased the run before a crash five minutes into the next boot, whenever
    /// the machine had stayed off longer than the window: exactly the rows a
    /// flight recorder exists to keep.
    pub fn retain_newest(&self, rows: i64) -> Result<usize> {
        // Zero would delete every row, and a negative count reaches SQLite as an
        // OFFSET it clamps to zero, keeping only one. Schedule validation rules
        // out both, but the guard belongs here too: this is the boundary where
        // the destructive statement is issued, and it is public.
        if rows <= 0 {
            return Err(StoreError::InvalidRetention { rows });
        }

        // The oldest row that survives: the `rows`-th newest.
        let boundary: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM samples ORDER BY id DESC LIMIT 1 OFFSET ?1",
                [rows - 1],
                |row| row.get(0),
            )
            .optional()?;

        // Fewer rows than the limit: nothing is past it yet.
        let Some(boundary) = boundary else {
            return Ok(0);
        };

        let removed = self
            .conn
            .execute("DELETE FROM samples WHERE id < ?1", [boundary])?;
        Ok(removed)
    }

    /// How many rows the table holds.
    #[cfg(test)]
    pub(crate) fn row_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM samples", [], |row| row.get(0))?)
    }

    /// Flush the write-ahead log into the main database file.
    ///
    /// Called on shutdown so a stopped daemon leaves a self-contained file
    /// rather than a `-wal` sidecar the next reader has to replay.
    pub fn checkpoint(&self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }
}

/// Rebuild a [`Sample`] from a row, repairing what older schema versions omitted.
///
/// Columns are addressed by name, never by position, so a schema change that
/// reorders them cannot silently shift every value one column to the left.
///
/// Two repairs matter, and both are the common case rather than an edge case.
/// `power_state` did not exist before schema version 6 and is NULL in the
/// overwhelming majority of historical rows, so it is re-derived from the
/// `status` string that was always recorded alongside it. `is_charging` and
/// `is_present` are stored as integers and become real booleans here.
///
/// Nullable measurements and unattributed cycle totals remain optional.
fn sample_from_row(row: &Row<'_>) -> rusqlite::Result<Sample> {
    let status: String = row.get::<_, Option<String>>("status")?.unwrap_or_default();

    let power_state = row
        .get::<_, Option<String>>("power_state")?
        .as_deref()
        .and_then(PowerState::parse_stored)
        .unwrap_or_else(|| PowerState::from_status(&status));

    Ok(Sample {
        ts: row.get::<_, Option<String>>("ts")?.unwrap_or_default(),
        charge_pct: row.get("charge_pct")?,
        ac_online: row.get("ac_online")?,
        battery_health: row.get("battery_health")?,
        battery_id: row.get("battery_id")?,
        status,
        power_state,
        energy_wh: row.get("energy_wh")?,
        energy_full_wh: row.get("energy_full_wh")?,
        energy_design_wh: row.get("energy_design_wh")?,
        power_w: row.get("power_w")?,
        voltage_v: row.get("voltage_v")?,
        voltage_design_v: row.get("voltage_design_v")?,
        cycle_count: row.get("cycle_count")?,
        estimated_cycle_count: row.get("estimated_cycle_count")?,
        battery_temp_c: row.get("battery_temp_c")?,
        health_pct: row.get("health_pct")?,
        is_charging: row.get::<_, Option<i64>>("is_charging")?.unwrap_or(0) != 0,
        is_present: row.get::<_, Option<i64>>("is_present")?.unwrap_or(0) != 0,
        time_to_empty_s: row.get("time_to_empty_s")?,
        time_to_full_s: row.get("time_to_full_s")?,
        cpu_temp_c: row.get("cpu_temp_c")?,
        gpu_temp_c: row.get("gpu_temp_c")?,
        system_drive_temp_c: row.get("system_drive_temp_c")?,
        cpu_pct: row.get("cpu_pct")?,
        mem_pct: row.get("mem_pct")?,
        top_processes: row.get("top_processes")?,
        cpu_freq_mhz: row.get("cpu_freq_mhz")?,
        gpu_pct: row.get("gpu_pct")?,
        gpu_power_w: row.get("gpu_power_w")?,
        load1: row.get("load1")?,
        iowait_pct: row.get("iowait_pct")?,
        procs_blocked: row.get("procs_blocked")?,
        dirty_kb: row.get("dirty_kb")?,
        psi_io_some: row.get("psi_io_some")?,
        psi_io_full: row.get("psi_io_full")?,
        psi_mem_some: row.get("psi_mem_some")?,
        psi_mem_full: row.get("psi_mem_full")?,
        boot_id: row.get("boot_id")?,
        uptime_s: row.get("uptime_s")?,
    })
}

#[cfg(test)]
mod tests;
