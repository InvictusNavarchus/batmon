#![allow(clippy::float_cmp)]

use std::os::unix::fs::symlink;
use std::path::Path;

use super::*;
use tempfile::TempDir;

/// Fixed estimates, standing in for UPower.
struct FixedEstimates {
    empty: Option<i64>,
    full: Option<i64>,
}

impl TimeEstimates for FixedEstimates {
    fn time_to_empty_s(&self) -> Option<i64> {
        self.empty
    }
    fn time_to_full_s(&self) -> Option<i64> {
        self.full
    }
}

/// A complete fake machine: battery, hwmon, procfs, cpufreq and drm.
struct Machine {
    root: TempDir,
    paths: Paths,
}

impl Machine {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let at = |name: &str| root.path().join(name);

        for dir in ["power_supply/BAT0", "hwmon", "cpu", "drm", "proc", "sys"] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }

        let paths = Paths {
            power_supply_base: at("power_supply"),
            battery: at("power_supply/BAT0"),
            hwmon_base: at("hwmon"),
            cpu_base: at("cpu"),
            drm_base: at("drm"),
            sysfs_base: at("sys"),
            proc_base: at("proc"),
            db_dir: at("db"),
        };

        let machine = Self { root, paths };
        machine.battery(&[
            ("status", "Discharging"),
            ("capacity", "80"),
            ("energy_now", "46500300"),
            ("energy_full", "58073400"),
            ("energy_full_design", "58327500"),
            ("power_w_unused", "0"),
            ("power_now", "20416360"),
            ("voltage_now", "12095000"),
            ("voltage_min_design", "11550000"),
            ("cycle_count", "0"),
            ("present", "1"),
        ]);
        machine.proc(&[
            ("stat", "cpu  1000 100 500 8000 400 0 0 0 0 0\nprocs_blocked 3\n"),
            (
                "meminfo",
                "MemTotal:       1000000 kB\nMemAvailable:    400000 kB\nDirty:             2048 kB\n",
            ),
            ("loadavg", "1.19 0.94 0.83 2/1543 1\n"),
            ("uptime", "59289.86 412345.67\n"),
            (
                "pressure/io",
                "some avg10=2.50 avg60=1.00 avg300=0.50 total=1000\nfull avg10=1.25 avg60=0.50 avg300=0.10 total=500\n",
            ),
            (
                "pressure/memory",
                "some avg10=1.80 avg60=0.90 avg300=0.30 total=800\nfull avg10=0.60 avg60=0.20 avg300=0.05 total=200\n",
            ),
            (
                "sys/kernel/random/boot_id",
                "7d0e0b50-a9e4-4880-8366-14fe16e77f9b\n",
            ),
        ]);
        machine
    }

    fn battery(&self, attributes: &[(&str, &str)]) {
        for (name, value) in attributes {
            std::fs::write(self.paths.battery.join(name), format!("{value}\n")).unwrap();
        }
    }

    fn proc(&self, files: &[(&str, &str)]) {
        for (name, contents) in files {
            let path = self.paths.proc_base.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
    }

    fn hwmon(&self, device: &str, files: &[(&str, &str)]) {
        let dir = self.paths.hwmon_base.join(device);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, value) in files {
            std::fs::write(dir.join(name), format!("{value}\n")).unwrap();
        }
    }

    fn process(&self, pid: u32, name: &str, ticks: u64) {
        let dir = self.paths.proc_base.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let mut fields = vec!["0".to_owned(); 44];
        fields[0] = "S".to_owned();
        fields[11] = ticks.to_string();
        std::fs::write(
            dir.join("stat"),
            format!("{pid} ({name}) {}\n", fields.join(" ")),
        )
        .unwrap();
    }

    fn sampler(&self) -> Sampler {
        Sampler::without_estimates(self.paths.clone())
    }

    fn root(&self) -> &Path {
        self.root.path()
    }
}

