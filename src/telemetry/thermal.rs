//! Temperatures, read straight from the hwmon ABI.
//!
//! The significant design decision is here: sensor *paths* are resolved once
//! and reused, rather than rescanning `/sys/class/hwmon` on every tick. That scan was measured at roughly 5.6 ms per sample — the second
//! largest cost in the loop — and it was pure waste, because hwmon numbering is
//! assigned when a driver initialises and does not change for the life of a boot.

use std::path::{Path, PathBuf};

use crate::formats::parse_number;
use crate::telemetry::drive::root_block_devices;
use crate::units::{Celsius, MICRO};

/// Drivers that report a CPU package or core temperature.
const CPU_DRIVERS: &[&str] = &[
    "k10temp",
    "zenpower",
    "coretemp",
    "cpu_thermal",
    "soc_thermal",
];

/// Drivers that report a GPU temperature.
const GPU_DRIVERS: &[&str] = &["amdgpu", "i915", "xe", "nouveau"];

/// Drivers that report a drive temperature: NVMe, and SATA through `drivetemp`.
const DRIVE_DRIVERS: &[&str] = &["nvme", "drivetemp"];

/// Highest `tempN_*` index searched when hunting for a labelled sensor.
const MAX_LABELLED_SENSORS: u8 = 16;

/// Highest `tempN_input` index searched under a battery's own hwmon directory.
const MAX_BATTERY_SENSORS: u8 = 3;

/// Reads between rescans while any sensor class is still missing.
///
/// A sensor that was absent when the tree was scanned cannot be detected as
/// stale, because there is no path to fail — so without this an incomplete set
/// would stay incomplete for the life of the process. Drivers genuinely do
/// appear late: a module loaded towards the end of boot, a discrete GPU
/// resuming from runtime suspend, a battery re-registering its hwmon child.
///
/// At one read per second this retries about once a minute, so the scan's ~4 ms
/// costs well under a tenth of a millisecond per tick amortised — while a
/// machine that simply has no such sensor pays exactly that and nothing more.
const RESCAN_INTERVAL: u32 = 60;

/// One tick of thermal readings.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Thermals {
    /// Battery pack temperature. Absent on most laptops.
    pub battery_c: Option<f64>,
    pub cpu_c: Option<f64>,
    pub gpu_c: Option<f64>,
    /// The drive holding `/`. Absent when that drive cannot be determined.
    pub system_drive_c: Option<f64>,
    /// GPU package power, reported only by amdgpu.
    pub gpu_power_w: Option<f64>,
}

/// Sensor files located during a scan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Sensors {
    cpu: Option<PathBuf>,
    gpu_temp: Option<PathBuf>,
    gpu_power: Option<PathBuf>,
    system_drive: Option<PathBuf>,
    /// A `tempN_input` under the battery's own directory, used only when the
    /// battery exposes no `temp` attribute of its own.
    battery: Option<PathBuf>,
}

impl Sensors {
    /// Whether any sensor class went unlocated, and so is worth looking for again.
    fn is_incomplete(&self) -> bool {
        self.cpu.is_none()
            || self.gpu_temp.is_none()
            || self.gpu_power.is_none()
            || self.system_drive.is_none()
            || self.battery.is_none()
    }
}

/// Reads temperatures, remembering where it found them.
#[derive(Debug)]
pub struct ThermalReader {
    battery_dir: PathBuf,
    hwmon_base: PathBuf,
    proc_base: PathBuf,
    sysfs_base: PathBuf,
    sensors: Option<Sensors>,
    /// Reads since the last scan, for retrying an incomplete set.
    reads_since_scan: u32,
}

impl ThermalReader {
    #[must_use]
    pub fn new(
        battery_dir: impl Into<PathBuf>,
        hwmon_base: impl Into<PathBuf>,
        proc_base: impl Into<PathBuf>,
        sysfs_base: impl Into<PathBuf>,
    ) -> Self {
        Self {
            battery_dir: battery_dir.into(),
            hwmon_base: hwmon_base.into(),
            proc_base: proc_base.into(),
            sysfs_base: sysfs_base.into(),
            sensors: None,
            reads_since_scan: 0,
        }
    }

