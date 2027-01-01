# Changelog

Notable changes to batmon, newest first. Each version's section is published
verbatim as its GitHub release notes, so write entries for someone upgrading,
not for someone reading the diff — lead with anything that changes behaviour.
How to write entries and cut a release: [docs/releasing.md](docs/releasing.md).

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Sections up to v0.8.2 were rewritten into this format from the original
release notes; v0.3.0 and earlier had none.

## [Unreleased]

## [0.11.0] - 2027-01-01

**Upgrading from v0.10.1.** Queries that use `nvme_temp_c` will fail after the
upgrade. Use `system_drive_temp_c` for new readings. batmon backs up and
migrates your existing databases automatically.

### Changed

- **Behaviour change:** the `nvme_temp_c` column is now
  `nvme_unverified_temp_c`. Its values are kept, but on machines with several
  NVMe drives they may come from any of them. New rows leave it empty.
- `batmon-plot` shows the system drive instead of the old NVMe readings, so that
  line starts when you upgrade.

### Added

- `system_drive_temp_c` records the temperature of the drive holding `/`,
  including through LUKS and LVM. SATA drives work when the kernel's `drivetemp`
  module is loaded. It is `NULL` when the drive cannot be determined or `/`
  spans several drives through LVM or RAID. For a multi-device Btrfs root, it is
  the one drive Linux lists as the mount source.

### Fixed

- On machines with several NVMe drives, batmon recorded whichever one the kernel
  listed first. That could be a drive you were not using, and could change
  between boots.

## [0.10.1] - 2026-12-22

### Changed

- **Behaviour change:** thermal anomaly alerts now appear as "Warning: Thermal
  Anomaly", use the desktop's normal pop-up timeout, and are logged to the
  journal as warnings.

### Fixed

- Critical low-battery and battery-overheating pop-ups could stay on screen
  after their conditions cleared.

## [0.10.0] - 2026-11-28

**Upgrading from v0.8.4.** Re-run the installer to upgrade. When recording
starts, batmon backs up and migrates your existing databases automatically.

### Added

- Optional `batmon-plot` helper, bundled with releases and installed beside the
  daemon. Uses uv-managed Seaborn and Matplotlib to create PNG reports of
  temperature, power, and utilization over hours or days from read-only SQLite
  queries. Preserves missing readings and recording gaps. Python and plotting
  packages are needed only when using the helper. Labels use system-local time
  by default, respecting `TZ` and daylight-saving transitions. Use
  `--timezone UTC` or a named zone such as `Asia/Jakarta` to override the display.
  Queries and stored timestamps use UTC.
- Battery identity and persistent observed cycle totals per identifiable pack.
  Replacements start their own totals. Returning packs resume their totals and
  skip energy differences across the replacement. These totals reflect cycles
  observed since monitoring began. Per-pack attribution requires readable
  manufacturer and model data and a usable serial number. Legacy unidentified
  cycle history stays separate.
- Raw battery fault status (`battery_health`), separate from capacity wear.
- External power connection (`ac_online`) is recorded independently of the
  battery charging state, where the kernel exposes adapter status.
- `batmon --version` includes the build's Git commit and marks builds with
  changes to tracked files as dirty, distinguishing local development builds
  that share a package version. Builds without Git metadata report `unknown`.
- **Behaviour change:** when an existing database needs a schema migration,
  batmon copies every database it finds into one snapshot under
  `~/.local/share/batmon/backups/pre-migration/`. It keeps the new snapshot and
  up to two older ones. Manual backups outside that directory are untouched.
  If the backup fails, for example because the disk is full, batmon exits
  before migrating or recording. The service retries every few seconds. The
  README describes how to restore a snapshot.

### Changed

- **Behaviour change:** updates preserve service enablement, masks, and
  drop-ins, and restart only an active, unmasked collector after atomically
  replacing the executable. A fresh install enables and starts recording by
  default. Pass `--no-enable` to skip activation on a fresh install or `--enable`
  to enable and start the service explicitly. The installer checks the binary
  with `--version` and aborts before replacement if the systemd load-state query
  fails. To record before login and after logout, configure user lingering
  separately.
