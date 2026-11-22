//! Bounded reads from the local systemd journal.
use btm_core::journal::{JournalBatch, JournalEntry, JournalFilter};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::OnceLock;

#[repr(C)]
struct Handle { _opaque: [u8; 0] }

macro_rules! journal_api {
    ($($name:ident: $ty:ty),+ $(,)?) => {
        struct Api {
            $($name: $ty,)+
            _library: libloading::Library,
        }

        impl Api {
            fn load() -> Result<Self, libloading::Error> {
                // SAFETY: The soname identifies the systemd ABI. The signatures below match its C API.
                unsafe {
                    let library = libloading::Library::new("libsystemd.so.0")?;
                    Ok(Self {
                        $($name: *library.get::<$ty>(concat!("sd_journal_", stringify!($name), "\0").as_bytes())?,)+
                        _library: library,
                    })
                }
            }
        }
    };
}

journal_api! {
    open: unsafe extern "C" fn(*mut *mut Handle, c_int) -> c_int,
    close: unsafe extern "C" fn(*mut Handle),
    get_data: unsafe extern "C" fn(*mut Handle, *const c_char, *mut *const c_void, *mut usize) -> c_int,
    set_data_threshold: unsafe extern "C" fn(*mut Handle, usize) -> c_int,
    add_match: unsafe extern "C" fn(*mut Handle, *const c_void, usize) -> c_int,
    seek_tail: unsafe extern "C" fn(*mut Handle) -> c_int,
    previous: unsafe extern "C" fn(*mut Handle) -> c_int,
    get_realtime_usec: unsafe extern "C" fn(*mut Handle, *mut u64) -> c_int,
}

fn api() -> io::Result<&'static Api> {
    static API: OnceLock<Result<Api, libloading::Error>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref()
        .map_err(|error| io::Error::new(io::ErrorKind::Unsupported, format!("Journal library unavailable: {error}")))
}
use std::io;
use std::ptr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_ROWS: usize = 5_000;
const ROW_BYTES: usize = crate::MAX_FRAME - 1024;
const FIELD_BYTES: usize = 4096;

pub fn systemd_booted() -> bool {
    std::path::Path::new("/run/systemd/system").is_dir() && api().is_ok()
}

struct Journal(*mut Handle, &'static Api);

impl Drop for Journal {
    fn drop(&mut self) {
        // SAFETY: This handle was opened by libsystemd and this is its only owner.
        unsafe { (self.1.close)(self.0) };
    }
}

impl Journal {
    fn field(&self, field: &CStr) -> Option<String> {
        let mut data = ptr::null();
        let mut len = 0;
        // SAFETY: The handle is valid and the out pointers are writable.
        if unsafe { (self.1.get_data)(self.0, field.as_ptr(), &mut data, &mut len) } < 0 || data.is_null() {
            return None;
        }
        // SAFETY: On success this buffer has len bytes, valid until the next journal call.
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len.min(FIELD_BYTES)) };
        let value = bytes.strip_prefix(field.to_bytes())?.strip_prefix(b"=")?;
        let mut text = String::from_utf8_lossy(value).replace('\0', "�");
        if len >= FIELD_BYTES {
            text.push('…');
        }
        Some(text)
    }
}

fn check(rc: i32) -> io::Result<i32> {
    if rc < 0 { Err(io::Error::from_raw_os_error(-rc)) } else { Ok(rc) }
}

pub fn read(filter: JournalFilter) -> io::Result<JournalBatch> {
    if !filter.is_valid() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid journal filter"));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_micros() as u64;
    let cutoff = now.saturating_sub(u64::from(filter.hours) * 3_600_000_000);
    let api = api()?;
    let mut handle = ptr::null_mut();
    const LOCAL_ONLY: c_int = 1;
    // SAFETY: handle is writable; on success it holds a new journal owned by this thread.
    check(unsafe { (api.open)(&mut handle, LOCAL_ONLY) })?;
    let journal = Journal(handle, api);
    // SAFETY: The journal is open and not shared with any other thread.
    unsafe {
        check((api.set_data_threshold)(journal.0, FIELD_BYTES))?;
        // libsystemd ORs matches on the same field.
        for level in 0..=filter.priority {
            let rule = format!("PRIORITY={level}");
            check((api.add_match)(journal.0, rule.as_ptr().cast(), rule.len()))?;
        }
        check((api.seek_tail)(journal.0))?;
    }

    let mut batch = JournalBatch::default();
    let mut bytes_left = ROW_BYTES;
    loop {
        if Instant::now() >= deadline {
            batch.truncated = true;
            break;
        }
        // SAFETY: The journal is open and not shared with any other thread.
        if check(unsafe { (api.previous)(journal.0) })? == 0 {
            break;
        }
        let mut usec = 0;
        // SAFETY: The journal is positioned on an entry and usec is writable.
        check(unsafe { (api.get_realtime_usec)(journal.0, &mut usec) })?;
        if usec < cutoff {
            break;
        }
        if usec > now {
            continue;
        }
        let Some(priority) = journal.field(c"PRIORITY").and_then(|v| v.parse::<u8>().ok()) else { continue };
        if priority > filter.priority {
            continue;
        }
        let entry = JournalEntry {
            epoch_secs: usec / 1_000_000,
            priority,
            source: [c"SYSLOG_IDENTIFIER", c"_SYSTEMD_UNIT", c"_SYSTEMD_USER_UNIT", c"_COMM"]
                .into_iter().find_map(|f| journal.field(f).filter(|s| !s.is_empty())).unwrap_or_default(),
            message: journal.field(c"MESSAGE").unwrap_or_default(),
            pid: journal.field(c"_PID").and_then(|v| v.parse().ok()),
        };
        if !push_entry(&mut batch, &mut bytes_left, entry)? {
            break;
        }
    }
    Ok(batch)
}

fn push_entry(batch: &mut JournalBatch, bytes_left: &mut usize, entry: JournalEntry) -> io::Result<bool> {
    let len = serde_json::to_vec(&entry)?.len() + 1;
    if batch.entries.len() == MAX_ROWS || len > *bytes_left {
        batch.truncated = true;
        return Ok(false);
    }
    *bytes_left -= len;
    batch.entries.push(entry);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_serialized_frame_budget_even_for_escaped_fields() {
        let mut batch = JournalBatch::default();
        let mut bytes_left = ROW_BYTES;
        loop {
            let entry = JournalEntry {
                epoch_secs: 0, priority: 4, source: String::new(), message: "\u{0001}".repeat(FIELD_BYTES), pid: None,
            };
            if !push_entry(&mut batch, &mut bytes_left, entry).unwrap() {
                break;
            }
        }
        assert!(batch.truncated && batch.entries.len() < MAX_ROWS);
        assert!(crate::write_frame(&mut io::sink(), &crate::Response::Journal(batch)).is_ok());
    }
}