    /// Read every temperature, scanning for sensors first if necessary.
    ///
    /// A sensor that stops reading invalidates the cache, so the next tick
    /// rescans. That covers the cases where hwmon numbering really can change —
    /// a GPU going into runtime suspend, an external device disconnecting —
    /// without paying for a scan when nothing has moved.
    pub fn read(&mut self) -> Thermals {
        // Two ways the cache is dropped. A located path that stops reading is
        // detected below; a class that was never located at all cannot be, so
        // an incomplete set is retried on the slow cadence instead.
        self.reads_since_scan = self.reads_since_scan.saturating_add(1);
        if self.reads_since_scan >= RESCAN_INTERVAL
            && self.sensors.as_ref().is_some_and(Sensors::is_incomplete)
        {
            self.sensors = None;
        }
        if self.sensors.is_none() {
            self.reads_since_scan = 0;
        }

        let sensors = self.sensors.get_or_insert_with(|| {
            scan(
                &self.hwmon_base,
                &self.battery_dir,
                &root_block_devices(&self.proc_base, &self.sysfs_base),
            )
        });

        let cpu_c = read_optional(sensors.cpu.as_deref());
        let gpu_c = read_optional(sensors.gpu_temp.as_deref());
        let system_drive_c = read_optional(sensors.system_drive.as_deref());
        let gpu_power_w = sensors
            .gpu_power
            .as_deref()
            .and_then(read_watts)
            .map(|watts| crate::formats::round_to(watts, 2));

        // The battery's hwmon sensor is cached exactly like the others, so it
        // has to be read before the staleness decision and counted in it.
        let battery_hwmon = sensors.battery.as_deref().and_then(read_millidegrees);
        let battery_c = attribute_temp(&self.battery_dir)
            .or(battery_hwmon)
            .map(Celsius::get);

        let expected = [
            (sensors.cpu.is_some(), cpu_c.is_some()),
            (sensors.gpu_temp.is_some(), gpu_c.is_some()),
            (sensors.system_drive.is_some(), system_drive_c.is_some()),
            (sensors.gpu_power.is_some(), gpu_power_w.is_some()),
            (sensors.battery.is_some(), battery_hwmon.is_some()),
        ];
        let stale = expected.iter().any(|(located, read)| *located && !*read);

        if stale {
            self.sensors = None;
        }

        Thermals {
            battery_c,
            cpu_c: cpu_c.map(|c| c.rounded_tenth().get()),
            gpu_c: gpu_c.map(|c| c.rounded_tenth().get()),
            system_drive_c: system_drive_c.map(|c| c.rounded_tenth().get()),
            gpu_power_w,
        }
    }
}

/// The pack's own `temp` attribute, in tenths of a degree.
///
/// Preferred over an hwmon child device when present. Deliberately unrounded,
/// unlike every other temperature here: system temperatures are stored rounded
/// and this one raw. The asymmetry is inherited, and preserving it keeps stored
/// values continuous with the history already on disk. Normalising it is a
/// behaviour change for its own commit.
fn attribute_temp(battery_dir: &Path) -> Option<Celsius> {
    read_number(&battery_dir.join("temp")).and_then(Celsius::from_tenths)
}

/// Locate every sensor of interest under `hwmon_base`.
///
/// Entries are visited in sorted name order, and the first CPU driver that
/// yields a usable reading wins. The drive is matched to `root_devices` instead,
/// because hwmon order says nothing about which drive is which.
fn scan(hwmon_base: &Path, battery_dir: &Path, root_devices: &[PathBuf]) -> Sensors {
    let mut sensors = Sensors {
        battery: scan_battery_hwmon(battery_dir),
        ..Sensors::default()
    };

    let Ok(entries) = std::fs::read_dir(hwmon_base) else {
        return sensors;
    };
    let mut names: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect();
    names.sort();

    for name in names {
        let device = hwmon_base.join(name);
        let Ok(driver) = std::fs::read_to_string(device.join("name")) else {
            continue;
        };
        let driver = driver.trim();

        if sensors.cpu.is_none() && CPU_DRIVERS.contains(&driver) {
            sensors.cpu = locate_cpu_sensor(&device, driver);
        }

        if GPU_DRIVERS.contains(&driver) {
            let temp = usable_temp(&device.join("temp1_input"));
            let power = (driver == "amdgpu")
                .then(|| locate_gpu_power(&device))
                .flatten();

            // Both readings are always adopted together, so they can only ever
            // describe one device. Reporting a discrete GPU's 90 W beside an
            // integrated GPU's 42 °C would describe a machine that does not
            // exist, and a GPU in runtime suspend is exactly how that happens:
            // temp1_input errors while power1_input still reads.
            let have_both = sensors.gpu_temp.is_some() && sensors.gpu_power.is_some();
            let candidate_is_complete = temp.is_some() && power.is_some();
            let nothing_adopted_yet = sensors.gpu_temp.is_none() && sensors.gpu_power.is_none();

            // Take whatever the first GPU offers, then upgrade only to a later
            // device that can supply the full pair itself.
            if nothing_adopted_yet || (!have_both && candidate_is_complete) {
                sensors.gpu_temp = temp;
                sensors.gpu_power = power;
            }
        }

        if sensors.system_drive.is_none()
            && DRIVE_DRIVERS.contains(&driver)
            && holds_every_device(&device, root_devices)
        {
            sensors.system_drive = usable_temp(&device.join("temp1_input"));
        }
    }

    sensors
}

