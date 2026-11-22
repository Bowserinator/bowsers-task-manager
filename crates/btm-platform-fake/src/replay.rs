//! JSONL recorder and replay platform. Line 1 = `ReplayHeader`, then one `Frame` per line.
use crate::controller::FakeController;
use crate::processes::parent_table;
use crate::providers::*;
use btm_core::demand::{Demand, DetailSection};
use btm_core::error::PrivilegeState;
use btm_core::model::{Device, DeviceKind};
use btm_core::process::{Pid, ProcessSnapshot};
use btm_core::providers::{ServiceInfo, StartupEntry};
use btm_core::snapshot::{Frame, ReplayHeader, REPLAY_VERSION};
use btm_core::traits::*;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

pub struct Recorder {
    w: BufWriter<File>,
}

impl Recorder {
    pub fn create(path: &Path, devices: Vec<Device>, services: Vec<ServiceInfo>, startup: Vec<StartupEntry>) -> std::io::Result<Self> {
        let mut w = BufWriter::new(File::create(path)?);
        let header = ReplayHeader { version: REPLAY_VERSION, devices, services, startup };
        serde_json::to_writer(&mut w, &header).map_err(std::io::Error::other)?;
        w.write_all(b"\n")?;
        Ok(Recorder { w })
    }
    pub fn write_frame(&mut self, f: &Frame) -> std::io::Result<()> {
        serde_json::to_writer(&mut self.w, f).map_err(std::io::Error::other)?;
        self.w.write_all(b"\n")
    }
    pub fn finish(mut self) -> std::io::Result<()> {
        self.w.flush()
    }
}

pub struct Replay {
    pub header: ReplayHeader,
    pub frames: Vec<Frame>,
}

impl Replay {
    pub fn load(path: &Path) -> Result<Replay, String> {
        let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut lines = BufReader::new(f).lines();
        let first = lines.next().ok_or("empty replay file")?.map_err(|e| e.to_string())?;
        let header: ReplayHeader = serde_json::from_str(&first).map_err(|e| format!("bad header: {e}"))?;
        if header.version != REPLAY_VERSION {
            return Err(format!("unsupported replay version {}", header.version));
        }
        let mut frames = Vec::new();
        for (i, l) in lines.enumerate() {
            let l = l.map_err(|e| e.to_string())?;
            if l.trim().is_empty() {
                continue;
            }
            frames.push(serde_json::from_str::<Frame>(&l).map_err(|e| format!("frame {}: {e}", i + 1))?);
        }
        if frames.is_empty() {
            return Err("replay file has no frames".into());
        }
        Ok(Replay { header, frames })
    }
}

struct ReplaySource {
    devices: Vec<Device>,
    frames: Arc<Vec<Frame>>,
    cursor: usize,
}

impl MetricSource for ReplaySource {
    fn probe(&mut self, _c: &ProbeCtx) -> Probe {
        Probe::Available(self.devices.clone())
    }
    fn sample(&mut self, _now: Instant, _d: &Demand, out: &mut SampleSink) -> Result<()> {
        let f = &self.frames[self.cursor % self.frames.len()];
        self.cursor += 1;
        for d in &self.devices {
            if let Some((_, v)) = f.samples.iter().find(|(id, _)| id == &d.id) {
                out.push(&d.id, v.clone());
            }
        }
        Ok(())
    }
}
impl CpuSource for ReplaySource {}
impl MemorySource for ReplaySource {}
impl GpuSource for ReplaySource {}
impl NpuSource for ReplaySource {}
impl DiskSource for ReplaySource {}
impl NetworkSource for ReplaySource {}
impl EnergySource for ReplaySource {}
impl ThermalSource for ReplaySource {}

struct ReplayProcesses {
    frames: Arc<Vec<Frame>>,
    cursor: usize,
}

impl ProcessSource for ReplayProcesses {
    fn tick(&mut self, _n: Instant, t: f32, _d: &Demand) -> ProcessSnapshot {
        let f = &self.frames[self.cursor % self.frames.len()];
        self.cursor += 1;
        let mut p = f.processes.clone();
        p.t = t;
        p
    }
    fn details(&mut self, _pid: Pid, _s: &[DetailSection]) -> Vec<DetailsSnapshot> {
        vec![]
    }
}

pub struct ReplayPlatform {
    header: ReplayHeader,
    frames: Arc<Vec<Frame>>,
}

