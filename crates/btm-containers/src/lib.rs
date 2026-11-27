//! Local Docker-compatible container runtimes.
#![cfg(unix)]

use bollard::{
    models::{
        ContainerCpuStats, ContainerStatsResponse, ContainerSummary, ContainerSummaryStateEnum,
        PortSummary,
    },
    query_parameters::*,
    Docker, API_DEFAULT_VERSION,
};
use btm_core::{container_tree::*, error::ActionError, traits::ContainerProvider};
use futures_util::{future::join_all, StreamExt};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    os::unix::fs::FileTypeExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    runtime::{Builder, Handle},
    sync::{mpsc, watch},
    task::JoinHandle,
};

const SHORT: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_secs(5);
const MAX_STREAMS: usize = 32;
const HINT: &str = "No local container runtime is reachable. For rootless Podman, run systemctl --user enable --now podman.socket. For Docker, start Docker and check your socket permissions.";

type Clients = Arc<Mutex<HashMap<String, (Docker, Runtime)>>>;

pub struct Provider {
    handle: Handle,
    listing: Arc<Mutex<Listing>>,
    clients: Clients,
    visible: watch::Sender<bool>,
    stats_rows: watch::Sender<Vec<Key>>,
    refresh: mpsc::Sender<()>,
}

impl Provider {
    pub fn new() -> std::io::Result<Self> {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let handle = runtime.handle().clone();
        let listing = Arc::new(Mutex::new(Listing {
            message: "Checking local container runtimes…".into(),
            ..Default::default()
        }));
        let clients = Clients::default();
        let (visible, visibility) = watch::channel(false);
        let (stats_rows, viewport) = watch::channel(Vec::new());
        let (refresh, requests) = mpsc::channel(1);
        let (out, connections) = (listing.clone(), clients.clone());
        std::thread::Builder::new().name("btm-containers".into()).spawn(move || {
            runtime.block_on(worker(out, connections, visibility, viewport, requests));
        })?;
        Ok(Self { handle, listing, clients, visible, stats_rows, refresh })
    }

    fn request<
        T: Send + 'static,
        F: Future<Output = Result<T, bollard::errors::Error>> + Send + 'static,
    >(
        &self,
        row: &Container,
        op: &'static str,
        f: impl FnOnce(Docker, String) -> F + Send + 'static,
    ) -> Result<T, ActionError> {
        let client = self
            .clients
            .lock()
            .unwrap()
            .get(&row.key.socket)
            .map(|(client, _)| client.clone())
            .ok_or_else(|| error(op, "The runtime socket is no longer reachable."))?;
        let id = row.key.id.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.handle.spawn(async move {
            let _ = tx.send(f(client, id).await);
        });
        rx.recv().map_err(|e| error(op, e))?.map_err(|e| error(op, e))
    }
}

fn error(op: &str, cause: impl std::fmt::Display) -> ActionError {
    ActionError::new(op, None, None, cause.to_string())
}

