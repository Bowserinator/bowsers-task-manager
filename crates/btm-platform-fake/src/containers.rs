use btm_core::{container_tree::*, error::ActionError, traits::ContainerProvider};
use std::sync::{Arc, Mutex};

pub(crate) struct FakeContainers(Mutex<Listing>);

impl FakeContainers {
    pub fn new(seed: u64) -> Self {
        let rows = [
            ("postgres", Some("web"), Runtime::Docker, State::Running, "healthy"),
            ("frontend", Some("web"), Runtime::Docker, State::Running, "unhealthy"),
            ("migrations", Some("web"), Runtime::Docker, State::Exited, ""),
            ("build-worker", Some("build"), Runtime::Podman, State::Paused, ""),
            ("registry", Some("build"), Runtime::Podman, State::Running, ""),
            ("cache", None, Runtime::Podman, State::Restarting, ""),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (name, group, runtime, state, health))| Container {
            key: Key { socket: runtime.label().into(), id: format!("{i:012x}{seed:016x}") },
            runtime,
            name: name.into(),
            group: group.map(str::to_owned),
            state,
            health: health.into(),
            command: format!("/usr/bin/{name} --config /etc/{name}/config.toml --log-level info"),
            ports: (0..i).map(|p| format!("0.0.0.0:{}->80/tcp", 8080 + p)).collect(),
            metrics: if state == State::Running {
                Metrics {
                    cpu: Some(3.5 + i as f64),
                    memory: Some(1 << (22 + i)),
                    limit: Some(1 << 30),
                    disk: Some((1024, 4096)),
                    network: Some((2048, 512)),
                }
            } else {
                Metrics::default()
            },
        })
        .collect();
        Self(Mutex::new(Listing { rows: Arc::new(rows), message: String::new(), failed: false }))
    }
}

impl ContainerProvider for FakeContainers {
    fn listing(&self) -> Listing {
        self.0.lock().unwrap().clone()
    }
    fn refresh(&self) {}
    fn set_visible(&self, _: bool) {}
    fn perform(&self, row: &Container, action: Action, _: i32) -> Result<(), ActionError> {
        let mut listing = self.0.lock().unwrap();
        let rows = Arc::make_mut(&mut listing.rows);
        let Some(index) = rows.iter().position(|r| r.key == row.key && action.allows(r.state))
        else {
            return Err(ActionError::new(
                action.label(),
                None,
                None,
                "The container is not in the required state.",
            ));
        };
        if action == Action::Delete {
            rows.remove(index);
            return Ok(());
        }
        let target = &mut rows[index];
        target.state = match action {
            Action::Stop | Action::Kill => State::Exited,
            Action::Pause => State::Paused,
            _ => State::Running,
        };
        if target.state != State::Running {
            target.metrics = Metrics::default();
        }
        Ok(())
    }
    fn logs(&self, row: &Container, _: usize) -> Result<String, ActionError> {
        Ok(format!("{}: Container initialized\n{}: Ready", row.name, row.name))
    }
    fn config(&self, row: &Container) -> Result<Vec<(String, String)>, ActionError> {
        Ok(vec![
            ("Name".into(), row.name.clone()),
            ("Command".into(), row.command.clone()),
            ("Environment".into(), "LOG_LEVEL=info".into()),
        ])
    }
}
