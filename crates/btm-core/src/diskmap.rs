//! Disk usage partitions, bounded radial layout and zoom math.
use std::collections::{HashMap, VecDeque};
use std::f32::consts::TAU;
use std::sync::Arc;

pub const NONE: u32 = u32::MAX;
pub const MAX_SLICES: usize = 600;

#[derive(Clone, Debug, Default)]
pub struct ScanMeta {
    pub root: String,
    pub unreadable: usize,
    pub skipped_mounts: Vec<String>,
    pub stopped: bool,
    pub partial: bool,
}

#[derive(Default)]
pub struct RawTree {
    pub parent: Vec<u32>,
    pub size: Vec<u64>,
    pub own: Vec<u64>,
    pub name_start: Vec<u32>,
    pub names: Vec<u8>,
    pub meta: ScanMeta,
}

pub struct DiskTree {
    pub size: Vec<u64>,
    pub own: Vec<u64>,
    pub off: Vec<u64>,
    pub parent: Vec<u32>,
    pub depth: Vec<u16>,
    child_start: Vec<usize>,
    child: Vec<u32>,
    name_start: Vec<u32>,
    names: Vec<u8>,
    pub meta: ScanMeta,
}

impl DiskTree {
    pub fn from_raw(raw: RawTree) -> Self {
        let n = raw.size.len();
        assert!(n > 0 && n < NONE as usize);
        assert_eq!(raw.parent.len(), n);
        assert_eq!(raw.own.len(), n);
        assert_eq!(raw.name_start.len(), n + 1);
        assert_eq!(raw.parent[0], NONE);
        let mut t = Self {
            size: raw.size,
            own: raw.own,
            parent: raw.parent,
            name_start: raw.name_start,
            names: raw.names,
            meta: raw.meta,
            off: vec![0; n],
            depth: vec![0; n],
            child_start: vec![0; n + 1],
            child: vec![0; n - 1],
        };
        for i in 1..n {
            let p = t.parent[i] as usize;
            assert!(p < i);
            t.depth[i] = t.depth[p].saturating_add(1);
            t.child_start[p + 1] += 1;
        }
        for i in 1..=n {
            t.child_start[i] += t.child_start[i - 1];
        }
        let mut next = t.child_start.clone();
        for i in 1..n {
            let p = t.parent[i] as usize;
            t.child[next[p]] = i as u32;
            next[p] += 1;
        }
        for p in 0..n {
            let range = t.child_start[p]..t.child_start[p + 1];
            let (size, starts, names) = (&t.size, &t.name_start, &t.names);
            t.child[range.clone()].sort_unstable_by(|&a, &b| {
                let (a, b) = (a as usize, b as usize);
                size[b].cmp(&size[a]).then_with(|| {
                    names[starts[a] as usize..starts[a + 1] as usize]
                        .cmp(&names[starts[b] as usize..starts[b + 1] as usize])
                })
            });
            let mut remaining = t.size[p];
            let mut cursor = t.off[p];
            for k in range {
                let c = t.child[k] as usize;
                t.size[c] = t.size[c].min(remaining);
                t.off[c] = cursor;
                cursor += t.size[c];
                remaining -= t.size[c];
            }
            t.own[p] = remaining;
        }
        t
    }
    pub fn len(&self) -> usize {
        self.size.len()
    }
    pub fn is_empty(&self) -> bool {
        self.size.is_empty()
    }
    pub fn children(&self, id: u32) -> &[u32] {
        &self.child[self.child_start[id as usize]..self.child_start[id as usize + 1]]
    }
    pub fn name_bytes(&self, id: u32) -> &[u8] {
        let i = id as usize;
        &self.names[self.name_start[i] as usize..self.name_start[i + 1] as usize]
    }
    pub fn name(&self, id: u32) -> &str {
        std::str::from_utf8(self.name_bytes(id)).unwrap_or("�")
    }
    pub fn path(&self, mut id: u32) -> String {
        let mut parts = Vec::new();
        while id != 0 {
            parts.push(String::from_utf8_lossy(self.name_bytes(id)));
            id = self.parent[id as usize];
        }
        let mut path = self.meta.root.trim_end_matches('/').to_string();
        for part in parts.into_iter().rev() {
            path.push('/');
            path.push_str(&part);
        }
        if path.is_empty() {
            path.push('/');
        }
        path
    }
    pub fn files_off(&self, id: u32) -> u64 {
        self.off[id as usize] + self.size[id as usize] - self.own[id as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SliceKey {
    Folder(u32),
    FilesBlock(u32),
    File { folder: u32, idx: u32 },
    SmallFolders { parent: u32, first: u32 },
    SmallFiles { folder: u32, first: u32 },
}

#[derive(Debug)]
pub struct FileList {
    names: Vec<String>,
    pub bytes: Vec<u64>,
    pub prefix: Vec<u64>,
    pub total: u64,
    pub count: usize,
}
impl FileList {
    pub fn new(mut files: Vec<(String, u64)>) -> Self {
        let count = files.len();
        let total = files.iter().fold(0u64, |sum, (_, n)| sum.saturating_add(*n));
        let order =
            |a: &(String, u64), b: &(String, u64)| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0));
        if files.len() > 256 {
            files.select_nth_unstable_by(256, order);
            files.truncate(256);
        }
        files.sort_unstable_by(order);
        let (names, bytes): (Vec<_>, Vec<_>) = files.into_iter().unzip();
        let mut prefix = vec![0u64];
        for n in &bytes {
            prefix.push(prefix.last().unwrap().saturating_add(*n));
        }
        Self { names, bytes, prefix, total, count }
    }
    pub fn name(&self, idx: u32) -> &str {
        self.names.get(idx as usize).map_or("File", String::as_str)
    }
}

#[derive(Default)]
pub struct FileCache {
    map: HashMap<u32, Arc<FileList>>,
    lru: VecDeque<u32>,
}
impl FileCache {
    pub fn get(&self, id: u32) -> Option<&FileList> {
        self.map.get(&id).map(AsRef::as_ref)
    }
    pub fn touch(&mut self, id: u32) {
        if self.map.contains_key(&id) {
            self.lru.retain(|&k| k != id);
            self.lru.push_back(id);
        }
    }
    pub fn insert(&mut self, id: u32, list: Arc<FileList>) {
        self.map.insert(id, list);
        self.touch(id);
        while self.map.len() > 512 {
            if let Some(old) = self.lru.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct View {
    pub focus: u32,
    pub lo: f64,
    pub width: f64,
    pub depth: f32,
}
impl View {
    pub fn of(t: &DiskTree, focus: u32) -> Self {
        let i = focus as usize;
        Self {
            focus,
            lo: t.off[i] as f64,
            width: t.size[i].max(1) as f64,
            depth: t.depth[i] as f32,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Params {
    pub side: f32,
    pub hole: f32,
    pub ring_w: f32,
    pub rings: usize,
    pub min_arc: f32,
}
impl Params {
    pub fn new(side: f32) -> Self {
        let radius = (side / 2.0 - 6.0).max(0.0);
        let hole = (radius * 0.38).clamp(64.0, 120.0).min(radius);
        let rings = if radius < 90.0 { 0 } else { (((radius - hole) / 36.0) as usize).clamp(3, 7) };
        Self {
            side,
            hole,
            ring_w: if rings == 0 {
                0.0
            } else {
                ((radius - hole) / rings as f32).clamp(1.0, 70.0)
            },
            rings,
            min_arc: 2.5,
        }
    }
    fn min_bytes(&self, v: &View, ring: usize, px: f32) -> f64 {
        v.width * (px / (TAU * (self.hole + (ring as f32 - 0.5) * self.ring_w))) as f64
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Slice {
    pub key: SliceKey,
    pub off: u64,
    pub len: u64,
    pub depth: u16,
}

pub fn collect(
    t: &DiskTree,
    files: &FileCache,
    v: &View,
    p: &Params,
    out: &mut Vec<Slice>,
    want: &mut Vec<u32>,
) {
    let mut threshold = p.min_arc;
    loop {
        out.clear();
        want.clear();
        if p.rings == 0 {
            return;
        }
        let mut stack = vec![v.focus];
        while let Some(n) = stack.pop() {
            let depth = t.depth[n as usize].saturating_add(1);
            let ring = (depth as f32 - v.depth) as usize;
            if ring > p.rings {
                continue;
            }
            let min = p.min_bytes(v, ring, threshold);
            let kids = t.children(n);
            let k = kids.partition_point(|&id| t.size[id as usize] as f64 >= min);
            for &id in &kids[..k] {
                out.push(Slice {
                    key: SliceKey::Folder(id),
                    off: t.off[id as usize],
                    len: t.size[id as usize],
                    depth,
                });
                stack.push(id);
            }
            let end = t.files_off(n);
            if let Some(&id) = kids.get(k) {
                let off = t.off[id as usize];
                if end.saturating_sub(off) as f64 >= min {
                    out.push(Slice {
                        key: SliceKey::SmallFolders { parent: n, first: k as u32 },
                        off,
                        len: end - off,
                        depth,
                    });
                }
            }
            let own = t.own[n as usize];
            if own as f64 >= min {
                if let Some(list) = files.get(n) {
                    let mut cursor = 0u64;
                    let k = list.bytes.partition_point(|&bytes| bytes as f64 >= min);
                    for (i, &size) in list.bytes[..k].iter().enumerate() {
                        let len = size.min(own - cursor);
                        if len > 0 {
                            out.push(Slice {
                                key: SliceKey::File { folder: n, idx: i as u32 },
                                off: end + cursor,
                                len,
                                depth,
                            });
                        }
                        cursor += len;
                    }
                    if own - cursor > 0 {
                        out.push(Slice {
                            key: SliceKey::SmallFiles { folder: n, first: k as u32 },
                            off: end + cursor,
                            len: own - cursor,
                            depth,
                        });
                    }
                } else {
                    out.push(Slice { key: SliceKey::FilesBlock(n), off: end, len: own, depth });
                    if own as f64 >= p.min_bytes(v, ring, 8.0) {
                        want.push(n);
                    }
                }
            }
            if out.len() > MAX_SLICES {
                break;
            }
        }
        if out.len() <= MAX_SLICES {
            break;
        }
        threshold *= 1.1;
    }
    out.sort_unstable_by_key(|s| (s.depth, s.off));
}

#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub a0: f32,
    pub a1: f32,
    pub r_in: f32,
    pub r_out: f32,
    pub alpha: f32,
}
pub fn place(s: &Slice, v: &View, p: &Params) -> Option<Placed> {
    let mut a0 = ((s.off as f64 - v.lo) / v.width).clamp(0.0, 1.0) as f32;
    let mut a1 = (((s.off + s.len) as f64 - v.lo) / v.width).clamp(0.0, 1.0) as f32;
    let u = s.depth as f32 - v.depth;
    let r_in = p.hole + (u - 1.0) * p.ring_w;
    let r_out = p.hole + u * p.ring_w;
    if r_out <= p.hole || a1 <= a0 {
        return None;
    }
    let radius = (r_in.max(0.0) + r_out) * 0.5;
    let arc = (a1 - a0) * TAU * radius;
    let a = ((arc - 0.5) / (p.min_arc - 0.5)).clamp(0.0, 1.0);
    let alpha = a * a * (3.0 - 2.0 * a) * (1.0 - (u - p.rings as f32).clamp(0.0, 1.0));
    if a1 - a0 < 1.0 - 1e-6 {
        let pad = 0.5 / (TAU * radius.max(1.0));
        a0 += pad;
        a1 -= pad;
    }
    (alpha > 0.0 && a1 > a0).then_some(Placed { a0, a1, r_in: r_in.max(p.hole), r_out, alpha })
}

pub fn ease(t: f32) -> f32 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}
pub fn zoom(a: &View, b: &View, s: f32) -> View {
    if s <= 0.0 {
        return View { focus: b.focus, ..*a };
    }
    if s >= 1.0 {
        return *b;
    }
    let s64 = s as f64;
    let width = a.width * (b.width / a.width).powf(s64);
    let lo = if (b.width - a.width).abs() < 1e-9 * a.width {
        a.lo + (b.lo - a.lo) * s64
    } else {
        let c = (b.lo * a.width - a.lo * b.width) / (a.width - b.width);
        c + (a.lo - c) * (width / a.width)
    };
    View { focus: b.focus, lo, width, depth: a.depth + (b.depth - a.depth) * s }
}

#[derive(Default)]
pub struct HitTable {
    rings: Vec<Vec<(Placed, usize)>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Center,
    Slice(usize),
    None,
}
impl HitTable {
    pub fn new(placed: &[Option<Placed>], p: &Params) -> Self {
        let mut rings = vec![vec![]; p.rings];
        for (i, s) in placed.iter().enumerate() {
            if let Some(s) = s {
                let ring = ((s.r_in - p.hole) / p.ring_w).round() as usize;
                if let Some(row) = rings.get_mut(ring) {
                    row.push((*s, i));
                }
            }
        }
        for row in &mut rings {
            row.sort_by(|a, b| a.0.a0.total_cmp(&b.0.a0));
        }
        Self { rings }
    }
    pub fn hit(&self, x: f32, y: f32, p: &Params) -> Hit {
        let (dx, dy) = (x - p.side / 2.0, y - p.side / 2.0);
        let r = dx.hypot(dy);
        if r < p.hole {
            return Hit::Center;
        }
        if p.ring_w <= 0.0 {
            return Hit::None;
        }
        let ring = ((r - p.hole) / p.ring_w) as usize;
        let Some(row) = self.rings.get(ring) else {
            return Hit::None;
        };
        let a = (dx.atan2(-dy) / TAU).rem_euclid(1.0);
        let i = row.partition_point(|(s, _)| s.a1 <= a);
        row.get(i)
            .filter(|(s, _)| s.a0 <= a && r <= s.r_out)
            .map_or(Hit::None, |(_, i)| Hit::Slice(*i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    pub fn tree() -> DiskTree {
        DiskTree::from_raw(RawTree {
            parent: vec![NONE, 0, 0, 1],
            size: vec![1000, 400, 300, 100],
            own: vec![300, 300, 300, 100],
            name_start: vec![0, 1, 2, 3, 4],
            names: b"/abc".to_vec(),
            meta: ScanMeta { root: "/".into(), ..Default::default() },
        })
    }
    #[test]
    fn intervals_and_partial_clamping() {
        let t = tree();
        for p in 0..t.len() {
            let mut off = t.off[p];
            let mut sum = t.own[p];
            for &c in t.children(p as u32) {
                assert_eq!(t.off[c as usize], off);
                off += t.size[c as usize];
                sum += t.size[c as usize];
            }
            assert_eq!(sum, t.size[p]);
        }
        assert_eq!(t.path(3), "/a/c");
        let mut raw = RawTree {
            parent: vec![NONE, 0, 0],
            size: vec![5, 9, 4],
            own: vec![0; 3],
            name_start: vec![0, 1, 2, 3],
            names: b"/ab".to_vec(),
            ..Default::default()
        };
        raw.meta.root = "/".into();
        let t = DiskTree::from_raw(raw);
        assert_eq!(t.size, vec![5, 5, 0]);
    }
    #[test]
    fn collect_files_and_hit_roundtrip() {
        let t = tree();
        let p = Params::new(600.0);
        let v = View::of(&t, 0);
        let mut cache = FileCache::default();
        let (mut s, mut want) = (vec![], vec![]);
        collect(&t, &cache, &v, &p, &mut s, &mut want);
        assert!(want.contains(&0));
        cache.insert(0, Arc::new(FileList::new(vec![("file.txt".into(), 200)])));
        collect(&t, &cache, &v, &p, &mut s, &mut want);
        assert!(s.iter().any(|s| matches!(s.key, SliceKey::File { folder: 0, .. })));
        let placed: Vec<_> = s.iter().map(|s| place(s, &v, &p)).collect();
        let hit = HitTable::new(&placed, &p);
        for (i, s) in placed.iter().enumerate() {
            let s = s.unwrap();
            let a = (s.a0 + s.a1) * 0.5 * TAU;
            let r = (s.r_in + s.r_out) * 0.5;
            assert_eq!(
                hit.hit(p.side / 2.0 + a.sin() * r, p.side / 2.0 - a.cos() * r, &p),
                Hit::Slice(i)
            );
        }
        assert_eq!(hit.hit(300.0, 300.0, &p), Hit::Center);
        assert_eq!(hit.hit(-100.0, -100.0, &p), Hit::None);
    }
    #[test]
    fn zoom_endpoints_reverse_and_equal_width() {
        let t = tree();
        let a = View::of(&t, 0);
        let b = View::of(&t, 3);
        assert_eq!(zoom(&a, &b, 0.0).lo, a.lo);
        assert_eq!(zoom(&a, &b, 1.0).width, b.width);
        for i in 0..=10 {
            let s = i as f32 / 10.0;
            let x = zoom(&a, &b, s);
            let y = zoom(&b, &a, 1.0 - s);
            assert!((x.lo - y.lo).abs() < 0.001);
            assert!((x.width - y.width).abs() < 0.001);
        }
        let b = View { lo: 100.0, ..a };
        assert_eq!(zoom(&a, &b, 0.5).lo, 50.0);
    }
    #[test]
    fn file_cap_and_cache_bound() {
        let list = FileList::new((0..1000).map(|i| (i.to_string(), i)).collect());
        assert_eq!(list.count, 1000);
        assert_eq!(list.bytes.len(), 256);
        assert_eq!(list.bytes[0], 999);
        assert_eq!(list.total, 499500);
        let mut c = FileCache::default();
        let list = Arc::new(list);
        for i in 0..512 {
            c.insert(i, list.clone());
        }
        c.touch(0);
        for i in 512..600 {
            c.insert(i, list.clone());
        }
        assert!(c.get(0).is_some());
        assert!(c.get(1).is_none());
        assert!(c.get(599).is_some());
    }
}