#[test]
fn assembles_a_complete_sample_from_every_source() {
    let machine = Machine::new();
    machine.hwmon("hwmon0", &[("name", "k10temp"), ("temp1_input", "48500")]);
    machine.hwmon(
        "hwmon1",
        &[
            ("name", "amdgpu"),
            ("temp1_input", "44000"),
            ("power1_input", "9120000"),
        ],
    );
    machine.hwmon("hwmon2", &[("name", "nvme"), ("temp1_input", "41850")]);
    let drive = machine.root().join("sys/devices/nvme0");
    let partition = drive.join("nvme0n1/nvme0n1p3");
    std::fs::create_dir_all(&partition).unwrap();
    std::fs::create_dir_all(machine.root().join("sys/dev/block")).unwrap();
    symlink(&drive, machine.root().join("hwmon/hwmon2/device")).unwrap();
    symlink(&partition, machine.root().join("sys/dev/block/259:8")).unwrap();
    machine.proc(&[(
        "self/mountinfo",
        "46 1 259:8 / / rw shared:1 - ext4 /dev/nvme0n1p3 rw\n",
    )]);
    std::fs::create_dir_all(machine.root().join("cpu/cpu0/cpufreq")).unwrap();
    std::fs::write(
        machine.root().join("cpu/cpu0/cpufreq/scaling_cur_freq"),
        "1749000\n",
    )
    .unwrap();
    std::fs::create_dir_all(machine.root().join("drm/card0/device")).unwrap();
    std::fs::write(
        machine.root().join("drm/card0/device/gpu_busy_percent"),
        "0\n",
    )
    .unwrap();
    machine.process(1, "systemd", 0);

    let mut sampler = machine.sampler();
    sampler
        .sample()
        .expect("a readable battery yields a sample");

    // Advance proc/stat to establish rates across the tick:
    // 250 ticks delta: 100 busy (50 user + 50 sys) = 40.0%, 50 iowait = 20.0%.
    machine.proc(&[(
        "stat",
        "cpu  1050 100 550 8100 450 0 0 0 0 0\nprocs_blocked 3\n",
    )]);

    let sample = sampler
        .sample()
        .expect("a readable battery yields a sample");

    assert_eq!(sample.status, "Discharging");
    assert_eq!(sample.power_state, PowerState::Discharging);
    assert!(!sample.is_charging);
    assert!(sample.is_present);
    assert_eq!(sample.charge_pct, Some(80.0));
    assert_eq!(sample.cycle_count, Some(0));

    assert_eq!(sample.cpu_temp_c, Some(48.5));
    assert_eq!(sample.gpu_temp_c, Some(44.0));
    assert_eq!(sample.system_drive_temp_c, Some(41.9));
    assert_eq!(sample.gpu_power_w, Some(9.12));
    assert_eq!(sample.battery_temp_c, None);

    assert_eq!(sample.cpu_freq_mhz, Some(1749.0));
    assert_eq!(sample.gpu_pct, Some(0.0));
    assert_eq!(sample.cpu_pct, Some(40.0));
    assert_eq!(sample.iowait_pct, Some(20.0));
    assert_eq!(sample.mem_pct, Some(60.0));
    assert_eq!(sample.dirty_kb, Some(2048));
    assert_eq!(sample.procs_blocked, Some(3));
    assert_eq!(sample.psi_io_some, Some(2.50));
    assert_eq!(sample.psi_io_full, Some(1.25));
    assert_eq!(sample.psi_mem_some, Some(1.80));
    assert_eq!(sample.psi_mem_full, Some(0.60));
    assert_eq!(sample.load1, Some(1.19));
    assert_eq!(sample.uptime_s, Some(59_289.86));
    assert_eq!(
        sample.boot_id.as_deref(),
        Some("7d0e0b50-a9e4-4880-8366-14fe16e77f9b")
    );
    assert!(sample.top_processes.is_some());
}

#[test]
fn energy_and_power_are_rounded_to_three_places_but_voltage_is_not() {
    // Reproduces the original's asymmetry exactly; these are the real values
    // this machine's battery reports.
    let machine = Machine::new();
    let sample = machine
        .sampler()
        .sample()
        .expect("a readable battery yields a sample");

    assert_eq!(sample.energy_wh, Some(46.5));
    assert_eq!(sample.energy_full_wh, Some(58.073));
    assert_eq!(sample.energy_design_wh, Some(58.328));
    assert_eq!(sample.power_w, Some(20.416));
    assert_eq!(sample.voltage_v, Some(12.095));
    assert_eq!(sample.voltage_design_v, Some(11.55));
    assert_eq!(sample.health_pct, Some(99.56));
}

#[test]
fn the_timestamp_has_the_shape_to_iso_string_produces() {
    let machine = Machine::new();
    let sample = machine
        .sampler()
        .sample()
        .expect("a readable battery yields a sample");

    assert_eq!(sample.ts.len(), 24, "{}", sample.ts);
    assert!(sample.ts.ends_with('Z'));
}

#[test]
fn the_cycle_count_is_left_for_the_store_to_integrate() {
    let machine = Machine::new();
    let sample = machine
        .sampler()
        .sample()
        .expect("a readable battery yields a sample");

    assert_eq!(sample.estimated_cycle_count.unwrap(), 0.0);
}

#[test]
fn utilisation_is_absent_on_the_first_sample_and_present_on_the_second() {
    let machine = Machine::new();
    let mut sampler = machine.sampler();

    assert_eq!(
        sampler
            .sample()
            .expect("a readable battery yields a sample")
            .cpu_pct,
        None,
        "one reading of a counter is not a rate"
    );

    machine.proc(&[("stat", "cpu  1250 100 500 8100 400 0 0 0 0 0\n")]);
    assert_eq!(
        sampler
            .sample()
            .expect("a readable battery yields a sample")
            .cpu_pct,
        Some(71.4)
    );
}

