//! Deterministic disk scanner fixtures.
use btm_core::{
    diskmap::{DiskTree, FileList, RawTree, ScanMeta, NONE},
    traits::*,
    ActionError,
};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

pub struct FakeDiskScanner {
    seed: u64,
    current: Arc<Mutex<(u64, Option<Arc<DiskTree>>)>>,
}
impl FakeDiskScanner {
    pub fn new(seed: u64) -> Self {
        Self { seed, current: Arc::default() }
    }
}
pub fn synthetic(seed: u64, root: String, count: usize, fraction: u64, stopped: bool) -> DiskTree {
    let mut raw = RawTree {
        meta: ScanMeta { root: root.clone(), stopped, partial: stopped, ..Default::default() },
        ..Default::default()
    };
    raw.name_start.push(0);
    for i in 0..count {
        raw.parent.push(if i == 0 { NONE } else { ((i - 1) / 8) as u32 });
        let own =
            ((crate::rng::splitmix(seed ^ i as u64) % 1024 + 1) << (i % 4 * 3)) * 1024 * fraction
                / 16;
        raw.own.push(own);
        raw.size.push(own);
        let name = if i == 0 {
            root.clone()
        } else if i < 9 {
            ["home", "usr", "var", "opt", "data", "games", "media", "cache"][i - 1].to_string()
        } else {
            format!("Folder-{i}")
        };
        raw.names.extend_from_slice(name.as_bytes());
        raw.name_start.push(raw.names.len() as u32);
    }
    for i in (1..count).rev() {
        raw.size[raw.parent[i] as usize] += raw.size[i];
    }
    DiskTree::from_raw(raw)
}
impl DiskScanProvider for FakeDiskScanner {
    fn scan(
        &self,
        req: ScanRequest,
        cancel: Arc<AtomicBool>,
        tx: crossbeam_free::Sender<ScanEvent>,
    ) {
        let gen = req.gen;
        let old = {
            let mut c = self.current.lock().unwrap();
            c.0 = gen;
            c.1.take()
        };
        let (seed, current, failed) = (self.seed, self.current.clone(), tx.clone());
        if let Err(e) =
            std::thread::Builder::new().name("btm-fake-diskscan".into()).spawn(move || {
                drop(old);
                let mut step = 1;
                while step < 16 && !cancel.load(Ordering::Relaxed) {
                    tx.send(ScanEvent::Partial {
                        gen,
                        tree: Arc::new(synthetic(
                            seed,
                            req.root.to_string_lossy().into_owned(),
                            20000,
                            step,
                            false,
                        )),
                    });
                    std::thread::sleep(Duration::from_millis(150));
                    step += 1;
                }
                let tree = Arc::new(synthetic(
                    seed,
                    req.root.to_string_lossy().into_owned(),
                    20000,
                    step,
                    cancel.load(Ordering::Relaxed),
                ));
                {
                    let mut c = current.lock().unwrap();
                    if c.0 == gen {
                        c.1 = Some(tree.clone());
                    }
                }
                tx.send(ScanEvent::Done { gen, tree });
            })
        {
            failed.send(ScanEvent::Failed {
                gen,
                message: format!("Could not start fake scanner: {e}"),
            });
        }
    }
    fn files(&self, gen: u64, folder: u32) -> Option<FileList> {
        let c = self.current.lock().unwrap();
        if c.0 != gen {
            return None;
        }
        let own = *c.1.as_ref()?.own.get(folder as usize)?;
        Some(FileList::new(
            ["data.bin", "photo.png", "readme.txt", "notes.txt", "video.mp4"]
                .into_iter()
                .enumerate()
                .map(|(i, n)| (n.into(), if i == 0 { own / 2 } else { own / 8 }))
                .collect(),
        ))
    }
    fn mounts(&self) -> Result<Vec<DiskMount>, ActionError> {
        Ok([
            ("/", "/dev/fake0", "ext4"),
            ("/home", "/dev/fake1", "btrfs"),
            ("/mnt/bind", "/dev/fake1", "btrfs"),
            ("/proc", "proc", "proc"),
        ]
        .into_iter()
        .map(|(p, s, f)| DiskMount { root: p.into(), source: s.into(), fs_type: f.into() })
        .collect())
    }
}
pub struct FakeFolderPicker;
impl FolderPicker for FakeFolderPicker {
    fn pick_folder(&self, _: Option<&Path>) -> Result<Option<PathBuf>, ActionError> {
        Ok(Some("/home/fake".into()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deterministic_progress_and_mounts() {
        let a = synthetic(7, "/home".into(), 20000, 1, false);
        let b = synthetic(7, "/home".into(), 20000, 16, false);
        assert_eq!(a.size, synthetic(7, "/home".into(), 20000, 1, false).size);
        assert!(a.size.iter().zip(&b.size).all(|(a, b)| a <= b));
        assert_eq!(b.meta.root, "/home");
        let scanner = FakeDiskScanner::new(7);
        let mounts = scanner.mounts().unwrap();
        assert_eq!(mounts.len(), 4);
        assert_eq!(mounts[2].root, Path::new("/mnt/bind"));
        assert_eq!(mounts[1].source, mounts[2].source);

        let (tx, rx) = std::sync::mpsc::channel();
        scanner.scan(
            ScanRequest { root: mounts[2].root.clone(), gen: 5 },
            Arc::new(AtomicBool::new(true)),
            crossbeam_free::Sender::new(move |event| {
                let _ = tx.send(event);
            }),
        );
        let ScanEvent::Done { gen, tree } = rx.recv_timeout(Duration::from_secs(2)).unwrap() else {
            panic!("Expected the final partial tree");
        };
        assert_eq!(gen, 5);
        assert_eq!(tree.meta.root, "/mnt/bind");
        assert!(tree.meta.stopped);
    }
}
