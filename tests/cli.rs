//! End-to-end tests of the shipped binary.
//!
//! Everything else tests the library. These run the actual executable, which is
//! the only way to cover argument parsing, the process exit code, logging setup
//! and the one-shot path — and the only thing that proves the artefact the
//! installer runs actually works.
//!
//! Battery, power-supply, and hwmon inputs are fixtures, and D-Bus is disabled.
//! Concurrent test processes must not contend on the host's physical sensors.
//! `/proc`, CPU sysfs, and DRM sysfs still use the host's readers.

// Values are read straight back out of SQLite, so exact comparison is the
// assertion rather than a floating-point hazard.
#![allow(clippy::float_cmp)]

use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use tempfile::TempDir;

#[path = "cli/cycles.rs"]
mod cycles;

/// The binary under test, as built by cargo for this integration test.
const BATMON: &str = env!("CARGO_BIN_EXE_batmon");

/// A home directory for the databases and a fixture battery to read.
fn environment() -> (TempDir, TempDir) {
    let home = TempDir::new().unwrap();
    let battery = TempDir::new().unwrap();

    for (attribute, value) in [
        ("type", "Battery"),
        ("status", "Discharging"),
        ("present", "1"),
        ("capacity", "72"),
        ("energy_now", "42000000"),
        ("energy_full", "58000000"),
        ("energy_full_design", "60000000"),
        ("power_now", "12500000"),
        ("voltage_now", "11900000"),
        ("voltage_min_design", "11550000"),
        ("cycle_count", "134"),
    ] {
        std::fs::write(battery.path().join(attribute), format!("{value}\n")).unwrap();
    }

    (home, battery)
}

fn batmon(home: &Path, battery: &Path) -> Command {
    let supplies = home.join("power_supply");
    let hwmon = home.join("hwmon");
    std::fs::create_dir_all(&supplies).unwrap();
    std::fs::create_dir_all(&hwmon).unwrap();

    let mut command = Command::new(BATMON);
    command
        .env("HOME", home)
        .env("BATMON_SYSFS_PATH", battery)
        .env("BATMON_POWER_SUPPLY_BASE", supplies)
        .env("BATMON_HWMON_BASE", hwmon)
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            format!("unix:path={}/no-system-bus", home.display()),
        )
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-session-bus", home.display()),
        )
        .env("BATMON_LOG", "batmon=info");
    command
}

fn database_dir(home: &Path) -> std::path::PathBuf {
    home.join(".local/share/batmon")
}

fn query<T: rusqlite::types::FromSql>(path: &Path, sql: &str) -> T {
    let connection = Connection::open(path).unwrap();
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn help_describes_the_available_modes() {
    let output = Command::new(BATMON).arg("--help").output().unwrap();

    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--oneshot"), "{help}");
    assert!(help.contains("flight recorder"), "{help}");
}

#[test]
fn version_is_reported() {
    let (home, battery) = environment();
    for flag in ["--version", "-V"] {
        let output = batmon(home.path(), battery.path())
            // Version reporting must not require Git or read a runtime checkout.
            .env("PATH", "")
            .current_dir(home.path())
            .arg(flag)
            .output()
            .unwrap();

        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("batmon {}\n", env!("BATMON_BUILD_VERSION"))
        );
        assert!(!database_dir(home.path()).exists());
    }
}

#[test]
fn an_unknown_flag_is_rejected() {
    let output = Command::new(BATMON).arg("--nonsense").output().unwrap();

    assert!(
        !output.status.success(),
        "unknown flags must not be ignored"
    );
}

#[test]
fn oneshot_creates_both_databases_and_records_one_sample() {
    let (home, battery) = environment();

    let output = batmon(home.path(), battery.path())
        .arg("--oneshot")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let databases = database_dir(home.path());
    let historical = databases.join("battery.db");
    let debug = databases.join("debug.db");

    assert_eq!(
        query::<i64>(&historical, "PRAGMA user_version"),
        13,
        "history must be migrated to the shipped schema"
    );
    assert_eq!(query::<i64>(&debug, "PRAGMA user_version"), 11);

    assert_eq!(query::<i64>(&historical, "SELECT count(*) FROM samples"), 1);
    assert_eq!(query::<i64>(&debug, "SELECT count(*) FROM samples"), 1);
    // Empty sensor and supply fixtures must not leak host readings into samples.
    assert_eq!(
        query::<i64>(
            &debug,
            "SELECT cpu_temp_c IS NULL AND gpu_temp_c IS NULL AND system_drive_temp_c IS NULL
             AND nvme_unverified_temp_c IS NULL AND gpu_power_w IS NULL
             AND ac_online IS NULL FROM samples"
        ),
        1
    );
}