#[test]
fn a_missing_battery_produces_a_sample_marked_absent() {
    let machine = Machine::new();
    std::fs::remove_dir_all(&machine.paths.battery).unwrap();

    let sample = machine
        .sampler()
        .sample()
        .expect("an absent battery still yields a sample, marked absent");

    assert!(!sample.is_present);
    assert_eq!(sample.status, "Unknown");
    assert_eq!(sample.power_state, PowerState::Unknown);
    assert_eq!(sample.charge_pct, None);
}

#[test]
fn unknown_presence_preserves_system_recording() {
    // The difference matters downstream: an absent sample clears every alert
    // latch, so a `present` file that merely failed to read must not be
    // reported as a battery that went away.
    let strip = |machine: &Machine| {
        for attribute in ["capacity", "energy_now", "energy_full"] {
            let _ = std::fs::remove_file(machine.paths.battery.join(attribute));
        }
    };

    // Unknown presence yields a present-marked partial sample. Missing inputs
    // preserve latches while system telemetry continues.
    let unknown = Machine::new();
    std::fs::write(unknown.paths.battery.join("present"), "").unwrap();
    strip(&unknown);
    let sample = unknown.sampler().sample().unwrap();
    assert!(sample.is_present);
    assert_eq!(sample.charge_pct, None);
    assert!(sample.mem_pct.is_some());

    // The paired case, differing only in `present`. Without it this test
    // would still pass if unknown presence were quietly treated as absence,
    // because the stripped attributes force the same branch either way.
    let absent = Machine::new();
    std::fs::write(absent.paths.battery.join("present"), "0").unwrap();
    strip(&absent);
    let sample = absent
        .sampler()
        .sample()
        .expect("a confirmed absence still yields a sample, marked absent");
    assert!(!sample.is_present);
}

#[test]
fn an_absent_battery_drops_the_cached_runtime_estimate() {
    // The estimate describes a pack that is no longer there. Without dropping
    // it, a battery reinserted inside the one-minute poll window inherits the
    // previous one's time-to-empty, because refresh_estimates sees an
    // unexpired cache and the same power state and skips the poll.
    struct Counting(std::rc::Rc<std::cell::Cell<u32>>);
    impl TimeEstimates for Counting {
        fn time_to_empty_s(&self) -> Option<i64> {
            self.0.set(self.0.get() + 1);
            Some(1_000)
        }
        fn time_to_full_s(&self) -> Option<i64> {
            None
        }
    }

    let machine = Machine::new();
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut sampler = Sampler::new(
        machine.paths.clone(),
        Box::new(Counting(std::rc::Rc::clone(&calls))),
    );

    sampler
        .sample()
        .expect("a readable battery yields a sample");
    assert_eq!(calls.get(), 1);

    std::fs::remove_dir_all(&machine.paths.battery).unwrap();
    sampler
        .sample()
        .expect("an absent battery still yields a sample, marked absent");

    std::fs::create_dir_all(&machine.paths.battery).unwrap();
    machine.battery(&[
        ("status", "Discharging"),
        ("capacity", "72"),
        ("energy_now", "42000000"),
        ("energy_full", "58000000"),
        ("energy_full_design", "58328000"),
        ("power_now", "16000000"),
    ]);
    sampler
        .sample()
        .expect("a readable battery yields a sample");

    assert_eq!(
        calls.get(),
        2,
        "the returning battery must be polled afresh, not served the old          pack's cached estimate"
    );
}

#[test]
fn a_present_but_unreadable_battery_preserves_system_telemetry() {
    // The installed battery is unreadable: preserve unknown battery fields
    // and keep the system telemetry rather than inventing zeros.
    let machine = Machine::new();
    for attribute in [
        "capacity",
        "energy_now",
        "energy_full",
        "charge_now",
        "charge_full",
    ] {
        let _ = std::fs::remove_file(machine.paths.battery.join(attribute));
    }

    // The directory survives, so the pack still reads as installed.
    assert!(machine.paths.battery.exists());
    let sample = machine.sampler().sample().unwrap();
    assert_eq!(sample.energy_wh, None);
    assert!(sample.mem_pct.is_some());
}

#[test]
fn runtime_falls_back_to_arithmetic_when_no_estimate_source_answers() {
    let machine = Machine::new();
    let sample = machine
        .sampler()
        .sample()
        .expect("a readable battery yields a sample");

    // 46.5003 Wh at 20.41636 W is 8199 seconds.
    assert_eq!(sample.time_to_empty_s, Some(8_199));
    assert_eq!(sample.time_to_full_s, None, "not charging");
}