impl ReplayPlatform {
    pub fn open(path: &Path) -> Result<Self, String> {
        let r = Replay::load(path)?;
        Ok(ReplayPlatform { header: r.header, frames: Arc::new(r.frames) })
    }
    fn src(&self, kind: DeviceKind) -> Option<ReplaySource> {
        let devices: Vec<Device> = self.header.devices.iter().filter(|d| d.kind == kind).cloned().collect();
        (!devices.is_empty()).then(|| ReplaySource { devices, frames: self.frames.clone(), cursor: 0 })
    }
}

impl Platform for ReplayPlatform {
    fn name(&self) -> &'static str {
        "replay"
    }
    fn capabilities(&self) -> PlatformCaps {
        PlatformCaps { services: !self.header.services.is_empty(), startup: !self.header.startup.is_empty(), ..Default::default() }
    }
    fn cpu(&self) -> Option<Box<dyn CpuSource>> {
        self.src(DeviceKind::Cpu).map(|s| Box::new(s) as Box<dyn CpuSource>)
    }
    fn memory(&self) -> Option<Box<dyn MemorySource>> {
        self.src(DeviceKind::Memory).map(|s| Box::new(s) as Box<dyn MemorySource>)
    }
    fn gpus(&self) -> Vec<Box<dyn GpuSource>> {
        self.src(DeviceKind::Gpu).map(|s| Box::new(s) as Box<dyn GpuSource>).into_iter().collect()
    }
    fn npus(&self) -> Vec<Box<dyn NpuSource>> {
        self.src(DeviceKind::Npu).map(|s| Box::new(s) as Box<dyn NpuSource>).into_iter().collect()
    }
    fn disks(&self) -> Option<Box<dyn DiskSource>> {
        self.src(DeviceKind::Disk).map(|s| Box::new(s) as Box<dyn DiskSource>)
    }
    fn networks(&self) -> Option<Box<dyn NetworkSource>> {
        self.src(DeviceKind::Network).map(|s| Box::new(s) as Box<dyn NetworkSource>)
    }
    fn energy(&self) -> Option<Box<dyn EnergySource>> {
        self.src(DeviceKind::Energy).map(|s| Box::new(s) as Box<dyn EnergySource>)
    }
    fn thermals(&self) -> Option<Box<dyn ThermalSource>> {
        self.src(DeviceKind::Thermal).map(|s| Box::new(s) as Box<dyn ThermalSource>)
    }
    fn processes(&self) -> Box<dyn ProcessSource> {
        Box::new(ReplayProcesses { frames: self.frames.clone(), cursor: 0 })
    }
    fn process_controller(&self) -> Box<dyn ProcessController> {
        let table: Vec<(Pid, Pid)> = self.frames[0].processes.rows.iter().map(|r| (r.key.pid, r.ppid)).collect();
        let _ = parent_table; // generator table is not used for recorded data
        Box::new(FakeController::new(&table))
    }
    fn service_provider(&self) -> Option<Box<dyn ServiceProvider>> {
        None
    }
    fn startup_provider(&self) -> Option<Box<dyn StartupProvider>> {
        None
    }
    fn app_classifier(&self) -> Box<dyn AppClassifier> {
        Box::new(FakeClassifier)
    }
    fn privilege(&self) -> Box<dyn PrivilegeBroker> {
        Box::new(FakePrivilege::new(PrivilegeState::Standard))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FakePlatform};

    #[test]
    fn record_then_replay_round_trip() {
        let fake = FakePlatform::new(9);
        let devices = fake.devices();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.jsonl");
        let mut rec = Recorder::create(&path, devices.clone(), vec![], vec![]).unwrap();
        let mut procs = fake.processes();
        for i in 0..3 {
            let t = i as f32;
            let mut sink = SampleSink::new(t);
            let mut cpu = fake.cpu().unwrap();
            cpu.sample(Instant::now(), &Demand::default(), &mut sink).unwrap();
            let snap = procs.tick(Instant::now(), t, &Demand::default());
            rec.write_frame(&Frame { t, samples: sink.rows, processes: snap }).unwrap();
        }
        rec.finish().unwrap();
        let rp = ReplayPlatform::open(&path).unwrap();
        let mut p = rp.processes();
        let a = p.tick(Instant::now(), 0.0, &Demand::default());
        assert_eq!(a.rows.len(), 500);
        let mut cpu = rp.cpu().unwrap();
        let mut sink = SampleSink::new(0.0);
        cpu.sample(Instant::now(), &Demand::default(), &mut sink).unwrap();
        assert_eq!(sink.rows[0].0.as_str(), "cpu");
        assert!(!rp.gpus().is_empty());
    }
}