#[test]
fn oneshot_records_the_battery_it_was_pointed_at() {
    let (home, battery) = environment();

    batmon(home.path(), battery.path())
        .arg("--oneshot")
        .status()
        .unwrap();

    let historical = database_dir(home.path()).join("battery.db");

    assert_eq!(
        query::<f64>(&historical, "SELECT charge_pct FROM samples"),
        72.0
    );
    assert_eq!(
        query::<String>(&historical, "SELECT status FROM samples"),
        "Discharging"
    );
    assert_eq!(
        query::<String>(&historical, "SELECT power_state FROM samples"),
        "discharging"
    );
    assert_eq!(
        query::<i64>(&historical, "SELECT cycle_count FROM samples"),
        134
    );
    assert_eq!(
        query::<f64>(&historical, "SELECT energy_design_wh FROM samples"),
        60.0
    );
    // 58 of 60 Wh remaining capacity.
    assert!((query::<f64>(&historical, "SELECT health_pct FROM samples") - 96.67).abs() < 0.01);
}

#[test]
fn oneshot_captures_a_usable_utilisation_figure() {
    // The whole reason one-shot samples twice: a single reading of a monotonic
    // counter cannot yield a rate, and the installer uses this to prove the
    // machine works.
    let (home, battery) = environment();

    batmon(home.path(), battery.path())
        .arg("--oneshot")
        .status()
        .unwrap();

    let debug = database_dir(home.path()).join("debug.db");
    let cpu_pct: Option<f64> = query(&debug, "SELECT cpu_pct FROM samples");

    assert!(cpu_pct.is_some(), "utilisation must not be null");
}

#[test]
fn oneshot_is_idempotent_and_appends() {
    let (home, battery) = environment();

    for _ in 0..3 {
        assert!(
            batmon(home.path(), battery.path())
                .arg("--oneshot")
                .status()
                .unwrap()
                .success()
        );
    }

    let historical = database_dir(home.path()).join("battery.db");
    assert_eq!(query::<i64>(&historical, "SELECT count(*) FROM samples"), 3);
    assert_eq!(query::<i64>(&historical, "PRAGMA user_version"), 13);
}

#[test]
fn oneshot_never_moves_the_flight_recorder_cycle_count_backwards() {
    use batmon::db::{Database, Store};
    use batmon::types::{PowerState, Sample};

    let (home, battery) = environment();
    let databases = database_dir(home.path());
    std::fs::create_dir_all(&databases).unwrap();

    // The state a running daemon leaves: the flight recorder has integrated
    // past the last downsampled history row.
    let seed = |count: f64| Sample {
        ts: "2026-09-06T00:00:00.000Z".to_owned(),
        charge_pct: Some(72.0),
        status: "Discharging".to_owned(),
        power_state: PowerState::Discharging,
        energy_wh: Some(42.0),
        energy_full_wh: Some(58.0),
        energy_design_wh: Some(60.0),
        estimated_cycle_count: Some(count),
        is_present: true,
        ..Sample::default()
    };
    Store::open(&databases.join("debug.db"), Database::Debug)
        .unwrap()
        .insert(&seed(1.500))
        .unwrap();
    Store::open(&databases.join("battery.db"), Database::Historical)
        .unwrap()
        .insert(&seed(1.400))
        .unwrap();

    assert!(
        batmon(home.path(), battery.path())
            .arg("--oneshot")
            .status()
            .unwrap()
            .success()
    );

    let debug_count: f64 = query(
        &databases.join("debug.db"),
        "SELECT estimated_cycle_count FROM samples ORDER BY id DESC LIMIT 1",
    );
    assert!(
        debug_count >= 1.5,
        "flight recorder count regressed to {debug_count}; it adopted the history baseline"
    );

    let history_count: f64 = query(
        &databases.join("battery.db"),
        "SELECT estimated_cycle_count FROM samples ORDER BY id DESC LIMIT 1",
    );
    assert!(
        history_count >= 1.4,
        "history count regressed to {history_count}"
    );
}

#[test]
fn an_absent_battery_exits_cleanly_without_creating_databases() {
    let home = TempDir::new().unwrap();
    let absent = Path::new("/nonexistent/batmon/BAT0");

    let output = batmon(home.path(), absent)
        .arg("--oneshot")
        .output()
        .unwrap();

    assert!(output.status.success(), "an absent battery is not an error");
    assert!(
        !database_dir(home.path()).join("battery.db").exists(),
        "nothing to record means nothing to create"
    );
}