#[test]
fn an_external_estimate_is_preferred_over_the_arithmetic_fallback() {
    let machine = Machine::new();
    let mut sampler = Sampler::new(
        machine.paths.clone(),
        Box::new(FixedEstimates {
            empty: Some(9_422),
            full: None,
        }),
    );

    assert_eq!(
        sampler
            .sample()
            .expect("a readable battery yields a sample")
            .time_to_empty_s,
        Some(9_422)
    );
}

#[test]
fn a_charging_battery_estimates_time_to_full_instead() {
    let machine = Machine::new();
    machine.battery(&[("status", "Charging")]);

    let sample = machine
        .sampler()
        .sample()
        .expect("a readable battery yields a sample");

    assert_eq!(sample.power_state, PowerState::Charging);
    assert!(sample.is_charging);
    assert_eq!(sample.time_to_empty_s, None);
    // (58.0734 - 46.5003) Wh at 20.41636 W is 2041 seconds.
    assert_eq!(sample.time_to_full_s, Some(2_041));
}

#[test]
fn a_negligible_rate_produces_no_estimate_rather_than_a_fantasy() {
    let machine = Machine::new();
    machine.battery(&[("power_now", "100000")]); // 0.1 W

    assert_eq!(
        machine
            .sampler()
            .sample()
            .expect("a readable battery yields a sample")
            .time_to_empty_s,
        None
    );
}

#[test]
fn changing_the_rail_invalidates_a_cached_estimate_immediately() {
    // A time-to-empty is meaningless the instant a charger is connected;
    // showing a stale one for up to a minute would be worse than none.
    let machine = Machine::new();
    let mut sampler = Sampler::new(
        machine.paths.clone(),
        Box::new(FixedEstimates {
            empty: Some(9_422),
            full: Some(1_800),
        }),
    );

    assert_eq!(
        sampler
            .sample()
            .expect("a readable battery yields a sample")
            .time_to_empty_s,
        Some(9_422)
    );

    machine.battery(&[("status", "Charging")]);
    let charging = sampler
        .sample()
        .expect("a readable battery yields a sample");

    assert_eq!(charging.time_to_empty_s, None);
    assert_eq!(charging.time_to_full_s, Some(1_800));
}

#[test]
fn an_estimate_is_reused_between_polls_rather_than_refetched() {
    struct Counting(std::rc::Rc<std::cell::Cell<u32>>);
    impl TimeEstimates for Counting {
        fn time_to_empty_s(&self) -> Option<i64> {
            self.0.set(self.0.get() + 1);
            Some(1_000)
        }
        fn time_to_full_s(&self) -> Option<i64> {
            None
        }
    }

    let machine = Machine::new();
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut sampler = Sampler::new(
        machine.paths.clone(),
        Box::new(Counting(std::rc::Rc::clone(&calls))),
    );

    for _ in 0..10 {
        sampler
            .sample()
            .expect("a readable battery yields a sample");
    }

    assert_eq!(
        calls.get(),
        1,
        "the estimate is cached for a minute, not fetched every tick"
    );
}

#[test]
fn two_samplers_share_no_state() {
    // What the four resetForTesting exports existed to fake.
    let machine = Machine::new();
    let mut first = machine.sampler();
    assert_eq!(
        first
            .sample()
            .expect("a readable battery yields a sample")
            .cpu_pct,
        None
    );
    machine.proc(&[("stat", "cpu  1250 100 500 8100 400 0 0 0 0 0\n")]);
    assert!(
        first
            .sample()
            .expect("a readable battery yields a sample")
            .cpu_pct
            .is_some()
    );

    let mut second = machine.sampler();
    assert_eq!(
        second
            .sample()
            .expect("a readable battery yields a sample")
            .cpu_pct,
        None,
        "a new sampler must start without history"
    );
}

#[test]
fn external_estimates_survive_unavailable_energy_conversion() {
    let machine = Machine::new();
    for name in [
        "energy_now",
        "energy_full",
        "energy_full_design",
        "voltage_min_design",
    ] {
        let _ = std::fs::remove_file(machine.paths.battery.join(name));
    }
    machine.battery(&[("charge_now", "3000000"), ("charge_full", "4000000")]);
    let mut sampler = Sampler::new(
        machine.paths.clone(),
        Box::new(FixedEstimates {
            empty: Some(1234),
            full: None,
        }),
    );
    for _ in 0..2 {
        let sample = sampler.sample().unwrap();
        assert!(sample.charge_pct.is_some());
        assert_eq!(sample.energy_wh, None);
        assert_eq!(sample.time_to_empty_s, Some(1234));
    }
}
