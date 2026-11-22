//! GPU readings from the NVML management library, loaded at run time when the system has it.
use btm_core::model::GpuEngine;
use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, c_ulonglong, c_void, CString};

/// NVML's answer when the buffer for a query is too small (the size is then reported back).
const INSUFFICIENT_SIZE: c_int = 7;

type Handle = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: c_uint,
    _memory: c_uint,
}

#[repr(C)]
#[derive(Default)]
struct MemoryInfo {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessSample {
    pid: c_uint,
    time_stamp: c_ulonglong,
    sm: c_uint,
    _mem: c_uint,
    enc: c_uint,
    dec: c_uint,
}

/// How busy one process kept the engines of a device during the last sampling period, in percent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProcessUtil {
    pub sm: f32,
    pub encoder: f32,
    pub decoder: f32,
}

/// Values are `NaN` where the library cannot report them.
#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub busy: f32,
    pub encoder: f32,
    pub decoder: f32,
    pub vram_used: f32,
    pub temp: f32,
    pub power: f32,
}

impl Reading {
    pub fn engine(&self, e: GpuEngine) -> Option<f32> {
        let v = match e {
            GpuEngine::ThreeD => self.busy,
            GpuEngine::VideoEncode => self.encoder,
            GpuEngine::VideoDecode => self.decoder,
            _ => return None,
        };
        v.is_finite().then_some(v)
    }
}

pub struct Nvml {
    by_bus_id: unsafe extern "C" fn(*const c_char, *mut Handle) -> c_int,
    utilization: unsafe extern "C" fn(Handle, *mut Utilization) -> c_int,
    encoder: unsafe extern "C" fn(Handle, *mut c_uint, *mut c_uint) -> c_int,
    decoder: unsafe extern "C" fn(Handle, *mut c_uint, *mut c_uint) -> c_int,
    memory: unsafe extern "C" fn(Handle, *mut MemoryInfo) -> c_int,
    temperature: unsafe extern "C" fn(Handle, c_int, *mut c_uint) -> c_int,
    power: unsafe extern "C" fn(Handle, *mut c_uint) -> c_int,
    name: unsafe extern "C" fn(Handle, *mut c_char, c_uint) -> c_int,
    /// Missing from old drivers.
    process_utilization: Option<unsafe extern "C" fn(Handle, *mut ProcessSample, *mut c_uint, c_ulonglong) -> c_int>,
    shutdown: unsafe extern "C" fn() -> c_int,
    _library: Library,
}

impl Drop for Nvml {
    fn drop(&mut self) {
        // SAFETY: initialization succeeded and the library is still loaded.
        unsafe { (self.shutdown)() };
    }
}

/// # Safety
/// `T` must be the type of the exported function called `name`.
unsafe fn symbol<T: Copy>(lib: &Library, name: &str) -> Option<T> {
    lib.get::<T>(name.as_bytes()).ok().map(|symbol| *symbol)
}

fn query<T: Default>(f: impl FnOnce(&mut T) -> c_int) -> Option<T> {
    let mut v = T::default();
    (f(&mut v) == 0).then_some(v)
}

impl Nvml {
    pub(crate) fn shared() -> Option<std::sync::Arc<Self>> {
        static NVML: std::sync::OnceLock<Option<std::sync::Arc<Nvml>>> = std::sync::OnceLock::new();
        NVML.get_or_init(|| Self::load().map(std::sync::Arc::new)).clone()
    }

    /// `None` when the library is missing or fails to start.
    fn load() -> Option<Nvml> {
        // SAFETY: the driver library is trusted. Each symbol uses its NVML signature,
        // and the library outlives its function pointers.
        unsafe {
            let lib = ["libnvidia-ml.so.1", "libnvidia-ml.so"]
                .into_iter()
                .find_map(|name| Library::open(Some(name), RTLD_NOW | RTLD_LOCAL).ok())?;
            let init: unsafe extern "C" fn() -> c_int = symbol(&lib, "nvmlInit_v2")?;
            let by_bus_id = symbol(&lib, "nvmlDeviceGetHandleByPciBusId_v2")?;
            let utilization = symbol(&lib, "nvmlDeviceGetUtilizationRates")?;
            let encoder = symbol(&lib, "nvmlDeviceGetEncoderUtilization")?;
            let decoder = symbol(&lib, "nvmlDeviceGetDecoderUtilization")?;
            let memory = symbol(&lib, "nvmlDeviceGetMemoryInfo")?;
            let temperature = symbol(&lib, "nvmlDeviceGetTemperature")?;
            let power = symbol(&lib, "nvmlDeviceGetPowerUsage")?;
            let name = symbol(&lib, "nvmlDeviceGetName")?;
            let process_utilization = symbol(&lib, "nvmlDeviceGetProcessUtilization");
            let shutdown = symbol(&lib, "nvmlShutdown")?;
            if init() != 0 {
                return None;
            }
            Some(Nvml { by_bus_id, utilization, encoder, decoder, memory, temperature, power, name, process_utilization, shutdown, _library: lib })
        }
    }

