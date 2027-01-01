//! Assembling one complete telemetry sample.
//!
//! The [`Sampler`] owns every reader and every piece of state that has to
//! survive between ticks. Holding it here rather than in module-level mutables
//! is what keeps the tests honest: a fresh `Sampler` is a fresh state, so no
//! production module has to export a `reset_for_testing` escape hatch.

use std::time::{Duration, Instant};

use crate::formats::{now_iso8601_millis, round_half_up, round_to};
use crate::paths::Paths;
use crate::telemetry::battery::BatteryReader;
use crate::telemetry::proc::ProcReader;
use crate::telemetry::processes::ProcessReader;
use crate::telemetry::system::{read_cpu_freq_mhz, read_gpu_pct};
use crate::telemetry::thermal::ThermalReader;
use crate::types::{PowerState, Sample};

/// How long a smoothed runtime estimate is reused before being fetched again.
///
/// The estimates come from UPower over D-Bus, which is comparatively expensive
/// and — more importantly — changes slowly by design, since its whole value over
/// instantaneous arithmetic is that it averages across minutes.
const ESTIMATE_TTL: Duration = Duration::from_secs(60);

/// Discharge or charge rate below which a runtime estimate is meaningless.
///
/// Dividing remaining energy by a near-zero rate produces a number in the tens
/// of days, which is worse than admitting we do not know.
const MIN_RATE_FOR_ESTIMATE_W: f64 = 0.5;

/// Smoothed runtime estimates from an external source.
///
/// The seam that lets the sampler be tested without a message bus. Kept behind a
/// trait object rather than a generic parameter deliberately: it is consulted
/// once a minute, so dynamic dispatch is free, and it keeps [`Sampler`] free of
/// a type parameter that would spread into the daemon and every test.
pub trait TimeEstimates {
    /// Seconds until the battery is empty.
    fn time_to_empty_s(&self) -> Option<i64>;
    /// Seconds until the battery is full.
    fn time_to_full_s(&self) -> Option<i64>;
}

/// Estimates from a source that reports nothing, leaving the arithmetic
/// fallback to do the work.
#[derive(Debug, Default)]
pub struct NoTimeEstimates;

impl TimeEstimates for NoTimeEstimates {
    fn time_to_empty_s(&self) -> Option<i64> {
        None
    }
    fn time_to_full_s(&self) -> Option<i64> {
        None
    }
}

/// Anything that can produce a telemetry sample.
///
/// One of the crate's three test seams; it is what lets the daemon loop be
/// driven by a scripted sequence of samples instead of real hardware.
///
/// [`None`] means "nothing to report this tick" — the battery is installed but
/// its essential attributes could not be read. That is deliberately distinct
/// from a sample with `is_present` false, which means the hardware is gone and
/// every latched alert describes something no longer there.
pub trait TelemetrySource {
    fn sample(&mut self) -> Option<Sample>;
}

/// Reads every source and assembles a [`Sample`].
pub struct Sampler {
    paths: Paths,
    battery: BatteryReader,
    thermal: ThermalReader,
    proc: ProcReader,
    processes: ProcessReader,
    estimates: Box<dyn TimeEstimates>,

    last_estimate_poll: Option<Instant>,
    last_power_state: Option<PowerState>,
    cached_time_to_empty: Option<i64>,
    cached_time_to_full: Option<i64>,
    /// Whether the current unreadable spell has already been logged, so a
    /// sustained one does not repeat the warning at the sampling rate.
    warned_unreadable: bool,
    last_battery_id: Option<String>,
}

impl std::fmt::Debug for Sampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sampler")
            .field("battery", &self.battery.dir())
            .field("proc", &self.proc.base())
            .finish_non_exhaustive()
    }
}

impl Sampler {
    /// Build a sampler reading the given locations.
    #[must_use]
    pub fn new(paths: Paths, estimates: Box<dyn TimeEstimates>) -> Self {
        let battery = BatteryReader::new(paths.battery.clone());
        let thermal = ThermalReader::new(
            paths.battery.clone(),
            paths.hwmon_base.clone(),
            paths.proc_base.clone(),
            paths.sysfs_base.clone(),
        );
        let proc = ProcReader::new(paths.proc_base.clone());
        let processes = ProcessReader::new(paths.proc_base.clone());

        Self {
            paths,
            battery,
            thermal,
            proc,
            processes,
            estimates,
            last_estimate_poll: None,
            last_power_state: None,
            cached_time_to_empty: None,
            cached_time_to_full: None,
            warned_unreadable: false,
            last_battery_id: None,
        }
    }

    /// A sampler with no external estimate source.
    #[must_use]
    pub fn without_estimates(paths: Paths) -> Self {
        Self::new(paths, Box::new(NoTimeEstimates))
    }

    /// Drop the cached runtime estimates so the next readable tick re-polls.
    fn invalidate_estimates(&mut self) {
        self.last_estimate_poll = None;
        self.last_power_state = None;
        self.cached_time_to_empty = None;
        self.cached_time_to_full = None;
    }

    /// Refresh the cached runtime estimates if they are stale or the rail changed.
    ///
    /// A change of power state invalidates immediately regardless of age: an
    /// estimate of time-to-empty is meaningless the instant a charger is plugged
    /// in, and showing a stale one for up to a minute would be worse than none.
    fn refresh_estimates(&mut self, power_state: PowerState) {
        let expired = self
            .last_estimate_poll
            .is_none_or(|polled| polled.elapsed() >= ESTIMATE_TTL);

        if self.last_power_state != Some(power_state) || expired {
            self.last_estimate_poll = Some(Instant::now());
            self.last_power_state = Some(power_state);
            self.cached_time_to_empty = (power_state == PowerState::Discharging)
                .then(|| self.estimates.time_to_empty_s())
                .flatten();
            self.cached_time_to_full = power_state
                .is_charging()
                .then(|| self.estimates.time_to_full_s())
                .flatten();
        }
    }
}