impl ContainerProvider for Provider {
    fn listing(&self) -> Listing {
        self.listing.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn refresh(&self) {
        let _ = self.refresh.try_send(());
    }
    fn set_visible(&self, visible: bool) {
        self.visible.send_if_modified(|old| {
            let change = *old != visible;
            *old = visible;
            change
        });
    }
    fn set_stats_rows(&self, rows: Vec<Key>) {
        self.stats_rows.send_if_modified(|old| {
            if *old == rows {
                false
            } else {
                *old = rows;
                true
            }
        });
    }
    fn perform(&self, row: &Container, action: Action, timeout: i32) -> Result<(), ActionError> {
        self.request(row, action.label(), move |d, id| async move {
            let d = d.with_timeout(Duration::from_secs(timeout.max(0) as u64 + 8));
            match action {
                Action::Start => d.start_container(&id, None).await,
                Action::Stop => {
                    d.stop_container(
                        &id,
                        Some(StopContainerOptionsBuilder::default().t(timeout).build()),
                    )
                    .await
                }
                Action::Restart => {
                    d.restart_container(
                        &id,
                        Some(RestartContainerOptionsBuilder::default().t(timeout).build()),
                    )
                    .await
                }
                Action::Kill => {
                    d.kill_container(
                        &id,
                        Some(KillContainerOptionsBuilder::default().signal("SIGKILL").build()),
                    )
                    .await
                }
                Action::Pause => d.pause_container(&id).await,
                Action::Resume => d.unpause_container(&id).await,
                Action::Delete => {
                    d.remove_container(
                        &id,
                        Some(RemoveContainerOptionsBuilder::default().force(true).build()),
                    )
                    .await
                }
            }
        })
    }
    fn logs(&self, row: &Container, lines: usize) -> Result<String, ActionError> {
        self.request(row, "Container logs", move |d, id| async move {
            let options = LogsOptionsBuilder::default()
                .tail(&lines.to_string())
                .stdout(true)
                .stderr(true)
                .timestamps(true)
                .build();
            let mut stream = d.logs(&id, Some(options));
            let mut bytes = Vec::new();
            const LIMIT: usize = 1024 * 1024;
            while let Some(item) = stream.next().await {
                let item = item?;
                let slice = item.as_ref();
                bytes.extend_from_slice(&slice[..slice.len().min(LIMIT - bytes.len())]);
                if bytes.len() == LIMIT {
                    return Ok(format!(
                        "{}\n[Log output truncated]",
                        String::from_utf8_lossy(&bytes)
                    ));
                }
            }
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        })
    }
    fn config(&self, row: &Container) -> Result<Vec<(String, String)>, ActionError> {
        self.request(row, "Container config", |d, id| async move {
            let info = d.with_timeout(SHORT).inspect_container(&id, None).await?;
            let data = serde_json::to_value(info).unwrap_or_default();
            Ok([
                ("Created", "/Created"),
                ("Image", "/Config/Image"),
                ("Working directory", "/Config/WorkingDir"),
                ("User", "/Config/User"),
                ("Hostname", "/Config/Hostname"),
                ("Entrypoint", "/Config/Entrypoint"),
                ("Command", "/Config/Cmd"),
                ("Environment", "/Config/Env"),
                ("Labels", "/Config/Labels"),
                ("Healthcheck", "/Config/Healthcheck"),
                ("Restart policy", "/HostConfig/RestartPolicy"),
                ("PID mode", "/HostConfig/PidMode"),
                ("IPC mode", "/HostConfig/IpcMode"),
                ("Network mode", "/HostConfig/NetworkMode"),
                ("Privileged", "/HostConfig/Privileged"),
                ("Capabilities added", "/HostConfig/CapAdd"),
                ("Capabilities dropped", "/HostConfig/CapDrop"),
                ("Security options", "/HostConfig/SecurityOpt"),
                ("Device requests", "/HostConfig/DeviceRequests"),
                ("Mounts", "/Mounts"),
                ("Networks", "/NetworkSettings/Networks"),
            ]
            .into_iter()
            .filter_map(|(label, path)| {
                let v = data.pointer(path)?;
                let value = match v {
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Array(a) if a.iter().all(|v| v.is_string()) => {
                        a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join("\n")
                    }
                    _ => serde_json::to_string_pretty(v).unwrap_or_default(),
                };
                Some((label.into(), value))
            })
            .collect())
        })
    }
}

fn sockets() -> Vec<(PathBuf, Runtime)> {
    let mut paths = Vec::new();
    if let Some(path) = std::env::var("DOCKER_HOST")
        .ok()
        .and_then(|s| s.strip_prefix("unix://").filter(|p| p.starts_with('/')).map(PathBuf::from))
    {
        let runtime = if path.file_name().is_some_and(|name| name == "podman.sock") {
            Runtime::Podman
        } else {
            Runtime::Docker
        };
        paths.push((path, runtime));
    }
    // SAFETY: getuid takes no pointers and has no preconditions.
    let run = btm_ipc::runtime_dir(unsafe { libc::getuid() });
    paths.extend([
        (run.join("podman/podman.sock"), Runtime::Podman),
        ("/run/podman/podman.sock".into(), Runtime::Podman),
        ("/var/run/docker.sock".into(), Runtime::Docker),
        (run.join("docker.sock"), Runtime::Docker),
    ]);
    unique_sockets(paths)
}

fn unique_sockets(paths: Vec<(PathBuf, Runtime)>) -> Vec<(PathBuf, Runtime)> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .map(|(p, r)| (p.canonicalize().unwrap_or(p), r))
        .filter(|(p, _)| seen.insert(p.clone()))
        .collect()
}

