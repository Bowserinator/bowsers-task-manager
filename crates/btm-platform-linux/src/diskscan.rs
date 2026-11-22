//! Background disk usage scans and mount enumeration.
use btm_core::diskmap::{DiskTree, FileList, RawTree, ScanMeta, NONE};
use btm_core::error::ActionError;
use btm_core::traits::{
    crossbeam_free::Sender, DiskMount, DiskScanProvider, ScanEvent, ScanRequest,
};
use diskuse_core::{FolderId, ReadTree, ScanOptions, Stop, Tree};
use std::os::unix::ffi::OsStringExt;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex,
};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Visibility {
    shown: Mutex<bool>,
    changed: Condvar,
}
#[derive(Default)]
pub struct LinuxDiskScanner {
    current: Arc<Mutex<(u64, Option<Arc<Tree>>)>>,
    visibility: Arc<Visibility>,
}

fn lower_priority() {
    // SAFETY: These calls apply valid priorities to the calling thread and its future workers.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        libc::syscall(libc::SYS_ioprio_set, 1, 0, (2 << 13) | 7);
    }
}

fn convert(tree: &Tree) -> DiskTree {
    let root = FolderId::ROOT;
    let mut raw = RawTree {
        meta: ScanMeta {
            root: tree.path(root).to_string_lossy().into_owned(),
            stopped: tree.stopped(),
            partial: tree.partial(root),
            ..Default::default()
        },
        ..Default::default()
    };
    raw.name_start.push(0);
    for id in tree.ids() {
        raw.parent.push(tree.parent(id).map_or(NONE, |p| p.index() as u32));
        raw.size.push(tree.size(id));
        raw.own.push(tree.own(id));
        raw.names.extend_from_slice(tree.name(id));
        raw.name_start.push(raw.names.len() as u32);
        if tree.error(id).is_some() {
            raw.meta.unreadable += 1;
        }
        if tree.other_device(id) && raw.meta.skipped_mounts.len() < 8 {
            raw.meta.skipped_mounts.push(tree.path(id).to_string_lossy().into_owned());
        }
    }
    DiskTree::from_raw(raw)
}

impl DiskScanProvider for LinuxDiskScanner {
    fn scan(&self, req: ScanRequest, cancel: Arc<AtomicBool>, tx: Sender<ScanEvent>) {
        let gen = req.gen;
        let old = {
            let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
            current.0 = gen;
            current.1.take()
        };
        let (current, visibility, failed) =
            (self.current.clone(), self.visibility.clone(), tx.clone());
        let result = std::thread::Builder::new().name("btm-diskscan".into()).spawn(move || {
            drop(old);
            // diskuse creates its own rayon pool here; its threads inherit this thread's priorities.
            lower_priority();
            let mut opts = ScanOptions::default();
            opts.stop = Stop::new(move || cancel.load(Ordering::Relaxed));
            let finished = Arc::new(AtomicBool::new(false));
            let mut poller = None;
            let result = diskuse_core::scan_live(&req.root, &opts, |progress| {
                let (done, visibility, tx) = (finished.clone(), visibility.clone(), tx.clone());
                poller = std::thread::Builder::new()
                    .name("btm-diskpoll".into())
                    .spawn(move || {
                        let mut delay = Duration::from_millis(250);
                        loop {
                            let mut shown = visibility.shown.lock().unwrap_or_else(|e| e.into_inner());
                            if !*shown && !done.load(Ordering::Relaxed) {
                                shown = visibility
                                    .changed
                                    .wait_while(shown, |shown| {
                                        !*shown && !done.load(Ordering::Relaxed)
                                    })
                                    .unwrap_or_else(|e| e.into_inner());
                            } else {
                                shown = visibility.changed.wait_timeout(shown, delay)
                                    .unwrap_or_else(|e| e.into_inner()).0;
                            }
                            if done.load(Ordering::Relaxed) {
                                break;
                            }
                            if !*shown {
                                continue;
                            }
                            drop(shown);
                            let start = Instant::now();
                            if let Some(tree) = progress.snapshot() {
                                tx.send(ScanEvent::Partial { gen, tree: Arc::new(convert(&tree)) });
                            }
                            delay =
                                Duration::from_millis(250).max(start.elapsed().saturating_mul(8));
                        }
                    })
                    .ok();
            });
            {
                let _shown = visibility.shown.lock().unwrap_or_else(|e| e.into_inner());
                finished.store(true, Ordering::Relaxed);
                visibility.changed.notify_all();
            }
            if let Some(poller) = poller {
                let _ = poller.join();
            }
            match result {
                Ok(tree) => {
                    let neutral = Arc::new(convert(&tree));
                    let mut current = current.lock().unwrap_or_else(|e| e.into_inner());
                    if current.0 == gen {
                        current.1 = Some(Arc::new(tree));
                    }
                    drop(current);
                    tx.send(ScanEvent::Done { gen, tree: neutral });
                }
                Err(e) => tx.send(ScanEvent::Failed {
                    gen,
                    message: format!("Could not scan {}: {e}", req.root.display()),
                }),
            }
        });
        if let Err(e) = result {
            failed
                .send(ScanEvent::Failed { gen, message: format!("Could not start scanner: {e}") });
        }
    }
    fn files(&self, gen: u64, folder: u32) -> Option<FileList> {
        let tree = {
            let current = self.current.lock().unwrap_or_else(|e| e.into_inner());
            if current.0 != gen {
                return None;
            }
            current.1.clone()?
        };
        let id = tree.folder(folder as usize)?;
        let files = tree.files(id, false).ok()?;
        Some(FileList::new(
            files
                .into_iter()
                .map(|f| (String::from_utf8_lossy(&f.name).into_owned(), f.bytes))
                .collect(),
        ))
    }
    fn mounts(&self) -> Result<Vec<DiskMount>, ActionError> {
        let bytes = std::fs::read("/proc/self/mountinfo")
            .map_err(|e| ActionError::new("List mounts", e.raw_os_error(), None, e.to_string()))?;
        parse_mounts(&bytes).map_err(|e| ActionError::new("List mounts", None, None, e))
    }
    fn set_visible(&self, shown: bool) {
        *self.visibility.shown.lock().unwrap_or_else(|e| e.into_inner()) = shown;
        self.visibility.changed.notify_all();
    }
}