#[test]
fn the_daemon_records_on_a_cadence_and_stops_on_sigterm() {
    let (home, battery) = environment();

    let mut child = batmon(home.path(), battery.path()).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3_500));

    let terminated = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(terminated.success());

    let status = child.wait().unwrap();
    assert!(status.success(), "a terminated daemon must exit cleanly");

    let databases = database_dir(home.path());
    let debug = databases.join("debug.db");

    let rows: i64 = query(&debug, "SELECT count(*) FROM samples");
    assert!(
        (3..=5).contains(&rows),
        "expected roughly one row per second, got {rows}"
    );

    // History is seeded on the first tick and not written again for a minute.
    assert_eq!(
        query::<i64>(
            &databases.join("battery.db"),
            "SELECT count(*) FROM samples"
        ),
        1
    );

    // A clean shutdown checkpoints, so no write-ahead log is left behind.
    assert!(
        !databases.join("debug.db-wal").exists(),
        "shutdown should have checkpointed the write-ahead log"
    );
}

#[test]
fn daemon_ticks_stay_on_a_one_second_cadence() {
    /// Milliseconds since midnight, from a fixed-width `toISOString` stamp.
    fn clock_ms(ts: &str) -> i64 {
        let field = |range: std::ops::Range<usize>| ts[range].parse::<i64>().unwrap();
        let (hours, minutes, seconds, millis) =
            (field(11..13), field(14..16), field(17..19), field(20..23));
        ((hours * 60 + minutes) * 60 + seconds) * 1_000 + millis
    }

    /// Gap between two stamps, in milliseconds.
    ///
    /// The sampled window is a few seconds, so a negative difference can only
    /// mean it straddled midnight UTC — otherwise this test would fail once a
    /// day for a run that started just before it.
    fn gap_ms(earlier: &str, later: &str) -> i64 {
        const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
        let gap = clock_ms(later) - clock_ms(earlier);
        if gap < 0 { gap + DAY_MS } else { gap }
    }

    let (home, battery) = environment();

    let mut child = batmon(home.path(), battery.path()).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(4_500));
    Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    child.wait().unwrap();

    let debug = database_dir(home.path()).join("debug.db");
    let connection = Connection::open(&debug).unwrap();
    let stamps: Vec<String> = connection
        .prepare("SELECT ts FROM samples ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();

    assert!(
        stamps.len() >= 3,
        "not enough samples to judge cadence: {stamps:?}"
    );

    let mut gaps: Vec<i64> = stamps.windows(2).map(|p| gap_ms(&p[0], &p[1])).collect();
    gaps.sort_unstable();
    let median = gaps[gaps.len() / 2];

    // The median rather than every gap. A loop that sleeps for an interval
    // rather than toward a deadline walks its whole distribution forward by the
    // cost of each tick — measured against the TypeScript daemon over six
    // hours, that cost it 113 samples, roughly 7.5 minutes of coverage a day.
    // A single overrun on a loaded machine is legitimate behaviour the daemon
    // logs and resynchronises from, and must not fail this.
    assert!(
        (950..=1_050).contains(&median),
        "median interval {median} ms is not a one-second cadence: {gaps:?}"
    );
}

/// Hold the daemon lock in this test process, as a running daemon would.
fn hold_daemon_lock(home: &Path) -> batmon::lock::LockHandle {
    match batmon::lock::LockOutcome::acquire(&database_dir(home).join("batmon.lock")).unwrap() {
        batmon::lock::LockOutcome::Acquired(handle) => handle,
        batmon::lock::LockOutcome::AlreadyRunning { .. } => panic!("lock already held"),
    }
}

#[test]
fn oneshot_refuses_to_migrate_under_a_running_daemon() {
    use batmon::migrations::{HISTORICAL_MIGRATIONS, migrate};

    let (home, battery) = environment();
    let historical = database_dir(home.path()).join("battery.db");
    std::fs::create_dir_all(database_dir(home.path())).unwrap();
    let older = HISTORICAL_MIGRATIONS.len() - 1;
    migrate(
        &Connection::open(&historical).unwrap(),
        &HISTORICAL_MIGRATIONS[..older],
    )
    .unwrap();

    let lock = hold_daemon_lock(home.path());
    let output = batmon(home.path(), battery.path())
        .arg("--oneshot")
        .output()
        .unwrap();

    assert!(!output.status.success(), "must not migrate under a daemon");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("needs a schema migration"), "{stderr}");
    assert!(
        stderr.contains(&format!("PID {}", std::process::id())),
        "{stderr}"
    );
    assert_eq!(
        query::<i64>(&historical, "PRAGMA user_version"),
        i64::try_from(older).unwrap()
    );
    assert_eq!(query::<i64>(&historical, "SELECT count(*) FROM samples"), 0);

    // Once the daemon is gone, the one-shot takes the lock and migrates.
    drop(lock);
    let output = batmon(home.path(), battery.path())
        .arg("--oneshot")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        query::<i64>(&historical, "PRAGMA user_version"),
        i64::try_from(HISTORICAL_MIGRATIONS.len()).unwrap()
    );
    assert_eq!(query::<i64>(&historical, "SELECT count(*) FROM samples"), 1);
}