async fn connect(path: &str, hint: Runtime) -> Result<(Docker, Runtime), bollard::errors::Error> {
    let d = Docker::connect_with_unix(path, SHORT.as_secs(), API_DEFAULT_VERSION)?
        .negotiate_version()
        .await?;
    let version = d.version().await?;
    let identify = |s: &str| s.to_ascii_lowercase().contains("podman");
    let podman = version.platform.is_some_and(|p| identify(&p.name))
        || version.components.unwrap_or_default().iter().any(|c| identify(&c.name));
    Ok((d.with_timeout(Duration::from_secs(120)), if podman { Runtime::Podman } else { hint }))
}

fn port(p: PortSummary) -> String {
    let proto = p.typ.map(|p| p.to_string()).unwrap_or_else(|| "tcp".into());
    let target = format!("{}/{proto}", p.private_port);
    let Some(public) = p.public_port else { return target };
    let ip = p.ip.as_deref().unwrap_or("0.0.0.0");
    if ip.contains(':') {
        format!("[{ip}]:{public}->{target}")
    } else {
        format!("{ip}:{public}->{target}")
    }
}

fn row(socket: &str, runtime: Runtime, c: ContainerSummary) -> Option<Container> {
    use ContainerSummaryStateEnum as S;
    let id = c.id.filter(|id| !id.is_empty())?;
    let name = c
        .names
        .and_then(|names| names.into_iter().next())
        .map(|s| s.trim_start_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.chars().take(12).collect());
    let state = match c.state {
        Some(S::RUNNING) => State::Running,
        Some(S::PAUSED) => State::Paused,
        Some(S::EXITED) => State::Exited,
        Some(S::CREATED) => State::Created,
        Some(S::RESTARTING) => State::Restarting,
        Some(S::DEAD) => State::Dead,
        Some(S::REMOVING) => State::Removing,
        _ => State::Unknown,
    };
    let labels = c.labels.unwrap_or_default();
    let group = ["com.docker.compose.project", "io.podman.compose.project", "io.podman.pod.name"]
        .into_iter()
        .find_map(|k| labels.get(k).filter(|s| !s.is_empty()))
        .cloned();
    let health = c
        .health
        .and_then(|h| h.status)
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty() && s != "none")
        .or_else(|| {
            let s = c.status.as_deref()?;
            ["unhealthy", "healthy", "health: starting"]
                .into_iter()
                .find(|h| s.contains(&format!("({h})")))
                .map(str::to_string)
        })
        .unwrap_or_default();
    let mut ports: Vec<_> = c.ports.unwrap_or_default().into_iter().map(port).collect();
    ports.sort();
    ports.dedup();
    Some(Container {
        key: Key { socket: socket.into(), id },
        runtime,
        name,
        group,
        state,
        health,
        command: c.command.unwrap_or_default(),
        ports,
        metrics: Metrics::default(),
    })
}

#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    cpu: Option<u64>,
    disk: Option<(u64, u64)>,
    net: Option<(u64, u64)>,
}