    /// The device at a PCI address such as `0000:01:00.0`, as an opaque id for the other calls.
    pub fn device(&self, pci: &str) -> Option<usize> {
        let pci = CString::new(pci).ok()?;
        // SAFETY: `pci` is a valid C string and the handle is written by the library.
        let h = query(|h: &mut usize| unsafe { (self.by_bus_id)(pci.as_ptr(), h as *mut usize as *mut Handle) })?;
        (h != 0).then_some(h)
    }

    pub fn model(&self, dev: usize) -> Option<String> {
        let mut buf = [0 as c_char; 96];
        // SAFETY: the buffer is as long as the length passed.
        let ok = unsafe { (self.name)(dev as Handle, buf.as_mut_ptr(), buf.len() as c_uint) } == 0;
        let bytes: Vec<u8> = buf.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
        let text = String::from_utf8_lossy(&bytes).trim().to_string();
        (ok && !text.is_empty()).then_some(text)
    }

    /// Per-process utilization averaged over the samples since the sample time `since` (0 for the most
    /// recent samples), with the newest sample time to pass next. `None` when the driver cannot report it.
    pub fn process_utilization(&self, dev: usize, since: u64) -> Option<(HashMap<u32, ProcessUtil>, u64)> {
        let f = self.process_utilization?;
        let h = dev as Handle;
        let mut count: c_uint = 0;
        // SAFETY: without a buffer the library only reports how many samples there are.
        let rc = unsafe { f(h, std::ptr::null_mut(), &mut count, since) };
        if (rc != 0 && rc != INSUFFICIENT_SIZE) || count == 0 {
            return Some((HashMap::new(), since));
        }
        // Room for samples that arrive between the two calls.
        let mut buf = vec![ProcessSample::default(); count as usize + 16];
        let mut n = buf.len() as c_uint;
        // SAFETY: the buffer holds `n` samples.
        if unsafe { f(h, buf.as_mut_ptr(), &mut n, since) } != 0 {
            return Some((HashMap::new(), since));
        }
        buf.truncate(n as usize);
        let newest = buf.iter().map(|s| s.time_stamp).max().unwrap_or(since);
        let mut sums: HashMap<u32, (ProcessUtil, u32)> = HashMap::new();
        for s in buf {
            let (sum, n) = sums.entry(s.pid).or_insert((ProcessUtil { sm: 0.0, encoder: 0.0, decoder: 0.0 }, 0));
            sum.sm += s.sm as f32;
            sum.encoder += s.enc as f32;
            sum.decoder += s.dec as f32;
            *n += 1;
        }
        let out = sums
            .into_iter()
            .map(|(pid, (sum, n))| {
                let n = n as f32;
                (pid, ProcessUtil { sm: sum.sm / n, encoder: sum.encoder / n, decoder: sum.decoder / n })
            })
            .collect();
        Some((out, newest.max(since)))
    }

    pub fn total_memory(&self, dev: usize) -> Option<u64> {
        // SAFETY: the library fills the struct it is given.
        query(|m: &mut MemoryInfo| unsafe { (self.memory)(dev as Handle, m) }).map(|m| m.total)
    }

    pub fn read(&self, dev: usize) -> Reading {
        let h = dev as Handle;
        let nan = f32::NAN;
        // SAFETY (all calls below): the library fills the values it is given.
        let busy = query(|u: &mut Utilization| unsafe { (self.utilization)(h, u) }).map_or(nan, |u| u.gpu as f32);
        let mut period = 0;
        let encoder = query(|v: &mut c_uint| unsafe { (self.encoder)(h, v, &mut period) }).map_or(nan, |v| v as f32);
        let decoder = query(|v: &mut c_uint| unsafe { (self.decoder)(h, v, &mut period) }).map_or(nan, |v| v as f32);
        let vram_used = query(|m: &mut MemoryInfo| unsafe { (self.memory)(h, m) }).map_or(nan, |m| m.used as f32);
        let temp = query(|v: &mut c_uint| unsafe { (self.temperature)(h, 0, v) }).map_or(nan, |v| v as f32);
        let power = query(|v: &mut c_uint| unsafe { (self.power)(h, v) }).map_or(nan, |mw| mw as f32 / 1000.0);
        Reading { busy, encoder, decoder, vram_used, temp, power }
    }
}
