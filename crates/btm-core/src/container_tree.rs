//! Container rows, action rules and grouping.
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Runtime {
    Docker,
    Podman,
}
impl Runtime {
    pub fn label(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Paused,
    Exited,
    Created,
    Restarting,
    Dead,
    Removing,
    Unknown,
}
impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Exited => "exited",
            Self::Created => "created",
            Self::Restarting => "restarting",
            Self::Dead => "dead",
            Self::Removing => "removing",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Kill,
    Pause,
    Resume,
    Delete,
}
impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
            Self::Kill => "Kill",
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::Delete => "Delete",
        }
    }
    pub fn allows(self, state: State) -> bool {
        match self {
            Self::Start => matches!(state, State::Exited | State::Created),
            Self::Stop | Self::Restart | Self::Pause => state == State::Running,
            Self::Kill => matches!(state, State::Running | State::Restarting),
            Self::Resume => state == State::Paused,
            Self::Delete => state != State::Removing,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub socket: String,
    pub id: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Metrics {
    pub cpu: Option<f64>,
    pub memory: Option<u64>,
    pub limit: Option<u64>,
    pub disk: Option<(u64, u64)>,
    pub network: Option<(u64, u64)>,
}
impl Metrics {
    fn add(&mut self, other: Self) {
        fn sum(a: Option<u64>, b: Option<u64>) -> Option<u64> {
            a.or(b).map(|_| a.unwrap_or_default().saturating_add(b.unwrap_or_default()))
        }
        fn pair(a: Option<(u64, u64)>, b: Option<(u64, u64)>) -> Option<(u64, u64)> {
            a.or(b).map(|_| {
                let (a, b) = (a.unwrap_or_default(), b.unwrap_or_default());
                (a.0.saturating_add(b.0), a.1.saturating_add(b.1))
            })
        }
        self.cpu = self
            .cpu
            .or(other.cpu)
            .map(|_| self.cpu.unwrap_or_default() + other.cpu.unwrap_or_default());
        self.memory = sum(self.memory, other.memory);
        self.limit = sum(self.limit, other.limit);
        self.disk = pair(self.disk, other.disk);
        self.network = pair(self.network, other.network);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Container {
    pub key: Key,
    pub runtime: Runtime,
    pub name: String,
    pub group: Option<String>,
    pub state: State,
    pub health: String,
    pub command: String,
    pub ports: Vec<String>,
    pub metrics: Metrics,
}

#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub rows: Arc<Vec<Container>>,
    pub message: String,
    /// Whether `message` reports a failure rather than plain status.
    pub failed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Source,
    Name,
    Cpu,
    Memory,
    Disk,
    Network,
    Status,
}

#[derive(Debug, PartialEq)]
pub struct Group<'a> {
    pub key: (String, String),
    pub members: Vec<&'a Container>,
    pub shown: Vec<&'a Container>,
    pub expanded: bool,
    pub metrics: Metrics,
    pub running: usize,
}

pub fn groups<'a>(
    rows: &'a [Container],
    query: &str,
    collapsed: &HashSet<(String, String)>,
    sort: Option<(Column, bool)>,
) -> Vec<Group<'a>> {
    use Column::*;
    let mut grouped = BTreeMap::<_, Vec<_>>::new();
    let query = query.trim().to_lowercase();
    for r in rows {
        let key = r.group.as_ref().map(|g| (r.key.socket.clone(), g.clone())).unwrap_or_default();
        grouped.entry(key).or_default().push(r);
    }
    let compare = |column, a: Metrics, b: Metrics| match column {
        Cpu => a.cpu.partial_cmp(&b.cpu).unwrap_or(std::cmp::Ordering::Equal),
        Memory => a.memory.cmp(&b.memory),
        Disk => {
            a.disk.map(|(r, w)| r.saturating_add(w)).cmp(&b.disk.map(|(r, w)| r.saturating_add(w)))
        }
        Network => a
            .network
            .map(|(r, w)| r.saturating_add(w))
            .cmp(&b.network.map(|(r, w)| r.saturating_add(w))),
        _ => std::cmp::Ordering::Equal,
    };
    let mut out: Vec<_> = grouped
        .into_iter()
        .filter_map(|(key, mut members)| {
            members.sort_by(|a, b| {
                let order = match sort {
                    None => (b.state == State::Running).cmp(&(a.state == State::Running)),
                    Some((column, descending)) => {
                        let o = match column {
                            Source => a.runtime.cmp(&b.runtime),
                            Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                            Status => a.state.label().cmp(b.state.label()),
                            _ => compare(column, a.metrics, b.metrics),
                        };
                        if descending {
                            o.reverse()
                        } else {
                            o
                        }
                    }
                };
                order
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    .then_with(|| a.key.id.cmp(&b.key.id))
            });
            let shown: Vec<_> = members
                .iter()
                .copied()
                .filter(|r| {
                    query.is_empty()
                        || [
                            &*r.name,
                            r.runtime.label(),
                            r.state.label(),
                            &r.health,
                            &r.command,
                            &key.1,
                        ]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&query))
                })
                .collect();
            if shown.is_empty() {
                return None;
            }
            let mut metrics = Metrics::default();
            for r in &members {
                metrics.add(r.metrics);
            }
            let running = members.iter().filter(|r| r.state == State::Running).count();
            let expanded = !query.is_empty() || !collapsed.contains(&key);
            Some(Group { key, members, shown, expanded, metrics, running })
        })
        .collect();
    out.sort_by(|a, b| {
        a.key.1.is_empty().cmp(&b.key.1.is_empty()).then_with(|| {
            let order = match sort {
                Some((column, desc)) => {
                    let o = match column {
                        Name => a.key.1.cmp(&b.key.1),
                        Source => a.members[0].runtime.cmp(&b.members[0].runtime),
                        Status => a.running.cmp(&b.running),
                        _ => compare(column, a.metrics, b.metrics),
                    };
                    if desc {
                        o.reverse()
                    } else {
                        o
                    }
                }
                None => std::cmp::Ordering::Equal,
            };
            order.then_with(|| a.key.1.cmp(&b.key.1))
        })
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn groups_separate_sockets_and_search_temporarily_expands() {
        let mut rows: Vec<_> = ["a", "a", "b", "c"]
            .into_iter()
            .enumerate()
            .map(|(i, socket)| Container {
                key: Key { socket: socket.into(), id: i.to_string() },
                runtime: Runtime::Docker,
                name: format!("worker-{i}"),
                group: (i != 3).then(|| "app".into()),
                state: State::Running,
                health: String::new(),
                command: String::new(),
                ports: vec![],
                metrics: Metrics { cpu: Some(2.0), ..Default::default() },
            })
            .collect();
        rows[0].state = State::Exited;
        let collapsed = HashSet::from([("a".into(), "app".into())]);
        let g = groups(&rows, "", &collapsed, None);
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].members[0].name, "worker-1");
        assert_eq!(g[0].metrics.cpu, Some(4.0));
        assert!(!g[0].expanded);
        assert!(g[2].key.1.is_empty());
        let g = groups(&rows, "worker-0", &collapsed, None);
        assert_eq!(g[0].shown.len(), 1);
        assert!(g[0].expanded);
        assert!(Action::Start.allows(State::Exited));
        assert!(!Action::Restart.allows(State::Paused));
    }
}