fn metrics(data: &ContainerStatsResponse, at: Instant, prev: Option<Sample>) -> (Sample, Metrics) {
    let total = |c: &ContainerCpuStats| c.cpu_usage.as_ref()?.total_usage;
    let cpu = data.cpu_stats.as_ref().and_then(total);
    let disk = data.blkio_stats.as_ref().and_then(|b| b.io_service_bytes_recursive.as_ref()).map(
        |entries| {
            let mut counts = (0u64, 0u64);
            for e in entries {
                let v = e.value.unwrap_or_default();
                match e.op.as_deref() {
                    Some("Read" | "read") => counts.0 = counts.0.saturating_add(v),
                    Some("Write" | "write") => counts.1 = counts.1.saturating_add(v),
                    _ => {}
                }
            }
            counts
        },
    );
    let net = data.networks.as_ref().map(|net| {
        net.values().fold((0u64, 0u64), |(rx, tx), n| {
            (
                rx.saturating_add(n.rx_bytes.unwrap_or_default()),
                tx.saturating_add(n.tx_bytes.unwrap_or_default()),
            )
        })
    });
    let docker_cpu = || {
        let cur = data.cpu_stats.as_ref()?;
        let pre = data.precpu_stats.as_ref()?;
        let old = total(pre).filter(|c| *c > 0)?;
        let delta = cpu?.checked_sub(old)?;
        let system = cur.system_cpu_usage?.checked_sub(pre.system_cpu_usage?)?;
        let cores = cur
            .online_cpus
            .filter(|n| *n > 0)
            .or_else(|| cur.cpu_usage.as_ref()?.percpu_usage.as_ref().map(|c| c.len() as u32))
            .filter(|n| *n > 0)?;
        (system > 0).then(|| delta as f64 / system as f64 * cores as f64 * 100.0)
    };
    let elapsed =
        prev.map(|p| at.saturating_duration_since(p.at).as_secs_f64()).filter(|d| *d > 0.0);
    let rate = |current: Option<(u64, u64)>, old: Option<(u64, u64)>| {
        let (a, b) = current?;
        let (x, y) = old?;
        let dt = elapsed?;
        Some(((a.checked_sub(x)? as f64 / dt) as u64, (b.checked_sub(y)? as f64 / dt) as u64))
    };
    let cache = data
        .memory_stats
        .as_ref()
        .and_then(|m| m.stats.as_ref())
        .and_then(|s| {
            s.get("total_inactive_file")
                .or_else(|| s.get("inactive_file"))
                .or_else(|| s.get("cache"))
        })
        .copied()
        .unwrap_or_default();
    let mem = data.memory_stats.as_ref();
    let result = Metrics {
        cpu: docker_cpu()
            .or_else(|| Some(cpu?.checked_sub(prev?.cpu?)? as f64 / (elapsed? * 1e9) * 100.0)),
        memory: mem.and_then(|m| m.usage).map(|n| n.saturating_sub(cache)),
        limit: mem.and_then(|m| m.limit),
        disk: rate(disk, prev.and_then(|p| p.disk)),
        network: rate(net, prev.and_then(|p| p.net)),
    };
    (Sample { at, cpu, disk, net }, result)
}

fn merge_metrics(last: &mut Metrics, sample: Metrics) {
    last.cpu = sample.cpu.or(last.cpu);
    last.memory = sample.memory.or(last.memory);
    last.limit = sample.limit.or(last.limit);
    last.disk = sample.disk.or(last.disk);
    last.network = sample.network.or(last.network);
}

fn carry_running_metrics(previous: &[Container], next: &mut [Container]) {
    let last: HashMap<_, _> = previous.iter()
        .filter(|row| row.state == State::Running)
        .map(|row| (&row.key, row.metrics))
        .collect();
    for row in next.iter_mut().filter(|row| row.state == State::Running) {
        if let Some(metrics) = last.get(&row.key) {
            row.metrics = *metrics;
        }
    }
}