impl TelemetrySource for Sampler {
    /// Read everything and assemble one sample.
    ///
    /// `estimated_cycle_count` is left at zero: it is a function of the previous
    /// stored sample, which only the store knows, and is filled in on insert.
    fn sample(&mut self) -> Option<Sample> {
        let status = self.battery.status();
        let power_state = PowerState::from_status(&status);
        let is_charging = power_state.is_charging();

        let battery_id = self.battery.identity();
        if battery_id != self.last_battery_id {
            self.invalidate_estimates();
            self.last_battery_id.clone_from(&battery_id);
        }
        let presence = self.battery.is_present();
        let energy = (presence != Some(false))
            .then(|| self.battery.energy())
            .flatten();
        let charge_pct = (presence != Some(false))
            .then(|| self.battery.charge_pct())
            .flatten();
        let readable = energy.is_some() || charge_pct.is_some();
        if readable {
            self.refresh_estimates(power_state);
        } else {
            self.invalidate_estimates();
            if !self.warned_unreadable {
                tracing::warn!("battery unavailable; continuing system recording");
            }
        }
        if readable && self.warned_unreadable {
            tracing::info!("battery readable again");
        }
        self.warned_unreadable = !readable;
        let power_w = self.battery.power_w();
        let thermals = self.thermal.read();
        let mut time_to_empty_s = self.cached_time_to_empty;
        let mut time_to_full_s = self.cached_time_to_full;
        if let (Some(energy), Some(rate)) =
            (energy, power_w.filter(|w| *w > MIN_RATE_FOR_ESTIMATE_W))
        {
            if time_to_empty_s.is_none() && power_state == PowerState::Discharging {
                time_to_empty_s = Some(round_half_up(energy.now_wh / rate * 3_600.0) as i64);
            }
            if time_to_full_s.is_none() && is_charging {
                time_to_full_s =
                    Some(round_half_up((energy.full_wh - energy.now_wh) / rate * 3_600.0) as i64);
            }
        }

        // /proc/stat is read once and its totals shared between the utilisation
        // figure, blocked procs count, and the process scan, which all need them.
        let proc_stat = self.proc.proc_stat();
        let cpu_times = proc_stat.map(|stat| stat.times);
        let procs_blocked = proc_stat.and_then(|stat| stat.procs_blocked);

        let cpu_rates = cpu_times.and_then(|times| self.proc.cpu_rates(times));
        let cpu_pct = cpu_rates.map(|rates| rates.cpu_pct);
        let iowait_pct = cpu_rates.map(|rates| rates.iowait_pct);

        // Both are required: process memory is a percentage of total, and
        // without a denominator the ranking is omitted rather than invented.
        let top_processes = cpu_times
            .zip(self.proc.mem_total_kb())
            .and_then(|(times, mem_total_kb)| self.processes.read(times.total, mem_total_kb));

        let (mem_pct, dirty_kb) = self.proc.memory_stats();
        let io_pressure = self.proc.io_pressure();
        let memory_pressure = self.proc.memory_pressure();

        Some(Sample {
            ts: now_iso8601_millis(),
            battery_id,
            battery_health: self.battery.reported_health(),
            ac_online: crate::telemetry::battery::read_ac_online(&self.paths.power_supply_base),
            charge_pct,
            status,
            power_state,
            energy_wh: energy.map(|e| round_to(e.now_wh, 3)),
            energy_full_wh: energy.map(|e| round_to(e.full_wh, 3)),
            energy_design_wh: energy
                .filter(|e| e.design_wh > 0.0)
                .map(|e| round_to(e.design_wh, 3)),
            power_w: power_w.map(|w| round_to(w, 3)),
            // Voltages are stored unrounded, unlike energy and power. Preserved
            // from the original rather than normalised, so stored rows match.
            voltage_v: self.battery.voltage_v(),
            voltage_design_v: self.battery.voltage_design_v(),
            cycle_count: self.battery.cycle_count(),
            estimated_cycle_count: Some(0.0),
            battery_temp_c: thermals.battery_c,
            health_pct: energy.and_then(crate::telemetry::battery::Energy::health_pct),
            is_charging,
            // Only confirmed absence clears alert latches. Unknown presence
            // preserves them, while unavailable measurements remain nullable.
            is_present: presence.unwrap_or(true),
            time_to_empty_s,
            time_to_full_s,
            cpu_temp_c: thermals.cpu_c,
            gpu_temp_c: thermals.gpu_c,
            system_drive_temp_c: thermals.system_drive_c,
            cpu_pct,
            iowait_pct,
            mem_pct,
            dirty_kb,
            procs_blocked,
            psi_io_some: io_pressure.some_avg10,
            psi_io_full: io_pressure.full_avg10,
            psi_mem_some: memory_pressure.some_avg10,
            psi_mem_full: memory_pressure.full_avg10,
            top_processes,
            cpu_freq_mhz: read_cpu_freq_mhz(&self.paths.cpu_base, &self.paths.proc_base),
            gpu_pct: read_gpu_pct(&self.paths.drm_base),
            gpu_power_w: thermals.gpu_power_w,
            load1: self.proc.load1(),
            boot_id: self.proc.boot_id(),
            uptime_s: self.proc.uptime_s(),
        })
    }
}

#[cfg(test)]
mod tests;
