//! Window-manager features Slint does not expose directly. Behind the `winit-hooks` feature because the
//! accessor API tracks Slint's winit version.
use crate::MainWindow;
use slint::ComponentHandle;

#[cfg(feature = "winit-hooks")]
const WINDOW_ICON: &[u8] = include_bytes!("../assets/icons/bowsers_task_manager.png");

/// Sets the icon shown in the title bar and task switcher. Returns true when it was applied.
#[allow(unused_variables)]
pub fn set_window_icon(ui: &MainWindow) -> bool {
    #[cfg(feature = "winit-hooks")]
    {
        use slint::winit_030::{winit, WinitWindowAccessor};
        let Some((rgba, width, height)) = decode_window_icon() else {
            return false;
        };
        let Ok(icon) = winit::window::Icon::from_rgba(rgba, width, height) else {
            return false;
        };
        ui.window().with_winit_window(|w| w.set_window_icon(Some(icon))).is_some()
    }
    #[cfg(not(feature = "winit-hooks"))]
    {
        false
    }
}

/// RGBA pixels and size of the window icon.
#[cfg(feature = "winit-hooks")]
fn decode_window_icon() -> Option<(Vec<u8>, u32, u32)> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(WINDOW_ICON)).read_info().ok()?;
    let (width, height) = (reader.info().width, reader.info().height);
    let mut pixels = vec![0; width as usize * height as usize * 4];
    let frame = reader.next_frame(&mut pixels).ok()?;
    let rgba8 = frame.color_type == png::ColorType::Rgba && frame.bit_depth == png::BitDepth::Eight;
    rgba8.then_some((pixels, width, height))
}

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
