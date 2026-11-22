//! Disk scanner state and worker-to-window bridge.
use crate::{
    app::{Shared, State},
    pages::{on, sync_model, vec_model},
    util::name_tint,
    DiskMountRow, MainWindow, SunSlice,
};
use btm_core::{diskmap::*, traits::*, units, window::WindowMode, Tab};
use slint::{ComponentHandle, Model, Timer, TimerMode, VecModel};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

enum Event {
    Scan(ScanEvent),
    Mounts(u64, Result<Vec<DiskMount>, String>),
    Picked(u64, Result<Option<PathBuf>, String>),
    PathChecked(u64, Result<PathBuf, String>),
    Miss(u64, u32),
}
struct Animation {
    from: View,
    to: View,
    start: Instant,
    duration: f32,
    union: Vec<(Slice, bool, bool)>,
}
pub struct DiskView {
    shared: std::rc::Weak<std::cell::RefCell<State>>,
    gen: u64,
    cancel: Arc<AtomicBool>,
    tree: Option<Arc<DiskTree>>,
    cache: FileCache,
    focus: u32,
    root: PathBuf,
    side: f32,
    slices: Vec<Slice>,
    rows: Rc<VecModel<SunSlice>>,
    hit: HitTable,
    hover: Option<usize>,
    timer: Timer,
    clear: Timer,
    animation: Option<Animation>,
    shown: bool,
    inbox: Arc<Mutex<Vec<Event>>>,
    requests: Option<mpsc::Sender<(u64, u32)>>,
    pending: HashSet<u32>,
    mounts: Vec<DiskMount>,
    selected_mount: Option<usize>,
    mount_gen: u64,
    picker_gen: u64,
    picking: bool,
    scanning: bool,
}
impl Default for DiskView {
    fn default() -> Self {
        Self {
            shared: std::rc::Weak::new(),
            gen: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            tree: None,
            cache: FileCache::default(),
            focus: 0,
            root: PathBuf::new(),
            side: 500.0,
            slices: vec![],
            rows: Rc::new(VecModel::default()),
            hit: HitTable::default(),
            hover: None,
            timer: Timer::default(),
            clear: Timer::default(),
            animation: None,
            shown: false,
            inbox: Arc::default(),
            requests: None,
            pending: HashSet::new(),
            mounts: vec![],
            selected_mount: None,
            mount_gen: 0,
            picker_gen: 0,
            picking: false,
            scanning: false,
        }
    }
}
impl Drop for DiskView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
fn post(inbox: &Arc<Mutex<Vec<Event>>>, weak: &slint::Weak<MainWindow>, event: Event) {
    let mut q = inbox.lock().unwrap();
    let wake = q.is_empty();
    if let Event::Scan(ScanEvent::Partial { gen, .. } | ScanEvent::Done { gen, .. }) = &event {
        q.retain(|e| !matches!(e, Event::Scan(ScanEvent::Partial { gen: old, .. }) if old == gen));
    }
    q.push(event);
    drop(q);
    if wake {
        let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_disk_ready());
    }
}
fn show_mount(fs_type: &str) -> bool {
    !matches!(
        fs_type,
        "proc" | "sysfs" | "cgroup" | "cgroup2" | "devpts" | "devtmpfs" | "mqueue"
            | "securityfs" | "debugfs" | "tracefs" | "configfs" | "pstore" | "bpf"
            | "efivarfs" | "fusectl" | "binfmt_misc" | "nsfs" | "autofs" | "rpc_pipefs"
    )
}

fn middle_elide(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if limit == 1 {
        return if text.chars().count() <= 1 { text.into() } else { "…".into() };
    }
    let len = text.chars().count();
    if len <= limit {
        return text.into();
    }
    let head = (limit - 1) / 3;
    let tail = limit - 1 - head;
    let prefix_end = text.char_indices().nth(head).unwrap().0;
    let suffix_start = text.char_indices().nth(len - tail).unwrap().0;
    format!("{}…{}", &text[..prefix_end], &text[suffix_start..])
}