- Re-running the installer updates to the latest stable release, including when
  run from a source checkout. Local compilation now requires `--build` and uses
  the committed dependency lockfile.
- Legacy timer installations require an explicit cutover before installing the
  daemon, including timers in other user-unit search directories. Removal
  reports service-stop failures before deleting installed files.
  Confirmed absent, inactive units do not block removal of legacy or partial
  installations; manager-query and genuine stop failures still abort cleanup.
- **Behaviour change:** when the daemon holds the lock, `batmon --oneshot`
  records only if both databases exist and are up to date. If a database is
  missing, it exits and asks you to retry in a moment. If a database needs a
  migration, it exits and asks you to restart the service before retrying.

### Fixed

- A migration step that failed partway could leave a partly changed schema
  behind. Each step now applies completely or not at all.
- One-shot recording no longer counts unobserved discharge across a battery
  reading gap recorded by the daemon. Historical totals use the flight
  recorder's cycle result, preserving gaps and identity uncertainty across
  restarts.

- Historical-store read/write failures no longer interrupt a healthy flight
  recorder or make it forget a recorded gap in battery energy readings.

- Legacy missing observed-cycle baselines initialize to zero during the identity
  schema upgrade so unidentified packs can resume estimation. Later identity
  uncertainty remains unknown across restarts.

- Battery read failures no longer interrupt system telemetry. Missing battery
  measurements remain unknown instead of appearing as zero or 100% health.
  Cycle integration pauses across missing energy or source readings. Existing
  rows retain their historical zero/100% defaults; they are not repaired.

- Custom binary directories are now used consistently by the service, subsequent
  updates, and the installed `batmon-uninstall` command. Uninstalling no longer
  requires keeping a source checkout, and preserves the databases.
- Release downloads require a valid SHA-256 checksum before replacing the
  installed binary. The installer fetches the archive and checksum from the
  same resolved release tag, even if a new release appears mid-download.

## [0.8.4] - 2026-11-01

**Upgrading:** databases migrate automatically on first start.

### Added

- Linux Pressure Stall Information (PSI) memory pressure telemetry in the flight
  recorder and historical databases:
  - `psi_mem_some` and `psi_mem_full`: 10-second rolling averages from Linux
    Pressure Stall Information (`/proc/pressure/memory`), falling back to `None`
    on kernels built without `CONFIG_PSI`.

## [0.8.3] - 2026-10-03

**Upgrading:** databases migrate automatically on first start.

### Added

