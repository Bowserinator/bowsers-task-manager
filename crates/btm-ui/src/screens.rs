//! Best-effort monitor discovery. Slint exposes no monitor list without the winit accessor, so on X11
//! we read `xrandr --query`; on Wayland positions are unknowable, so the list is empty.
use btm_core::window::{parse_xrandr, MonitorInfo};
use std::process::Command;

pub fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

pub fn detect_monitors(wayland: bool) -> Vec<MonitorInfo> {
    if wayland || std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        return vec![];
    }
    match Command::new("xrandr").arg("--query").output() {
        Ok(out) if out.status.success() => parse_xrandr(&String::from_utf8_lossy(&out.stdout)),
        _ => vec![],
    }
}