/// Whether the drive behind an hwmon entry contains all of `root_devices`.
///
/// Requiring all of them leaves the reading absent when `/` spans several
/// drives, where naming any one of them the system drive would be a guess.
fn holds_every_device(hwmon_device: &Path, root_devices: &[PathBuf]) -> bool {
    let Ok(drive) = std::fs::canonicalize(hwmon_device.join("device")) else {
        return false;
    };
    !root_devices.is_empty() && root_devices.iter().all(|device| device.starts_with(&drive))
}

/// Find the CPU package sensor for one device.
///
/// Intel's `coretemp` exposes one sensor per core plus a package-wide one, and
/// only the package figure is meaningful here — a single core briefly boosting
/// says nothing about what the battery beneath it is experiencing. Everything
/// else reports a single usable sensor at `temp1_input`.
fn locate_cpu_sensor(device: &Path, driver: &str) -> Option<PathBuf> {
    if driver == "coretemp" {
        for index in 1..=MAX_LABELLED_SENSORS {
            let label_file = device.join(format!("temp{index}_label"));
            let input_file = device.join(format!("temp{index}_input"));

            let Ok(label) = std::fs::read_to_string(&label_file) else {
                continue;
            };
            if !label.trim().starts_with("Package id") {
                continue;
            }
            if let Some(path) = usable_temp(&input_file) {
                return Some(path);
            }
        }
    }

    usable_temp(&device.join("temp1_input"))
}

/// AMD reports package power under one of two names depending on the generation.
fn locate_gpu_power(device: &Path) -> Option<PathBuf> {
    ["power1_input", "power1_average"]
        .into_iter()
        .map(|name| device.join(name))
        .find(|path| read_watts(path).is_some())
}

/// A `tempN_input` under the battery's own directory, for packs whose driver
/// registers an hwmon device instead of exposing a `temp` attribute.
fn scan_battery_hwmon(battery_dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(battery_dir).ok()?;
    let mut names: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect();
    names.sort();

    for name in names {
        if !name.to_string_lossy().starts_with("hwmon") {
            continue;
        }
        for index in 1..=MAX_BATTERY_SENSORS {
            let candidate = battery_dir.join(&name).join(format!("temp{index}_input"));
            if read_millidegrees(&candidate).is_some() {
                return Some(candidate);
            }
        }
    }
    None
}

/// The path, if it currently holds a plausible temperature.
fn usable_temp(path: &Path) -> Option<PathBuf> {
    read_millidegrees(path).map(|_| path.to_path_buf())
}

/// A numeric sysfs file, treating an empty one as absent.
///
/// The empty check is the whole point. [`parse_number`] maps an empty string to
/// zero, and zero is a perfectly plausible temperature: it is finite, it is
/// above the -50 °C floor, and every consumer acts on it. A sensor file that is
/// briefly empty would report a cold CPU, which reads as a thermal anomaly
/// clearing rather than as a reading that never happened.
fn read_number(path: &Path) -> Option<f64> {
    std::fs::read_to_string(path)
        .ok()
        .map(|contents| contents.trim().to_owned())
        .filter(|contents| !contents.is_empty())
        .and_then(|contents| parse_number(&contents))
}

fn read_millidegrees(path: &Path) -> Option<Celsius> {
    read_number(path).and_then(Celsius::from_millidegrees)
}

fn read_optional(path: Option<&Path>) -> Option<Celsius> {
    path.and_then(read_millidegrees)
}

/// Microwatts to watts. Negative readings are rejected as driver noise; a GPU
/// cannot consume less than nothing, and zero is a real value for one asleep.
fn read_watts(path: &Path) -> Option<f64> {
    read_number(path)
        .filter(|microwatts| *microwatts >= 0.0)
        .map(|microwatts| microwatts / MICRO)
}

#[cfg(test)]
mod tests;