- Storage stall and I/O pressure telemetry in the flight recorder and
  historical databases (#16):
  - `iowait_pct`: CPU time spent waiting on disk I/O, separated from idle time
    in `/proc/stat`.
  - `procs_blocked`: count of processes currently waiting for I/O (`nr_iowait`).
  - `dirty_kb`: uncommitted dirty writeback memory from `/proc/meminfo`.
  - `psi_io_some` and `psi_io_full`: 10-second rolling averages from Linux
    Pressure Stall Information (`/proc/pressure/io`), falling back to `None` on
    kernels built without `CONFIG_PSI`.

## [0.8.2] - 2026-09-10

### Changed

- **Behaviour change:** `debug.db` now keeps the last 6 hours of *recording*
  rather than the last 6 hours of wall-clock time. Downtime (power-off,
  suspend, unreadable battery) no longer ages data out, so the run-up to a
  crash survives a long power-off — but rows, including `top_processes`, can
  now be older than 6 hours. (#15)

## [0.8.1] - 2026-09-07

### Fixed

- Unreadable or empty sysfs readings are treated as unknown instead of `0` or
  `false` (#14). Before this:
  - an unreadable `capacity` or `energy_full` could raise a false
    "CRITICAL: Battery Low" or "Battery health at 0.0%" alert;
  - an unreadable `energy_full_design` could reset the accumulated cycle count
    to zero, and an unreadable `energy_now` could add phantom cycles;
  - an empty hwmon file read as 0 °C and could clear an active thermal alert;
  - a transient unreadable `present` could clear active alert latches.
- Flight-recorder pruning could stop while the battery was unreadable or
  absent; it now runs on every tick.
- Unreadable sysfs values were logged every second; they are now logged once
  per episode.
- A reinserted battery could inherit a stale UPower time-to-empty estimate;
  estimates are dropped when readings stop.

## [0.8.0] - 2026-09-07

### Added

- One-line install: `install.sh` detects `x86_64` or `aarch64` and downloads a
  precompiled static musl binary, so installing no longer needs a Rust
  toolchain. Each release ships its binaries with SHA-256 checksums.
- Only one daemon runs at a time. A second instance finds the lock
  (`batmon.lock`), reports the PID of the running one, and exits with an
  error. (#12)

### Changed

- `install.sh` stops a running `batmon` service before replacing the binary,
  so an upgrade cannot race the daemon for the database.

## [0.7.0] - 2026-09-07

batmon is now a native Rust binary, replacing the TypeScript/Bun
implementation. The goal is the observer principle: measuring the system must
not meaningfully perturb it. Existing databases carry over unchanged.

**Upgrading:** re-run `./install.sh` (building needs a Rust toolchain). It
installs the binary to `~/.local/bin/batmon`, removes the old TypeScript
sources from `~/.local/share/batmon`, keeps both databases, and updates
`batmon.service`. Bun and Node are no longer needed.

### Changed

- Median memory drops from 28.4 MB to 6.6 MB, and threads from ~15 to 6.
- Ticks are deadline-scheduled, removing ~7.5 minutes a day of cumulative
  drift.
- hwmon sensor paths are cached after the first probe, with an automatic
  rescan if a device drops or a driver loads late (e.g. `k10temp`).
- Notifications replace the previous bubble of their kind instead of stacking.
- UPower reads time out after 2 s and fall back to internal arithmetic, so a
  stalled UPower no longer blocks sampling.
- If the notification daemon is not up yet at boot, alerts go to the journal
  and the connection is retried.

### Removed

- The Bun/Node runtime dependency, and the `busctl` and `notify-send`
  subprocess calls (~1,440 forks a day). batmon talks to D-Bus directly.

### Fixed

- Removing or swapping the battery could count the missing capacity as
  discharge; the cycle count now carries forward.
- NaN or infinite sensor readings could raise a false 0% critical alert or slip
  past threshold checks.

## [0.6.0] - 2026-09-06

**Upgrading:** databases migrate automatically on first start. If you run the
systemd service:

```bash
git pull
bun run install-service
systemctl --user restart batmon
```

### Added

- A thermal anomaly alert fires when the CPU stays above 75 °C while load and
  CPU usage are low — an early warning for a failing fan, dried thermal paste
  or a clogged heatsink.
- Every sample records the kernel `boot_id` and monotonic uptime, so history
  can be told apart across reboots.
- On Btrfs, `install.sh` marks the database directory No-CoW (`chattr +C`) to
  avoid write amplification, fragmentation and erratic WAL checkpoint latency,
  and warns if the filesystem refuses.
- A standalone binary build (`npm run build`, via `bun build --compile`) that
  runs without a system-wide Bun.
- `BATMON_POWER_SUPPLY_BASE` overrides the power-supply sysfs path.

### Changed

- **Behaviour change:** low and critical battery alerts fire only while
  discharging, never while plugged in. Power state is now `charging`,
  `discharging` or `unknown` instead of a boolean, with statuses such as
  `Not charging` and `Full` mapped explicitly.
- Alerts need 3 consecutive samples past a threshold before firing, filtering
  out momentary spikes and electrical noise.
- CPU temperature alerts no longer depend on whether the battery is charging.
- Cycle deltas are computed against the previous 1-second sample instead of
  the 60-second history, capturing short bursts.
- UPower queries are rate-limited so they cannot stall the 1-second loop.
- Flight-recorder pruning uses an indexed timestamp cutoff instead of a full
  table scan.

### Fixed

- The cycle counter could freeze at low power draw (below ~10.8 W on a 60 Wh
  battery), because intermediate deltas were rounded to 4 decimal places. Full
  precision is now kept.
- A reboot or clock adjustment could create a false cycle spike; a change of
  `boot_id` or a drop in uptime now resets the reference sample.
- An AC-only desktop or a disconnected battery could be logged as a phantom
  battery; presence now requires the sysfs battery directory to exist.
- One-shot `batmon` reported zero CPU and process activity; it now samples
  twice, 500 ms apart.
- Power-state rows written by older versions could be misread; they are mapped
  through the new three-state model.
- A migration could fail when the table it renames to already existed.

## [0.5.0] - 2026-08-31

**Upgrading:** `lm-sensors` is no longer needed.

### Added

- The battery is discovered under `/sys/class/power_supply` instead of being
  assumed to be `BAT0`, preferring internal batteries over peripherals such as
  wireless mice. Works with `BAT1`, `macsmc-battery`, `bat.0@aux:1` and other
  vendor names.

### Changed

- **Behaviour change:** alerts use hysteresis. Once fired, an alert re-arms
  only after the reading moves back past a deadband (charge %, battery and CPU
  temperature, battery health), ending notification storms around a
  threshold. Critical alerts suppress lower-severity duplicates.
- Sensors are read from `/sys/class/hwmon` directly (AMD, Intel, ARM, NVMe)
  instead of by running `sensors` — about 7.2× faster, with no subprocess. See
  the [benchmark](docs/empirical-lm-sensors-vs-native-hwmon.md).
- Overheat advice differs between charging and discharging.

### Removed

- The `lm-sensors` dependency.

### Fixed

- The alert check now runs every second, as intended.
- The high-charge alert could re-arm on a `Full` status or a brief AC toggle;
  it now re-arms only after discharging below 75 %.
- UPower lookups failed for batteries with `-`, `.`, `:` or `@` in their
  names; the D-Bus path is now sanitised the way UPower does it.
- Firmware reporting a zero or negative design voltage could cause a permanent
  over-voltage false alarm.
- On multi-GPU systems, GPU temperature and power could come from different
  devices; they are now always read from the same one.
- A GPU drawing 0 W (asleep in D3cold) and temperatures down to −50 °C were
  rejected as invalid readings.

## [0.4.0] - 2026-08-28

System metrics are now collected straight from the kernel instead of through
Glances.

**Upgrading:** Glances is no longer required; remove any Glances service or
install steps from your setup.

### Changed

- CPU, memory, CPU frequency, GPU load and top processes are read from
  `/proc` and sysfs with no subprocesses. Sampling latency drops from ~48 ms to
  ~13 ms. See the
  [benchmark](docs/empirical-glances-vs-native-comparison.md).
- Top-process CPU is measured tick over tick instead of from `ps`'s lifetime
  average, so short spikes in long-running processes show up in the flight
  recorder.

### Removed

- The Glances dependency.

### Fixed

- Battery temperature, health, charging over-voltage and CPU heat-soak alerts
  repeated every 60 s while the condition held; they now fire once, when the
  threshold is crossed.

[Unreleased]: https://github.com/InvictusNavarchus/batmon/compare/v0.11.0...HEAD
[0.11.0]: https://github.com/InvictusNavarchus/batmon/compare/v0.10.1...v0.11.0
[0.10.1]: https://github.com/InvictusNavarchus/batmon/compare/v0.10.0...v0.10.1
[0.10.0]: https://github.com/InvictusNavarchus/batmon/compare/v0.8.4...v0.10.0
[0.8.4]: https://github.com/InvictusNavarchus/batmon/compare/v0.8.3...v0.8.4
[0.8.3]: https://github.com/InvictusNavarchus/batmon/compare/v0.8.2...v0.8.3
[0.8.2]: https://github.com/InvictusNavarchus/batmon/compare/v0.8.1...v0.8.2
[0.8.1]: https://github.com/InvictusNavarchus/batmon/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/InvictusNavarchus/batmon/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/InvictusNavarchus/batmon/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/InvictusNavarchus/batmon/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/InvictusNavarchus/batmon/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/InvictusNavarchus/batmon/compare/v0.3.0...v0.4.0
