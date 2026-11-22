//! Window-manager features Slint does not expose directly. Behind the `winit-hooks` feature because the
//! accessor API tracks Slint's winit version.
use crate::MainWindow;
use slint::ComponentHandle;

/// Returns true when the request was applied.
#[allow(unused_variables)]
pub fn set_always_on_top(ui: &MainWindow, on: bool) -> bool {
    #[cfg(feature = "winit-hooks")]
    {
        use slint::winit_030::{winit, WinitWindowAccessor};
        let level = if on { winit::window::WindowLevel::AlwaysOnTop } else { winit::window::WindowLevel::Normal };
        ui.window().with_winit_window(|w| w.set_window_level(level)).is_some()
    }
    #[cfg(not(feature = "winit-hooks"))]
    {
        eprintln!("btm: Always on top needs the `winit-hooks` feature (setting saved, not applied)");
        false
    }
}