fn hover_chain(key: SliceKey, parents: &[u32], focus: u32) -> impl Iterator<Item = SliceKey> + '_ {
    let parent = match key {
        SliceKey::Folder(id) => parents[id as usize],
        SliceKey::FilesBlock(id) | SliceKey::SmallFolders { parent: id, .. } => id,
        SliceKey::File { folder, .. } | SliceKey::SmallFiles { folder, .. } => folder,
    };
    std::iter::once(key).chain(
        std::iter::successors(Some(parent), |&id| (id != 0).then(|| parents[id as usize]))
            .take_while(move |&id| id != focus && id != 0)
            .map(SliceKey::Folder),
    )
}

fn set_center_path(ui: &MainWindow, label: &str, scanning: bool) {
    let wrap = |text: &str| {
        let text = text.replace('/', "/\u{200b}");
        slint::SharedString::from(if scanning { format!("Scanning…\n{text}") } else { text })
    };
    ui.set_disk_center_path(wrap(label));
    ui.set_disk_center_path_short(wrap(&middle_elide(label, 32)));
    ui.set_disk_center_path_minimal(wrap(&middle_elide(label, 14)));
}

fn percent(bytes: u64, total: u64) -> String {
    if total == 0 {
        "0%".into()
    } else {
        units::format_percent((bytes as f64 / total as f64 * 100.0) as f32)
    }
}
impl DiskView {
    fn center(&self, ui: &MainWindow, hover: Option<usize>) {
        let Some(t) = &self.tree else { return };
        let (label, bytes) = hover
            .and_then(|i| self.slices.get(i))
            .map(|s| {
                let label = match s.key {
                    SliceKey::Folder(id) => t.path(id),
                    SliceKey::FilesBlock(id) => format!("Files in {}", t.path(id)),
                    SliceKey::File { folder, idx } => format!(
                        "{}/{}",
                        t.path(folder).trim_end_matches('/'),
                        self.cache.get(folder).map_or("File", |f| f.name(idx))
                    ),
                    SliceKey::SmallFolders { parent, first } => format!(
                        "{} smaller folders in {}",
                        t.children(parent).len() - first as usize,
                        t.path(parent)
                    ),
                    SliceKey::SmallFiles { folder, first } => format!(
                        "{} smaller files in {}",
                        self.cache
                            .get(folder)
                            .map_or(0, |f| f.count.saturating_sub(first as usize)),
                        t.path(folder)
                    ),
                };
                (label, s.len)
            })
            .unwrap_or_else(|| (t.path(self.focus), t.size[self.focus as usize]));
        set_center_path(ui, &label, self.scanning);
        ui.set_disk_center_size(units::format_bytes_precise(bytes).into());
        ui.set_disk_center_percent(percent(bytes, t.size[self.focus as usize]).into());
    }
    fn clear_hover(&mut self, ui: &MainWindow) {
        self.hover = None;
        ui.set_disk_dim(0.0);
        ui.set_disk_over_folder(false);
        self.center(ui, None);
        let weak = ui.as_weak();
        self.clear.start(TimerMode::SingleShot, Duration::from_millis(140), move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_disk_lit(Default::default());
            }
        });
    }
    fn row(&self, s: &Slice, v: &View, p: &Params, alpha: f32, buffer: &mut String) -> SunSlice {
        let Some(t) = &self.tree else { return SunSlice::default() };
        let Some(placed) = place(s, v, p) else { return SunSlice::default() };
        crate::sunburst::path(buffer, placed, p.side);
        let (tint, extra) = match s.key {
            SliceKey::Folder(id) => (name_tint(t.name(id)), 0.0),
            SliceKey::File { folder, idx } => {
                let ext = self
                    .cache
                    .get(folder)
                    .map(|f| f.name(idx))
                    .and_then(|n| n.rsplit_once('.').map(|(_, e)| e))
                    .unwrap_or("");
                (name_tint(ext), 0.2)
            }
            _ => (10, 0.0),
        };
        SunSlice {
            commands: buffer.as_str().into(),
            tint,
            fade: ((s.depth as f32 - v.depth - 1.0).max(0.0) * 0.1 + extra).min(0.8),
            alpha: placed.alpha * alpha,
        }
    }
    fn collect(&self, v: &View) -> (Vec<Slice>, Vec<u32>) {
        let (mut s, mut want) = (vec![], vec![]);
        if let Some(t) = &self.tree {
            collect(t, &self.cache, v, &Params::new(self.side), &mut s, &mut want);
        }
        (s, want)
    }
    fn rebuild(&mut self, ui: &MainWindow) {
        if !self.shown {
            return;
        }
        self.animation = None;
        self.timer.stop();
        self.clear_hover(ui);
        let Some(t) = &self.tree else { return };
        let v = View::of(t, self.focus);
        let p = Params::new(self.side);
        let (s, want) = self.collect(&v);
        let mut buffer = String::new();
        let rows = s.iter().map(|s| self.row(s, &v, &p, 1.0, &mut buffer)).collect();
        sync_model(&self.rows, rows);
        self.hit = if self.scanning {
            HitTable::default()
        } else {
            HitTable::new(&s.iter().map(|s| place(s, &v, &p)).collect::<Vec<_>>(), &p)
        };
        let used: HashSet<_> = s
            .iter()
            .filter_map(|s| match s.key {
                SliceKey::File { folder, .. } | SliceKey::SmallFiles { folder, .. } => Some(folder),
                _ => None,
            })
            .collect();
        for folder in used {
            self.cache.touch(folder);
        }
        self.slices = s;
        ui.set_disk_hole(p.hole);
        crate::sunburst::path(
            &mut buffer,
            Placed {
                a0: 0.0,
                a1: 1.0,
                r_in: p.hole,
                r_out: p.hole + p.ring_w * p.rings as f32,
                alpha: 1.0,
            },
            p.side,
        );
        ui.set_disk_dimmer_path(buffer.into());
        self.center(ui, None);
        if !self.scanning {
            for folder in want {
                if self.pending.insert(folder) {
                    if let Some(tx) = &self.requests {
                        let _ = tx.send((self.gen, folder));
                    }
                }
            }
        }
    }
    fn animate(&mut self, ui: &MainWindow, to: View, duration: f32) {
        let Some(t) = &self.tree else { return };
        let from = View::of(t, self.focus);
        let mut union: Vec<_> = self.slices.iter().map(|s| (*s, true, false)).collect();
        let index: HashMap<_, _> =
            union.iter().enumerate().map(|(i, (s, _, _))| (s.key, i)).collect();
        for s in self.collect(&to).0 {
            if let Some(&i) = index.get(&s.key) {
                union[i].2 = true;
            } else {
                union.push((s, false, true));
            }
        }
        self.focus = to.focus;
        self.clear_hover(ui);
        self.clear.stop();
        ui.set_disk_lit(Default::default());
        self.rows.set_vec(vec![SunSlice::default(); union.len()]);
        self.animation = Some(Animation { from, to, start: Instant::now(), duration, union });
        self.frame(ui);
    }
    fn frame(&mut self, ui: &MainWindow) {
        let Some(a) = &self.animation else { return };
        let t = (a.start.elapsed().as_secs_f32() / a.duration).min(1.0);
        if t >= 1.0 {
            self.rebuild(ui);
            return;
        }
        let s = ease(t);
        let v = zoom(&a.from, &a.to, s);
        let p = Params::new(self.side);
        let mut buffer = String::new();
        for (i, (slice, was, will)) in a.union.iter().enumerate() {
            let alpha = match (*was, *will) {
                (true, true) => 1.0,
                (true, false) => 1.0 - s,
                _ => s,
            };
            self.rows.set_row_data(i, self.row(slice, &v, &p, alpha, &mut buffer));
        }
    }
}
pub fn resize(ui: &MainWindow, st: &mut State, side: f32) {
    if (st.disk.side - side).abs() > 0.5 {
        st.disk.side = side;
        st.disk.rebuild(ui);
    }
}
pub fn visible(ui: &MainWindow, st: &mut State) {
    let shown = st.window_visible
        && st.mode != WindowMode::Compact
        && st.tabs.current() == Tab::DiskScanner;
    if shown == st.disk.shown {
        return;
    }
    st.disk.shown = shown;
    if let Some(p) = &st.backend.disk {
        p.set_visible(shown);
    }
    if !shown {
        st.disk.timer.stop();
        st.disk.animation = None;
        st.disk.clear.stop();
        st.disk.mount_gen += 1;
        if !st.disk.picking {
            st.disk.picker_gen += 1;
        }
        ui.set_disk_mount_open(false);
        ui.set_disk_path_open(false);
        ui.set_disk_path_checking(false);
        ui.set_disk_lit(Default::default());
        ui.set_disk_dim(0.0);
    } else {
        st.disk.rebuild(ui);
    }
}
pub fn shutdown(st: &mut State) {
    st.disk.cancel.store(true, Ordering::Relaxed);
    st.disk.timer.stop();
    st.disk.clear.stop();
}
fn folder_path(root: &Path, tree: &DiskTree, mut id: u32) -> PathBuf {
    let mut names = Vec::new();
    while id != 0 {
        names.push(OsStr::from_bytes(tree.name_bytes(id)));
        id = tree.parent[id as usize];
    }
    let mut path = root.to_path_buf();
    path.extend(names.into_iter().rev());
    path
}

