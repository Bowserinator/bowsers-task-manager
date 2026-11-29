# Bowser's Task Manager (`bowsers_task_manager`)

A better Task Manager for Linux. Rust + Slint (Skia, winit).

![Screenshot](screenshots/screenshot.png)

**Download:** [https://github.com/Bowserinator/bowsers-task-manager/releases](https://github.com/Bowserinator/bowsers-task-manager/releases)

## Features

**Util:**

- Tree based or list based process view with aggregated statistics, can split processes by (Apps/Background), by bound port, or by user
  - Kill, signal, set process priority, affinity, search online, end process trees, quick copy commands/PID, open file location
  - View process details: most process properties, env variables, open file descriptors, network, threads, memory, limits, namespaces, cgroup, per-core usages
- Graphs for CPU, RAM, GPU, disks, power usage/battery, thermals, network
  - Disks also show SMART data
  - Networks show addressing information
- View startup programs and services and enable/disable in the task manager
- systemd services (also untested support for openRC, runit, SysV if your system doesn't use systemd)
  - Toggle state, start/stop/restart/enable/disable/etc...
  - View logs right inside the task manager
- Sysinfo tab (basically `fastfetch` inside the app)
- (Only if your system uses `systemd`) view all recent journal log messages live
- View container statuses from podman, docker, etc... and start/stop/delete/view logs
  - Note: podman requires the `podman.socket` service to be running to collect info
- Disk/folder scanner - shows a sunburst chart for quickly seeing how your disk space is being used
- View system crontabs

**Appearance:**

- Compact mode just like windows
- Light and dark modes
- Customization: Toggle tabs and cols, set default tab, log and linear time scales, adjustable history, update rates, etc...
- **Option to show process stats as per process or (per process + sum of its children)**
- Doesn't look ass (*Opinionated)

## Building

```sh
cargo run -p btm-ui                  # live desktop session
cargo run -p btm-ui -- --fake        # the window shell (fake machine)
cargo run -p btm-cli -- --fake --ticks 3 --dump
cargo xtask check                    # fmt + clippy + tests + dependency rule
```

## Shortcuts

- `F5`: Refresh now
- `Ctrl+<1-9>` or `Shift+<1-9>`: Goto nth tab
- `Ctrl+Tab / Ctrl+Shift+Tab`: Next/prev tab
- `Alt+[F/O/V]`: File/options/view menu
- `Ctrl`: Hold to pause updates
- `Ctrl+F` or `/`: Search on tabs where search is available
- `Del`: Terminate selected process
- `Shift+Delete` Kill selected process
- Other: usual up/down/enter/right/left

## Other

### Services

- Set `BTM_SERVICE_BACKEND=systemd|openrc|runit|sysv|none` to override service host detection. The `--service-backend` flag on `bowsers_task_manager` and `btm-cli` takes precedence.
- For a user runit supervisor, launch BTM as that user with `SVDIR` set to its
absolute service directory. SysV boot controls are offered when `update-rc.d`
or `chkconfig` is available.
- System service actions on other backends require administrator access. In-app elevation requires `pkexec` and a private, user-owned `XDG_RUNTIME_DIR` (or `/run/user/<uid>` when unset).
- Service logs and systemd user entries in **Startup** are available only with systemd.
- The **Systemd Logs** tab also needs `libsystemd.so.0`. It is loaded when available, so other features do not require it.
- XDG autostart works with any backend.

### Containers

- For rootless Podman, run `systemctl --user enable --now podman.socket`.
- For Docker, start the daemon and make sure your account can access its socket. If you use the `docker` group, log out and back in after joining it.
  - A local `unix://` `DOCKER_HOST` is also supported; remote endpoints are ignored.

## Linux packages

Run these commands from the repository root: packages are written to `dist/`.

Build commands do not cross-compile.

```sh
cargo xtask package deb       # Debian / Ubuntu
cargo xtask package rpm       # Fedora / RPM-based distributions
cargo xtask package pacman    # Arch Linux (.pkg.tar.zst)
cargo xtask package tar       # installation tree as .tar.gz (no bundled libraries)
cargo xtask package all       # all four formats
```

- For DEB, RPM, and pacman, install [FPM](https://fpm.readthedocs.io/) and put its executable on `PATH` (`gem install --user-install fpm`). RPM also needs `rpmbuild`.
- For pacman, use a version of FPM with zstd support and install `bsdtar` and `zstd`.
- DEB uses Debian/Ubuntu dependency names, RPM uses Fedora names, and pacman uses Arch Linux names.

### App icon

The source icon is `crates/btm-ui/assets/icons/bowsers_task_manager.png`. To change the icon, replace that PNG, then rebuild:

```sh
packaging/gen-icons.sh           # regenerate the 16-256 px sizes in packaging/icons/
cargo build --release -p btm-ui  # update the embedded window icon
cargo xtask package all
```

(`packaging/gen-icons.sh` needs ImageMagick (`magick` or `convert`) or Python with Pillow)

## License

See LICENSE.md