fn unescape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b))
        {
            out.push(
                ((bytes[i + 1] - b'0') as u16 * 64
                    + (bytes[i + 2] - b'0') as u16 * 8
                    + (bytes[i + 3] - b'0') as u16) as u8,
            );
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}
fn parse_mounts(text: &[u8]) -> Result<Vec<DiskMount>, String> {
    let mut mounts = Vec::new();
    for line in text.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let f: Vec<_> = line.split(|b| *b == b' ').collect();
        let sep = f.iter().position(|f| *f == b"-").ok_or("Invalid mount information")?;
        if sep < 6 || f.len() <= sep + 2 {
            return Err("Invalid mount information".into());
        }
        mounts.push(DiskMount {
            root: std::ffi::OsString::from_vec(unescape(f[4])).into(),
            source: String::from_utf8_lossy(&unescape(f[sep + 2])).into_owned(),
            fs_type: String::from_utf8_lossy(f[sep + 1]).into_owned(),
        });
    }
    mounts.sort_by(|a, b| a.root.cmp(&b.root));
    Ok(mounts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    #[test]
    fn tree_is_thread_safe_and_accounting_matches() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Tree>();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("child")).unwrap();
        std::fs::write(dir.path().join("child/data"), vec![1; 10000]).unwrap();
        let t = diskuse_core::scan(dir.path(), &ScanOptions::default()).unwrap();
        let neutral = convert(&t);
        assert_eq!(neutral.size[0], t.size(FolderId::ROOT));
        assert_eq!(neutral.len(), t.len());
        let mut opts = ScanOptions::default();
        opts.stop = Stop::new(|| true);
        assert!(diskuse_core::scan(dir.path(), &opts).unwrap().stopped());
    }
    #[test]
    fn all_mounts_and_lossless_escaped_paths() {
        let rows = parse_mounts(b"1 0 8:1 / / rw - ext4 /dev/a rw\n2 1 8:1 /bind /bind\\040here rw - ext4 /dev/a rw\n3 1 0:1 / /proc rw - proc proc rw\n4 1 0:2 / /bad\\377 rw - tmpfs tmpfs rw\n").unwrap();
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().any(|m| m.root.as_os_str().as_bytes() == b"/bad\xff"));
        assert!(rows
            .iter()
            .any(|m| m.root == std::path::Path::new("/bind here") && m.source == "/dev/a"));
        assert!(parse_mounts(b"broken").is_err());
    }
}