fn start(ui: &MainWindow, st: &mut State, root: PathBuf) {
    let Some(p) = &st.backend.disk else {
        ui.set_disk_status("Disk scanning is not available.".into());
        return;
    };
    let d = &mut st.disk;
    d.cancel.store(true, Ordering::Relaxed);
    d.cancel = Arc::new(AtomicBool::new(false));
    d.gen += 1;
    d.cache = FileCache::default();
    d.pending.clear();
    d.focus = 0;
    d.root = root.clone();
    d.scanning = true;
    d.timer.stop();
    d.animation = None;
    if let Some(old) = d.tree.take() {
        std::thread::spawn(move || drop(old));
    }
    d.rows.set_vec(vec![]);
    d.slices.clear();
    d.hit = HitTable::default();
    d.clear_hover(ui);
    ui.set_disk_lit(Default::default());
    ui.set_disk_has_tree(false);
    ui.set_disk_scanning(true);
    set_center_path(ui, &root.to_string_lossy(), true);
    ui.set_disk_center_size("0 B".into());
    ui.set_disk_center_percent("0%".into());
    ui.set_disk_status("Scanning allocated bytes. Symlinks and other devices are skipped. Same-device bind mounts may be included.".into());
    let (inbox, weak) = (d.inbox.clone(), ui.as_weak());
    p.scan(
        ScanRequest { root, gen: d.gen },
        d.cancel.clone(),
        crossbeam_free::Sender::new(move |e| post(&inbox, &weak, Event::Scan(e))),
    );
}
fn mounts(ui: &MainWindow, st: &mut State) {
    let Some(p) = st.backend.disk.clone() else {
        ui.set_disk_status("Disk scanning is not available.".into());
        return;
    };
    st.disk.mount_gen += 1;
    let id = st.disk.mount_gen;
    ui.set_disk_mount_open(true);
    ui.set_disk_mount_loading(true);
    ui.set_disk_mount_selected(-1);
    ui.set_disk_mount_error("".into());
    ui.set_disk_mount_rows(vec_model(vec![]));
    st.disk.mounts.clear();
    st.disk.selected_mount = None;
    let (inbox, weak) = (st.disk.inbox.clone(), ui.as_weak());
    let result = std::thread::Builder::new().name("btm-mounts".into()).spawn(move || {
        post(&inbox, &weak, Event::Mounts(id, p.mounts().map_err(|e| e.to_string())))
    });
    if let Err(e) = result {
        ui.set_disk_mount_loading(false);
        ui.set_disk_mount_error(format!("Could not list mounts: {e}").into());
    }
}
fn ready(ui: &MainWindow, st: &mut State) {
    let events = std::mem::take(&mut *st.disk.inbox.lock().unwrap());
    for event in events {
        match event {
            Event::Scan(e @ (ScanEvent::Partial { .. } | ScanEvent::Done { .. })) => {
                let (gen, tree, done) = match e {
                    ScanEvent::Partial { gen, tree } => (gen, tree, false),
                    ScanEvent::Done { gen, tree } => (gen, tree, true),
                    _ => unreachable!(),
                };
                if gen != st.disk.gen {
                    continue;
                }
                st.disk.scanning = !done;
                ui.set_disk_scanning(!done);
                ui.set_disk_has_tree(true);
                if let Some(old) = st.disk.tree.replace(tree) {
                    std::thread::spawn(move || drop(old));
                }
                st.disk.focus = 0;
                if done {
                    let t = st.disk.tree.as_ref().unwrap();
                    let skipped = if t.meta.skipped_mounts.is_empty() {
                        String::new()
                    } else {
                        format!(" Skipped mounts: {}.", t.meta.skipped_mounts.join(", "))
                    };
                    let result =
                        if t.meta.stopped { "Stopped (partial results)" } else { "Scan complete" };
                    let unreadable = if t.meta.unreadable == 0 {
                        String::new()
                    } else {
                        format!(
                            " {} folders could not be read; sizes are lower bounds.",
                            t.meta.unreadable
                        )
                    };
                    ui.set_disk_status(
                        format!(
                            "{result} · {} folders · size on disk.{unreadable}{skipped}",
                            t.len()
                        )
                        .into(),
                    );
                }
                st.disk.rebuild(ui);
            }
            Event::Scan(ScanEvent::FilesReady { gen, folder, list }) if gen == st.disk.gen => {
                st.disk.pending.remove(&folder);
                st.disk.cache.insert(folder, list);
                if st.disk.shown && !st.disk.scanning && st.disk.animation.is_none() {
                    let to = View::of(st.disk.tree.as_ref().unwrap(), st.disk.focus);
                    st.disk.animate(ui, to, 0.18);
                    start_timer(ui, st);
                }
            }
            Event::Scan(ScanEvent::Failed { gen, message }) if gen == st.disk.gen => {
                st.disk.scanning = false;
                ui.set_disk_scanning(false);
                ui.set_disk_status(message.as_str().into());
                if st.disk.shown
                    && !ui.get_modal_open()
                    && !ui.get_disk_mount_open()
                    && !ui.get_disk_path_open()
                {
                    crate::app::show_modal(ui, "Disk scan failed", &message);
                }
                st.disk.rebuild(ui);
            }
            Event::Mounts(id, result) if id == st.disk.mount_gen && ui.get_disk_mount_open() => {
                ui.set_disk_mount_loading(false);
                match result {
                    Ok(mut m) => {
                        m.retain(|mount| show_mount(&mount.fs_type));
                        ui.set_disk_mount_rows(vec_model(
                            m.iter()
                                .map(|m| DiskMountRow {
                                    path: m.root.to_string_lossy().into_owned().into(),
                                    source: m.source.as_str().into(),
                                    fs_type: m.fs_type.as_str().into(),
                                })
                                .collect(),
                        ));
                        st.disk.mounts = m;
                    }
                    Err(e) => ui.set_disk_mount_error(format!("Could not list mounts: {e}").into()),
                }
            }
            Event::Picked(id, result) if id == st.disk.picker_gen => {
                st.disk.picking = false;
                ui.set_disk_picking(false);
                match result {
                    Ok(Some(path)) => start(ui, st, path),
                    Ok(None) => {}
                    Err(e) if st.disk.shown => {
                        ui.set_disk_path_error(e.into());
                        ui.set_disk_path_open(true);
                    }
                    Err(_) => {}
                }
            }
            Event::PathChecked(id, result)
                if id == st.disk.picker_gen && ui.get_disk_path_open() =>
            {
                ui.set_disk_path_checking(false);
                match result {
                    Ok(path) => {
                        ui.set_disk_path_open(false);
                        start(ui, st, path);
                        ui.invoke_refocus();
                    }
                    Err(e) => ui.set_disk_path_error(e.into()),
                }
            }
            Event::Miss(gen, folder) if gen == st.disk.gen => {
                st.disk.pending.remove(&folder);
            }
            _ => {}
        }
    }
}
fn start_timer(ui: &MainWindow, st: &mut State) {
    let (weak, s) = (ui.as_weak(), st.disk.shared.clone());
    st.disk.timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
        if let (Some(ui), Some(s)) = (weak.upgrade(), s.upgrade()) {
            s.borrow_mut().disk.frame(&ui);
        }
    });
}
pub fn wire(ui: &MainWindow, state: &Shared) {
    ui.set_disk_slices(state.borrow().disk.rows.clone().into());
    let (tx, rx) = mpsc::channel();
    state.borrow_mut().disk.requests = Some(tx);
    if let Some(provider) = state.borrow().backend.disk.clone() {
        let (inbox, weak) = (state.borrow().disk.inbox.clone(), ui.as_weak());
        std::thread::spawn(move || {
            while let Ok((gen, folder)) = rx.recv() {
                let e = match provider.files(gen, folder) {
                    Some(list) => {
                        Event::Scan(ScanEvent::FilesReady { gen, folder, list: Arc::new(list) })
                    }
                    None => Event::Miss(gen, folder),
                };
                post(&inbox, &weak, e);
            }
        });
    }
    state.borrow_mut().disk.shared = Rc::downgrade(state);
    on!(ui, state, on_disk_ready, |w, st| {
        ready(&w, &mut st);
    });
    on!(ui, state, on_disk_scan_drive, |w, st| {
        mounts(&w, &mut st);
    });
    ui.set_disk_can_open_folder(state.borrow().backend.launcher.is_some());
    let (weak, shared) = (ui.as_weak(), Rc::downgrade(state));
    ui.on_disk_open_folder(move || {
        let (Some(w), Some(shared)) = (weak.upgrade(), shared.upgrade()) else { return };
        let st = shared.borrow();
        if let (Some(tree), Some(launcher)) = (&st.disk.tree, &st.backend.launcher) {
            let path = folder_path(&st.disk.root, tree, st.disk.focus);
            if let Err(e) = launcher.open_path(&path) {
                crate::app::show_modal(&w, "Open folder", &e.summary);
            }
        }
    });
    on!(ui, state, on_disk_mount_retry, |w, st| {
        mounts(&w, &mut st);
    });
    on!(ui, state, on_disk_mount_select, |w, st, i| {
        if i >= 0 && (i as usize) < st.disk.mounts.len() {
            st.disk.selected_mount = Some(i as usize);
            w.set_disk_mount_selected(i);
        }
    });
    on!(ui, state, on_disk_mount_dismiss, |w, st| {
        st.disk.mount_gen += 1;
        w.set_disk_mount_open(false);
        w.invoke_refocus();
    });
    on!(ui, state, on_disk_mount_confirm, |w, st| {
        if let Some(m) = st.disk.selected_mount.and_then(|i| st.disk.mounts.get(i)) {
            let path = m.root.clone();
            st.disk.mount_gen += 1;
            w.set_disk_mount_open(false);
            start(&w, &mut st, path);
            w.invoke_refocus();
        }
    });
    on!(ui, state, on_disk_scan_folder, |w, st| {
        if !st.disk.picking {
            if let Some(picker) = st.backend.picker.clone() {
                st.disk.picking = true;
                w.set_disk_picking(true);
                st.disk.picker_gen += 1;
                let id = st.disk.picker_gen;
                let (inbox, weak) = (st.disk.inbox.clone(), w.as_weak());
                let result =
                    std::thread::Builder::new().name("btm-folder-picker".into()).spawn(move || {
                        post(
                            &inbox,
                            &weak,
                            Event::Picked(id, picker.pick_folder(None).map_err(|e| e.to_string())),
                        )
                    });
                if let Err(e) = result {
                    st.disk.picking = false;
                    w.set_disk_picking(false);
                    w.set_disk_path_error(format!("Could not open picker: {e}").into());
                    w.set_disk_path_open(true);
                }
            } else {
                w.set_disk_path_error("".into());
                w.set_disk_path_open(true);
            }
        }
    });
    on!(ui, state, on_disk_path_dismiss, |w, st| {
        st.disk.picker_gen += 1;
        w.set_disk_path_checking(false);
        w.set_disk_path_open(false);
        w.invoke_refocus();
    });
    on!(ui, state, on_disk_path_confirm, |w, st| {
        if w.get_disk_path_checking() {
            return;
        }
        let path = PathBuf::from(w.get_disk_path_text().as_str());
        if !path.is_absolute() {
            w.set_disk_path_error("Enter an absolute folder path.".into());
            return;
        }
        st.disk.picker_gen += 1;
        let id = st.disk.picker_gen;
        w.set_disk_path_checking(true);
        let (inbox, weak) = (st.disk.inbox.clone(), w.as_weak());
        let result = std::thread::Builder::new().name("btm-folder-check".into()).spawn(move || {
            let result = match path.symlink_metadata() {
                Ok(m) if m.is_dir() => Ok(path),
                Ok(_) => Err("Select a directory, not a file or symlink.".into()),
                Err(e) => Err(format!("Could not open folder: {e}")),
            };
            post(&inbox, &weak, Event::PathChecked(id, result));
        });
        if let Err(e) = result {
            w.set_disk_path_checking(false);
            w.set_disk_path_error(format!("Could not check folder: {e}").into());
        }
    });
    let (weak, s) = (ui.as_weak(), Rc::downgrade(state));
    ui.on_disk_cancel(move || {
        if let (Some(w), Some(s)) = (weak.upgrade(), s.upgrade()) {
            s.borrow().disk.cancel.store(true, Ordering::Relaxed);
            w.set_disk_status("Stopping scan…".into());
        }
    });
    on!(ui, state, on_disk_left, |w, st| {
        st.disk.clear_hover(&w);
    });
    on!(ui, state, on_disk_moved, |w, st, x, y| {
        let d = &mut st.disk;
        if !d.scanning && d.animation.is_none() {
            let hit = d.hit.hit(x, y, &Params::new(d.side));
            let idx = if let Hit::Slice(i) = hit { Some(i) } else { None };
            if idx != d.hover {
                if let Some(i) = idx {
                    d.clear.stop();
                    d.hover = idx;
                    if let Some(t) = &d.tree {
                        let lit = hover_chain(d.slices[i].key, &t.parent, d.focus)
                            .filter_map(|key| {
                                let index = d.slices.iter().position(|slice| slice.key == key)?;
                                let mut row = d.rows.row_data(index)?;
                                row.alpha = 1.0;
                                Some(row)
                            })
                            .collect();
                        w.set_disk_lit(vec_model(lit));
                    }
                    w.set_disk_dim(0.68);
                    d.center(&w, idx);
                } else {
                    d.clear_hover(&w);
                }
            }
            w.set_disk_over_folder(
                matches!(hit, Hit::Center) && d.focus != 0
                    || idx.is_some_and(|i| matches!(d.slices[i].key, SliceKey::Folder(_))),
            );
        }
    });
    on!(ui, state, on_disk_pressed, |w, st, x, y| {
        let d = &mut st.disk;
        if !d.scanning && d.animation.is_none() {
            if let Some(t) = &d.tree {
                let target = match d.hit.hit(x, y, &Params::new(d.side)) {
                    Hit::Center if d.focus != 0 => Some(t.parent[d.focus as usize]),
                    Hit::Slice(i) => match d.slices[i].key {
                        SliceKey::Folder(id) => Some(id),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(id) = target {
                    let to = View::of(t, id);
                    d.animate(&w, to, 0.38);
                    start_timer(&w, &mut st);
                }
            }
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_path_uses_zoom_root_and_preserves_folder_bytes() {
        let tree = DiskTree::from_raw(RawTree {
            parent: vec![NONE, 0, 1],
            size: vec![1; 3],
            own: vec![0, 0, 1],
            name_start: vec![0, 0, 3, 4],
            names: b"a b\xff".to_vec(),
            ..Default::default()
        });
        let root = Path::new(OsStr::from_bytes(b"/disk\xfe"));
        assert_eq!(folder_path(root, &tree, 0), root);
        assert_eq!(folder_path(root, &tree, 2).as_os_str().as_bytes(), b"/disk\xfe/a b/\xff");
    }
    #[test]
    fn mount_picker_excludes_system_mounts_but_keeps_data_filesystems() {
        for fs in ["proc", "sysfs", "cgroup2", "devpts"] {
            assert!(!show_mount(fs));
        }
        for fs in ["ext4", "btrfs", "tmpfs", "nfs", "overlay", "fuse.sshfs"] {
            assert!(show_mount(fs));
        }
    }

    #[test]
    fn center_elision_keeps_both_ends_and_handles_unicode() {
        assert_eq!(middle_elide("/home", 0), "");
        assert_eq!(middle_elide("/home", 1), "…");
        assert_eq!(middle_elide("/home", 14), "/home");
        assert_eq!(middle_elide("/home/長い名前/master/examples", 14), "/hom…/examples");
    }

    #[test]
    fn hover_highlights_only_the_slice_and_its_visible_folders() {
        let parents = [0, 0, 1, 2, 2];
        let leaf = SliceKey::File { folder: 3, idx: 0 };
        assert_eq!(
            hover_chain(leaf, &parents, 1).collect::<Vec<_>>(),
            [leaf, SliceKey::Folder(3), SliceKey::Folder(2)],
        );
        assert_eq!(
            hover_chain(SliceKey::Folder(3), &parents, 0).collect::<Vec<_>>(),
            [SliceKey::Folder(3), SliceKey::Folder(2), SliceKey::Folder(1)],
        );
    }

    #[test]
    fn percentages_use_current_root() {
        assert_eq!(percent(50, 100), "50.0%");
        assert_eq!(percent(50, 50), "100%");
        assert_eq!(percent(0, 0), "0%");
    }
}