struct Stats {
    task: JoinHandle<()>,
    last: Arc<Mutex<Metrics>>,
}
impl Drop for Stats {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn stream(d: Docker, id: String) -> Stats {
    let last = Arc::new(Mutex::new(Metrics::default()));
    let out = last.clone();
    let task = tokio::spawn(async move {
        let mut samples = d.stats(&id, Some(StatsOptionsBuilder::default().stream(true).build()));
        let mut prev = None;
        while let Some(Ok(data)) = samples.next().await {
            let (sample, value) = metrics(&data, Instant::now(), prev);
            merge_metrics(&mut out.lock().unwrap_or_else(|e| e.into_inner()), value);
            prev = Some(sample);
        }
    });
    Stats { task, last }
}

async fn listing(
    clients: &Clients,
    failed: &mut HashMap<String, Instant>,
) -> (Vec<Container>, String, bool) {
    let mut errors = Vec::new();
    let mut work = Vec::new();
    for (path, hint) in sockets() {
        let Some(socket) = path.to_str().map(str::to_string) else { continue };
        match path.metadata() {
            Ok(m) if m.file_type().is_socket() => (),
            Ok(_) => {
                errors.push(format!("{} is not a socket", path.display()));
                continue;
            }
            Err(e) => {
                errors.push(format!("{}: {e}", path.display()));
                continue;
            }
        }
        if failed.get(&socket).is_some_and(|t| t.elapsed() < RETRY) {
            errors.push(format!("Retrying {socket} shortly"));
            continue;
        }
        let client = clients.lock().unwrap_or_else(|e| e.into_inner()).get(&socket).cloned();
        work.push(async move {
            let result = async {
                let (d, r) = match client {
                    Some(c) => c,
                    None => connect(&socket, hint).await?,
                };
                let rows = d
                    .clone()
                    .with_timeout(SHORT)
                    .list_containers(Some(
                        ListContainersOptionsBuilder::default().all(true).build(),
                    ))
                    .await?;
                Ok::<_, bollard::errors::Error>((d, r, rows))
            }
            .await;
            (socket, result)
        });
    }
    let mut connections = HashMap::new();
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for (socket, res) in join_all(work).await {
        match res {
            Ok((d, r, list)) => {
                failed.remove(&socket);
                rows.extend(
                    list.into_iter()
                        .filter_map(|c| row(&socket, r, c))
                        .filter(|c| seen.insert(c.key.id.clone())),
                );
                connections.insert(socket, (d, r));
            }
            Err(e) => {
                errors.push(format!("{socket}: {e}"));
                failed.insert(socket, Instant::now());
            }
        }
    }
    let unreachable = connections.is_empty();
    let message = if unreachable {
        format!("{HINT}\n{}", errors.join("\n"))
    } else if rows.is_empty() {
        "No containers found.".into()
    } else {
        String::new()
    };
    *clients.lock().unwrap_or_else(|e| e.into_inner()) = connections;
    (rows, message, unreachable)
}

async fn worker(
    out: Arc<Mutex<Listing>>,
    clients: Clients,
    mut visible: watch::Receiver<bool>,
    mut viewport: watch::Receiver<Vec<Key>>,
    mut requests: mpsc::Receiver<()>,
) {
    let mut streams = HashMap::<Key, Stats>::new();
    let mut failed = HashMap::new();
    let (mut rows, mut message, mut message_failed) = (Arc::new(Vec::new()), String::new(), false);
    loop {
        let fetch = tokio::select! {
            v = visible.changed() => {
                if v.is_err() { break; }
                if !*visible.borrow_and_update() { streams.clear(); continue; }
                true
            }
            r = requests.recv() => {
                if r.is_none() { break; }
                if !*visible.borrow() { continue; }
                true
            }
            v = viewport.changed() => {
                if v.is_err() { break; }
                if !*visible.borrow() { continue; }
                false
            }
        };
        if fetch {
            let (mut next, status, status_failed) = tokio::select! {
                result = listing(&clients,&mut failed) => result,
                _ = visible.changed() => { streams.clear(); continue; }
            };
            carry_running_metrics(&rows, &mut next);
            (rows, message, message_failed) = (Arc::new(next), status, status_failed);
            let _ = requests.try_recv();
        }
        let running: HashSet<_> =
            rows.iter().filter(|row| row.state == State::Running).map(|row| &row.key).collect();
        let wanted: HashSet<_> = viewport
            .borrow_and_update()
            .iter()
            .filter(|key| running.contains(*key))
            .take(MAX_STREAMS)
            .cloned()
            .collect();
        streams.retain(|k, s| wanted.contains(k) && !s.task.is_finished());
        for index in 0..rows.len() {
            let row = &rows[index];
            if let Some(s) = streams.get(&row.key) {
                let mut metrics = row.metrics;
                merge_metrics(&mut metrics, *s.last.lock().unwrap_or_else(|e| e.into_inner()));
                if metrics != row.metrics {
                    Arc::make_mut(&mut rows)[index].metrics = metrics;
                }
            } else if wanted.contains(&row.key) {
                if let Some((d, _)) = clients.lock().unwrap_or_else(|e| e.into_inner()).get(&row.key.socket) {
                    streams.insert(row.key.clone(), stream(d.clone(), row.key.id.clone()));
                }
            }
        }
        *out.lock().unwrap_or_else(|e| e.into_inner()) = Listing { rows: rows.clone(), message: message.clone(), failed: message_failed };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refreshing_rows_with_missing_samples_keeps_running_metrics() {
        let make_row = |state| {
            let summary = serde_json::from_str(r#"{"Id":"container-id","State":"running"}"#).unwrap();
            Container { state, ..row("socket", Runtime::Docker, summary).unwrap() }
        };
        let mut previous = make_row(State::Running);
        previous.metrics = Metrics {
            cpu: Some(3.0), memory: Some(128), disk: Some((1, 2)), ..Metrics::default()
        };
        let mut next = [make_row(State::Running)];
        carry_running_metrics(std::slice::from_ref(&previous), &mut next);
        merge_metrics(&mut next[0].metrics, Metrics::default());
        assert_eq!(next[0].metrics, previous.metrics);
        merge_metrics(&mut next[0].metrics, Metrics { cpu: Some(0.0), ..Metrics::default() });
        assert_eq!(next[0].metrics.cpu, Some(0.0));
        assert_eq!(next[0].metrics.memory, Some(128));

        let mut stopped = [make_row(State::Exited)];
        carry_running_metrics(&next, &mut stopped);
        assert_eq!(stopped[0].metrics, Metrics::default());
        carry_running_metrics(&stopped, &mut next);
        let mut restarted = [make_row(State::Running)];
        carry_running_metrics(&stopped, &mut restarted);
        assert_eq!(restarted[0].metrics, Metrics::default());
    }

    #[test]
    fn samples_compute_cpu_cache_and_rates() {
        let data = serde_json::from_str(r#"{"cpu_stats":{"cpu_usage":{"total_usage":1000000010},"system_cpu_usage":8000000020,"online_cpus":4},"precpu_stats":{"cpu_usage":{"total_usage":10},"system_cpu_usage":20},"memory_stats":{"usage":100,"limit":200,"stats":{"inactive_file":20}},"networks":{"a":{"rx_bytes":200,"tx_bytes":80}},"blkio_stats":{"io_service_bytes_recursive":[{"op":"Read","value":10},{"op":"Write","value":8}]}}"#).unwrap();
        let t = Instant::now();
        let (_, m) = metrics(
            &data,
            t,
            Some(Sample {
                at: t - Duration::from_secs(2),
                cpu: Some(10),
                net: Some((100, 20)),
                disk: Some((2, 2)),
            }),
        );
        assert_eq!(
            m,
            Metrics {
                cpu: Some(50.0),
                memory: Some(80),
                limit: Some(200),
                disk: Some((4, 3)),
                network: Some((50, 30))
            }
        );
        assert_eq!(metrics(&data, t, None).1.disk, None);
    }
    #[test]
    fn ports_include_ipv6_and_protocol() {
        assert_eq!(
            port(PortSummary {
                ip: Some("::".into()),
                public_port: Some(8080),
                private_port: 80,
                ..Default::default()
            }),
            "[::]:8080->80/tcp"
        );
    }
    #[test]
    fn compatibility_stats_and_container_status() {
        let data = serde_json::from_str(r#"{"cpu_stats":{"cpu_usage":{"total_usage":500000000}},"memory_stats":{"usage":100,"stats":{"cache":30}}}"#).unwrap();
        let t = Instant::now();
        let (old, first) = metrics(&data, t, None);
        assert_eq!(first.cpu, None);
        assert_eq!(first.memory, Some(70));
        let next = serde_json::from_str(r#"{"cpu_stats":{"cpu_usage":{"total_usage":750000000}}}"#)
            .unwrap();
        assert_eq!(metrics(&next, t + Duration::from_secs(1), Some(old)).1.cpu, Some(25.0));
        let summary = serde_json::from_str(r#"{"Id":"abc","Names":["/worker"],"Status":"Up (unhealthy)","State":"running","Labels":{"io.podman.pod.name":"pod"}}"#).unwrap();
        let item = row("socket", Runtime::Podman, summary).unwrap();
        assert_eq!(item.name, "worker");
        assert_eq!(item.health, "unhealthy");
        assert_eq!(item.group.as_deref(), Some("pod"));
        assert_eq!(item.state, State::Running);
    }

    #[test]
    fn socket_alias_is_deduplicated() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("podman.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let alias = temp.path().join("docker.sock");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        assert_eq!(
            unique_sockets(vec![(path.clone(), Runtime::Podman), (alias, Runtime::Docker)]),
            vec![(path.canonicalize().unwrap(), Runtime::Podman)]
        );
    }

    #[test]
    #[ignore = "Requires a reachable local Docker or Podman socket"]
    fn list_real_daemon() {
        let provider = Provider::new().unwrap();
        provider.set_visible(true);
        for _ in 0..80 {
            let result = provider.listing();
            if !result.message.starts_with("Checking") {
                assert!(!result.message.starts_with(HINT), "{}", result.message);
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("Timed out listing containers");
    }
}