#[test]
fn oneshot_still_records_beside_a_running_daemon_when_nothing_needs_migrating() {
    let (home, battery) = environment();
    let first = batmon(home.path(), battery.path())
        .arg("--oneshot")
        .output()
        .unwrap();
    assert!(first.status.success());

    let _lock = hold_daemon_lock(home.path());
    let output = batmon(home.path(), battery.path())
        .arg("--oneshot")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let debug = database_dir(home.path()).join("debug.db");
    assert_eq!(query::<i64>(&debug, "SELECT count(*) FROM samples"), 2);
}

/// A one-shot environment whose historical database is one version behind.
fn outdated_history(home: &Path) -> (std::path::PathBuf, usize) {
    use batmon::migrations::{HISTORICAL_MIGRATIONS, migrate};

    let historical = database_dir(home).join("battery.db");
    std::fs::create_dir_all(database_dir(home)).unwrap();
    let older = HISTORICAL_MIGRATIONS.len() - 1;
    let conn = Connection::open(&historical).unwrap();
    migrate(&conn, &HISTORICAL_MIGRATIONS[..older]).unwrap();
    conn.execute("INSERT INTO samples (ts) VALUES ('before-upgrade')", [])
        .unwrap();
    (historical, older)
}

#[test]
fn migrating_backs_up_the_old_databases_first() {
    let (home, battery) = environment();
    let (historical, older) = outdated_history(home.path());

    let output = batmon(home.path(), battery.path())
        .arg("--oneshot")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snapshots: Vec<_> =
        std::fs::read_dir(database_dir(home.path()).join("backups/pre-migration"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
    assert_eq!(snapshots.len(), 1, "{snapshots:?}");
    let copy = snapshots[0].join("battery.db");
    assert_eq!(
        query::<i64>(&copy, "PRAGMA user_version"),
        i64::try_from(older).unwrap()
    );
    assert_eq!(
        query::<String>(&copy, "SELECT ts FROM samples"),
        "before-upgrade"
    );
    // The live database moved on; the snapshot did not.
    assert_eq!(query::<i64>(&historical, "SELECT count(*) FROM samples"), 2);

    // A later run with nothing to migrate takes no further snapshot.
    let again = batmon(home.path(), battery.path())
        .arg("--oneshot")
        .output()
        .unwrap();
    assert!(again.status.success());
    let count = std::fs::read_dir(database_dir(home.path()).join("backups/pre-migration"))
        .unwrap()
        .count();
    assert_eq!(count, 1);
}

#[test]
fn a_failed_backup_leaves_the_databases_unmigrated() {
    let (home, battery) = environment();
    let (historical, older) = outdated_history(home.path());
    // A file where the snapshot directory belongs makes the backup fail.
    std::fs::create_dir_all(database_dir(home.path()).join("backups")).unwrap();
    std::fs::write(
        database_dir(home.path()).join("backups/pre-migration"),
        "in the way",
    )
    .unwrap();

    let output = batmon(home.path(), battery.path())
        .arg("--oneshot")
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("backing up the databases"), "{stderr}");
    assert_eq!(
        query::<i64>(&historical, "PRAGMA user_version"),
        i64::try_from(older).unwrap()
    );
    assert_eq!(query::<i64>(&historical, "SELECT count(*) FROM samples"), 1);
    assert!(!database_dir(home.path()).join("debug.db").exists());
}

#[test]
fn oneshot_does_not_create_databases_while_another_process_holds_the_lock() {
    let (home, battery) = environment();
    std::fs::create_dir_all(database_dir(home.path())).unwrap();

    let _lock = hold_daemon_lock(home.path());
    let output = batmon(home.path(), battery.path())
        .arg("--oneshot")
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("does not exist yet"), "{stderr}");
    assert!(!database_dir(home.path()).join("battery.db").exists());
    assert!(!database_dir(home.path()).join("debug.db").exists());
}
