//! Bowser's Task Manager: window chrome, tabs and dialogs.
slint::include_modules!();

mod app;
mod args;
mod backend;
mod dialogs;
mod dialogs_ui;
mod diskview;
mod containerview;
mod cronview;
mod ghost;
mod graph;
mod icons;
mod journal;
mod listviews;
mod menus;
mod pages;
mod perfview;
mod platform_window;
mod portsview;
mod procview;
mod screens;
mod selection;
mod sunburst;
mod sysview;
mod tabs;
mod usersview;
mod util;

use btm_core::settings::Settings;
use btm_platform::{detect, CollectorCore, CollectorHandle, PlatformChoice};
use btm_store::{default_path, Store, StoreHealth};
use clap::Parser;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;

fn main() {
    let args = args::Args::parse();
    let service_backend = btm_platform::service_backend(args.service_backend.as_deref()).unwrap_or_else(|e| {
        eprintln!("btm: {e}");
        std::process::exit(2);
    });
    if args.pick_folder {
        use std::{io::Write, os::unix::ffi::OsStrExt};
        let result = detect(&PlatformChoice::Auto)
            .ok()
            .and_then(|p| p.folder_picker())
            .map(|p| p.pick_folder(None));
        let code = match result {
            Some(Ok(Some(path))) => {
                if std::io::stdout().write_all(path.as_os_str().as_bytes()).is_ok() {
                    0
                } else {
                    2
                }
            }
            Some(Ok(None)) => 1,
            _ => 2,
        };
        std::process::exit(code);
    }
    // Matches the desktop entry name, which is how shells pick the launcher icon for the window.
    // The platform has to be selected before an app id can be set.
    let app_id = slint::BackendSelector::new().select().and_then(|()| slint::set_xdg_app_id("btm"));
    if let Err(e) = app_id {
        eprintln!("btm: could not set the window app id: {e}");
    }

    if std::env::var_os("SUDO_UID").is_some() {
        eprintln!("Launching the UI with sudo can disable GPU rendering. Run btm as your desktop user and use the administrator shield instead.");
    }

    if args.gallery {
        run_gallery(args.gallery_theme());
        return;
    }

    let store = if args.no_store {
        Store::open_in_memory().expect("in-memory store")
    } else {
        match args.store_path.clone().or_else(default_path) {
            Some(p) => Store::open(&p),
            None => Store::open_in_memory().expect("in-memory store"),
        }
    };
    match store.health() {
        StoreHealth::Ok => {}
        StoreHealth::Recovered => eprintln!(
            "btm: the settings store was damaged; moved to {:?} and reset",
            store.backup_path()
        ),
        StoreHealth::InMemoryFallback => {
            eprintln!("btm: settings store unavailable; settings will not be saved")
        }
    }
    let settings: Settings = store.load_settings();
    if let Some(mode) = &args.fake_fail {
        // Dev switch for exercising the error dialogs against the fake platform.
        std::env::set_var("BTM_FAKE_FAIL", mode);
    }

    // The real platform is the default; the fake machine is the fallback where it cannot start.
    let choice = args.choice();
    let platform = match btm_platform::detect_with_services(&choice, service_backend.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            if choice == PlatformChoice::Auto {
                eprintln!("btm: {e}; using the fake platform");
                detect(&PlatformChoice::Fake { seed: 1, cpus: args.cpus() }).expect("fake platform")
            } else {
                eprintln!("btm: {e}");
                std::process::exit(1);
            }
        }
    };
    let backend = backend::Backend::from_platform(&*platform);
    let core = CollectorCore::new(&*platform);
    let mut tabs =
        tabs::TabModel::new(core.has_services(), backend.journal.is_some(), backend.containers.is_some(), backend.cron.is_some(), settings.default_tab);
    tabs.apply_visibility(&settings.hidden_tabs);
    let privilege = backend.privilege.state();
    let handle = CollectorHandle::spawn(core, settings.update_speed);

    let ui = MainWindow::new().expect("create window");
    let state =
        Rc::new(RefCell::new(app::State::new(settings, store, tabs, handle, privilege, backend)));
    state.borrow_mut().debug = args.debug;
    let _timers = app::wire(&ui, &state);
    app::start_snapshot_bridge(&ui, &state.borrow().handle);

    let placement = app::initial_placement(&state.borrow());
    app::set_initial_size(&ui, &placement);
    app::apply_size(&ui, &placement);
    ui.show().expect("show window");
    platform_window::set_window_icon(&ui);
    app::apply_size(&ui, &placement);
    app::apply_position(&ui, &placement);
    app::begin_settle(&mut state.borrow_mut(), placement);
    if state.borrow().settings.always_on_top {
        platform_window::set_always_on_top(&ui, true);
    }
    state.borrow().handle.set_demand(state.borrow().demand());

    ui.run().expect("event loop");
    diskview::shutdown(&mut state.borrow_mut());
    // Handle drops here: the collector thread is shut down and joined.
}

fn run_gallery(theme: Option<i32>) {
    let g = WidgetGallery::new().expect("create gallery");
    let mut commands = String::new();
    let slices = [(0.0, 0.5, "home"), (0.5, 0.8, "usr"), (0.8, 1.0, "var")];
    g.set_disk_sample(pages::vec_model(
        slices
            .into_iter()
            .map(|(a0, a1, name)| {
                sunburst::path(
                    &mut commands,
                    btm_core::diskmap::Placed {
                        a0: a0 + 0.002,
                        a1: a1 - 0.002,
                        r_in: 64.0,
                        r_out: 118.0,
                        alpha: 1.0,
                    },
                    260.0,
                );
                SunSlice {
                    commands: commands.as_str().into(),
                    tint: util::name_tint(name),
                    fade: 0.0,
                    alpha: 1.0,
                }
            })
            .collect(),
    ));
    if let Some(m) = theme {
        g.global::<Theme>().set_mode(m);
    }
    g.run().expect("gallery");
}
