//! SQLite-backed store (`$XDG_CONFIG_HOME/btm/store.sqlite3`): settings, column/sort/expanded state,
//! window state per mode. WAL, `user_version` migrations, corruption recovery.
use btm_core::settings::Settings;
use btm_core::window::{MonitorInfo, WindowMode, WindowState};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: i32 = 1;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StoreError(pub String);

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError(e.to_string())
    }
}

type Res<T> = Result<T, StoreError>;

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnPref {
    pub col: String,
    pub pos: i64,
    pub width: f64,
    pub visible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreHealth {
    Ok,
    /// A damaged file was moved aside to this backup and a fresh store created.
    Recovered,
    /// The file could not be used at all; settings live in memory only.
    InMemoryFallback,
}

pub struct Store {
    conn: Connection,
    path: Option<PathBuf>,
    health: StoreHealth,
    backup: Option<PathBuf>,
}

/// `$XDG_CONFIG_HOME/btm/store.sqlite3`, falling back to `~/.config/btm/store.sqlite3`.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("btm").join("store.sqlite3"))
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

impl Store {
    pub fn open_in_memory() -> Res<Store> {
        let conn = Connection::open_in_memory()?;
        let s = Store { conn, path: None, health: StoreHealth::Ok, backup: None };
        s.migrate()?;
        Ok(s)
    }

    /// Open (creating directories), repairing by moving a bad file to `<name>.bak`.
    pub fn open(path: &Path) -> Store {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match Self::try_open(path) {
            Ok(s) => s,
            Err(_) => {
                let bak = sidecar(path, ".bak");
                let moved = std::fs::rename(path, &bak).is_ok();
                for suffix in ["-wal", "-shm"] {
                    let side = sidecar(path, suffix);
                    if side.exists() {
                        let _ = std::fs::remove_file(side);
                    }
                }
                if moved {
                    if let Ok(mut s) = Self::try_open(path) {
                        s.health = StoreHealth::Recovered;
                        s.backup = Some(bak);
                        return s;
                    }
                }
                let mut s = Self::open_in_memory().expect("in-memory sqlite must open");
                s.health = StoreHealth::InMemoryFallback;
                s
            }
        }
    }

    fn try_open(path: &Path) -> Res<Store> {
        let conn = Connection::open(path)?;
        // A damaged file can still open; check before use.
        let check: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if check != "ok" {
            return Err(StoreError(format!("integrity check failed: {check}")));
        }
        let _: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous=NORMAL;")?;
        let s = Store { conn, path: Some(path.to_path_buf()), health: StoreHealth::Ok, backup: None };
        s.migrate()?;
        Ok(s)
    }

    pub fn health(&self) -> StoreHealth {
        self.health
    }
    pub fn backup_path(&self) -> Option<&Path> {
        self.backup.as_deref()
    }
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn migrate(&self) -> Res<()> {
        let v: i32 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if v > SCHEMA_VERSION {
            return Err(StoreError(format!("store schema {v} is newer than this build ({SCHEMA_VERSION})")));
        }
        if v < 1 {
            self.conn.execute_batch(
                "BEGIN;
                 CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS columns(view TEXT NOT NULL, col TEXT NOT NULL, pos INTEGER NOT NULL,
                     width REAL NOT NULL, visible INTEGER NOT NULL, PRIMARY KEY(view, col));
                 CREATE TABLE IF NOT EXISTS sort(view TEXT PRIMARY KEY, col TEXT NOT NULL, dir TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS expanded(view TEXT NOT NULL, key TEXT NOT NULL, PRIMARY KEY(view, key));
                 CREATE TABLE IF NOT EXISTS window_state(mode TEXT PRIMARY KEY, x INTEGER, y INTEGER, w INTEGER NOT NULL,
                     h INTEGER NOT NULL, maximized INTEGER NOT NULL, monitor_name TEXT, monitor_x INTEGER, monitor_y INTEGER,
                     monitor_w INTEGER, monitor_h INTEGER, scale REAL, saved_at INTEGER NOT NULL);
                 PRAGMA user_version = 1;
                 COMMIT;",
            )?;
        }
        Ok(())
    }

    // ---- settings -------------------------------------------------------------------------

    pub fn load_settings(&self) -> Settings {
        let mut s = Settings::default();
        let Ok(mut stmt) = self.conn.prepare("SELECT key, value FROM settings") else { return s };
        let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) else { return s };
        for (k, v) in rows.flatten() {
            s.apply(&k, &v);
        }
        s
    }

    pub fn save_settings(&self, s: &Settings) -> Res<()> {
        let tx = self.conn.unchecked_transaction()?;
        for (k, v) in s.to_pairs() {
            match v {
                Some(v) => {
                    tx.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![k, v])?;
                }
                None => {
                    tx.execute("DELETE FROM settings WHERE key=?1", params![k])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_raw(&self, key: &str) -> Option<String> {
        self.conn.query_row("SELECT value FROM settings WHERE key=?1", params![key], |r| r.get(0)).optional().ok().flatten()
    }
    pub fn set_raw(&self, key: &str, value: &str) -> Res<()> {
        self.conn.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value])?;
        Ok(())
    }

    // ---- columns / sort / expanded --------------------------------------------------------

    pub fn save_columns(&self, view: &str, cols: &[ColumnPref]) -> Res<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM columns WHERE view=?1", params![view])?;
        for c in cols {
            tx.execute(
                "INSERT INTO columns(view,col,pos,width,visible) VALUES(?1,?2,?3,?4,?5)",
                params![view, c.col, c.pos, c.width, c.visible as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_columns(&self, view: &str) -> Vec<ColumnPref> {
        let Ok(mut stmt) = self.conn.prepare("SELECT col,pos,width,visible FROM columns WHERE view=?1 ORDER BY pos") else { return vec![] };
        let Ok(rows) = stmt.query_map(params![view], |r| {
            Ok(ColumnPref { col: r.get(0)?, pos: r.get(1)?, width: r.get(2)?, visible: r.get::<_, i64>(3)? != 0 })
        }) else {
            return vec![];
        };
        rows.flatten().collect()
    }

    pub fn save_sort(&self, view: &str, col: &str, dir: &str) -> Res<()> {
        self.conn.execute(
            "INSERT INTO sort(view,col,dir) VALUES(?1,?2,?3) ON CONFLICT(view) DO UPDATE SET col=excluded.col, dir=excluded.dir",
            params![view, col, dir],
        )?;
        Ok(())
    }

    pub fn load_sort(&self, view: &str) -> Option<(String, String)> {
        self.conn
            .query_row("SELECT col,dir FROM sort WHERE view=?1", params![view], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten()
    }

    pub fn save_expanded(&self, view: &str, keys: &[String]) -> Res<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM expanded WHERE view=?1", params![view])?;
        for k in keys {
            tx.execute("INSERT OR IGNORE INTO expanded(view,key) VALUES(?1,?2)", params![view, k])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_expanded(&self, view: &str) -> Vec<String> {
        let Ok(mut stmt) = self.conn.prepare("SELECT key FROM expanded WHERE view=?1 ORDER BY key") else { return vec![] };
        let Ok(rows) = stmt.query_map(params![view], |r| r.get::<_, String>(0)) else { return vec![] };
        rows.flatten().collect()
    }

    // ---- window state ---------------------------------------------------------------------

    pub fn save_window_state(&self, st: &WindowState) -> Res<()> {
        let m = st.monitor.as_ref();
        self.conn.execute(
            "INSERT INTO window_state(mode,x,y,w,h,maximized,monitor_name,monitor_x,monitor_y,monitor_w,monitor_h,scale,saved_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
             ON CONFLICT(mode) DO UPDATE SET x=excluded.x,y=excluded.y,w=excluded.w,h=excluded.h,maximized=excluded.maximized,
               monitor_name=excluded.monitor_name,monitor_x=excluded.monitor_x,monitor_y=excluded.monitor_y,
               monitor_w=excluded.monitor_w,monitor_h=excluded.monitor_h,scale=excluded.scale,saved_at=excluded.saved_at",
            params![
                st.mode.as_str(), st.x, st.y, st.w, st.h, st.maximized as i64,
                m.map(|m| m.name.clone()), m.map(|m| m.x), m.map(|m| m.y), m.map(|m| m.w), m.map(|m| m.h),
                m.map(|m| m.scale as f64), st.saved_at
            ],
        )?;
        Ok(())
    }

    pub fn load_window_state(&self, mode: WindowMode) -> Option<WindowState> {
        self.conn
            .query_row(
                "SELECT x,y,w,h,maximized,monitor_name,monitor_x,monitor_y,monitor_w,monitor_h,scale,saved_at FROM window_state WHERE mode=?1",
                params![mode.as_str()],
                |r| {
                    let name: Option<String> = r.get(5)?;
                    let monitor = match (name, r.get::<_, Option<i32>>(6)?, r.get::<_, Option<i32>>(7)?, r.get::<_, Option<i32>>(8)?, r.get::<_, Option<i32>>(9)?) {
                        (Some(name), Some(x), Some(y), Some(w), Some(h)) => Some(MonitorInfo {
                            name,
                            x,
                            y,
                            w,
                            h,
                            scale: r.get::<_, Option<f64>>(10)?.unwrap_or(1.0) as f32,
                        }),
                        _ => None,
                    };
                    Ok(WindowState {
                        mode,
                        x: r.get(0)?,
                        y: r.get(1)?,
                        w: r.get(2)?,
                        h: r.get(3)?,
                        maximized: r.get::<_, i64>(4)? != 0,
                        monitor,
                        saved_at: r.get(11)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::demand::Tab;
    use btm_core::logaxis::TimeScale;
    use btm_core::settings::{ThemeMode, UpdateSpeed};

    #[test]
    fn settings_round_trip_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/dir/store.sqlite3");
        let mut s = Settings::default();
        s.theme = ThemeMode::Dark;
        s.update_speed = UpdateSpeed::High;
        s.time_scale = TimeScale::Strong;
        s.default_tab = Tab::Services;
        s.last_tab = Some(Tab::Performance);
        s.compact_mode = true;
        s.confirm_destructive = false;
        s.prioritize_icon_theme_dirs = true;
        {
            let st = Store::open(&path);
            assert_eq!(st.health(), StoreHealth::Ok);
            assert!(!st.load_settings().prioritize_icon_theme_dirs);
            st.save_settings(&s).unwrap();
        }
        let st = Store::open(&path);
        assert_eq!(st.load_settings(), s);
        // clearing an optional removes the key
        s.last_tab = None;
        st.save_settings(&s).unwrap();
        assert_eq!(st.load_settings().last_tab, None);
    }

    #[test]
    fn defaults_when_empty() {
        let st = Store::open_in_memory().unwrap();
        assert_eq!(st.load_settings(), Settings::default());
    }

    #[test]
    fn columns_sort_expanded() {
        let st = Store::open_in_memory().unwrap();
        let cols = vec![
            ColumnPref { col: "name".into(), pos: 0, width: 300.0, visible: true },
            ColumnPref { col: "cpu".into(), pos: 1, width: 80.0, visible: false },
        ];
        st.save_columns("processes", &cols).unwrap();
        assert_eq!(st.load_columns("processes"), cols);
        assert!(st.load_columns("services").is_empty());
        st.save_sort("processes", "cpu", "desc").unwrap();
        st.save_sort("processes", "memory", "asc").unwrap();
        assert_eq!(st.load_sort("processes"), Some(("memory".into(), "asc".into())));
        st.save_expanded("processes", &["a:1".into(), "b:2".into()]).unwrap();
        st.save_expanded("processes", &["b:2".into()]).unwrap();
        assert_eq!(st.load_expanded("processes"), vec!["b:2".to_string()]);
    }

    #[test]
    fn window_state_per_mode() {
        let st = Store::open_in_memory().unwrap();
        let normal = WindowState {
            mode: WindowMode::Normal,
            x: Some(10),
            y: None,
            w: 900,
            h: 640,
            maximized: true,
            monitor: Some(MonitorInfo { name: "DP-1".into(), x: 0, y: 0, w: 1920, h: 1080, scale: 1.25 }),
            saved_at: 42,
        };
        let compact = WindowState { mode: WindowMode::Compact, x: None, y: None, w: 400, h: 350, maximized: false, monitor: None, saved_at: 43 };
        st.save_window_state(&normal).unwrap();
        st.save_window_state(&compact).unwrap();
        assert_eq!(st.load_window_state(WindowMode::Normal), Some(normal.clone()));
        assert_eq!(st.load_window_state(WindowMode::Compact), Some(compact));
        let mut n2 = normal;
        n2.w = 1000;
        st.save_window_state(&n2).unwrap();
        assert_eq!(st.load_window_state(WindowMode::Normal).unwrap().w, 1000);
    }

    #[test]
    fn corrupt_file_is_moved_aside_and_defaults_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        std::fs::write(&path, b"this is definitely not an sqlite database, just garbage bytes ......").unwrap();
        let st = Store::open(&path);
        assert_eq!(st.health(), StoreHealth::Recovered);
        assert!(st.backup_path().unwrap().exists());
        assert_eq!(st.load_settings(), Settings::default());
        st.set_raw("theme", "dark").unwrap();
        assert_eq!(st.get_raw("theme").as_deref(), Some("dark"));
    }

    #[test]
    fn newer_schema_is_refused_not_clobbered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch("PRAGMA user_version = 99; CREATE TABLE t(x);").unwrap();
        }
        let st = Store::open(&path);
        // moved aside (backup) and started fresh rather than silently downgrading
        assert_eq!(st.health(), StoreHealth::Recovered);
    }

    #[test]
    fn unwritable_location_falls_back_to_memory() {
        let st = Store::open(Path::new("/proc/definitely/not/writable/store.sqlite3"));
        assert_eq!(st.health(), StoreHealth::InMemoryFallback);
        st.save_settings(&Settings::default()).unwrap();
    }
}
