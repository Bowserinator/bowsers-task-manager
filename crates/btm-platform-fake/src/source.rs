//! Deterministic metric generation for every device kind. One struct implements all the
//! per-kind marker traits.
use crate::machine::{LOGICAL_CPUS, TOTAL_MEM};
use crate::rng::{hash01, signal01};
use btm_core::demand::Demand;
use btm_core::model::*;
use btm_core::traits::*;
use std::time::Instant;

pub struct FakeSource {
    seed: u64,
    devices: Vec<Device>,
    estimated: bool,
}

impl FakeSource {
    pub fn new(seed: u64, devices: Vec<Device>) -> Self {
        FakeSource { seed, devices, estimated: false }
    }
    pub fn estimated(mut self, e: bool) -> Self {
        self.estimated = e;
        self
    }
}

fn key_of(s: &str) -> u64 {
    s.bytes().fold(1469598103934665603u64, |h, b| (h ^ b as u64).wrapping_mul(1099511628211))
}

/// Values for every series of `dev` at time `t`.
pub fn values_at(seed: u64, dev: &Device, t: f32) -> Vec<f32> {
    let dk = key_of(dev.id.as_str());
    let mut out: Vec<f32> = Vec::with_capacity(dev.series.len());
    for (i, s) in dev.series.iter().enumerate() {
        let k = dk ^ key_of(&s.id.0);
        let sig = signal01(seed, k, t, 20.0 + 40.0 * hash01(seed, k));
        let v = match s.id.0.as_str() {
            "kernel" => out.first().copied().unwrap_or(0.0) * 0.25,
            "freq" => match dev.kind {
                DeviceKind::Cpu => 800.0 + 4200.0 * sig,
                _ => 300.0 + 1500.0 * sig,
            },
            "in_use" => TOTAL_MEM as f32 * (0.30 + 0.25 * sig),
            "cached" => TOTAL_MEM as f32 * (0.15 + 0.05 * sig),
            "modified" => 40.0e6 + 60.0e6 * sig,
            "free" => TOTAL_MEM as f32 * 0.2,
            "swap_used" => 256.0e6 * sig,
            "battery.percent" => (80.0 - t * 0.01).max(5.0),
            "battery.rate" => 8.0 + 12.0 * sig,
            _ => match s.unit {
                Unit::Percent => match dev.kind {
                    // idle-ish most of the time, bursts on top
                    _ if s.id.0.starts_with("util.cpu") => 100.0 * sig.powf(2.2),
                    _ => 100.0 * sig.powf(1.8),
                },
                Unit::Bytes => 1.0e9 * (0.5 + 3.0 * sig) * (1.0 + i as f32 * 0.1),
                Unit::BytesPerSec => 50.0e6 * sig.powf(3.0) * if dev.is_virtual() { 0.02 } else { 1.0 },
                Unit::Watts => 4.0 + 60.0 * sig,
                Unit::Celsius => 35.0 + 45.0 * sig,
                Unit::Rpm => 900.0 + 2400.0 * sig,
                Unit::Mhz => 400.0 + 1800.0 * sig,
                Unit::Count => 0.2 + 12.0 * sig, // response time in ms
            },
        };
        out.push(v);
    }
    out
}

impl MetricSource for FakeSource {
    fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
        Probe::Available(self.devices.clone())
    }
    fn sample(&mut self, _now: Instant, _demand: &Demand, out: &mut SampleSink) -> Result<()> {
        let t = out.t;
        for d in &self.devices {
            out.push(&d.id, values_at(self.seed, d, t));
        }
        Ok(())
    }
    fn estimated(&self) -> bool {
        self.estimated
    }
}

impl CpuSource for FakeSource {}
impl MemorySource for FakeSource {}
impl GpuSource for FakeSource {}
impl NpuSource for FakeSource {}
impl DiskSource for FakeSource {}
impl NetworkSource for FakeSource {}
impl EnergySource for FakeSource {}
impl ThermalSource for FakeSource {}

/// Number of logical CPUs the fake CPU exposes.
pub const fn logical_cpus() -> usize {
    LOGICAL_CPUS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::build;

    #[test]
    fn deterministic_and_aligned() {
        let m = build();
        for d in m.all_devices() {
            let a = values_at(1, &d, 12.5);
            let b = values_at(1, &d, 12.5);
            assert_eq!(a, b);
            assert_eq!(a.len(), d.series.len());
            assert!(a.iter().all(|v| v.is_finite()), "{}", d.id);
        }
    }

    #[test]
    fn percent_series_are_in_range_and_kernel_below_util() {
        let m = build();
        let cpu = &m.cpu[0];
        for step in 0..200 {
            let v = values_at(3, cpu, step as f32 * 0.5);
            for (s, x) in cpu.series.iter().zip(&v) {
                if s.unit == Unit::Percent {
                    assert!((0.0..=100.0).contains(x));
                }
            }
            assert!(v[1] <= v[0] + 1e-3);
        }
    }

    #[test]
    fn seeds_differ() {
        let m = build();
        assert_ne!(values_at(1, &m.cpu[0], 5.0), values_at(2, &m.cpu[0], 5.0));
    }
}
