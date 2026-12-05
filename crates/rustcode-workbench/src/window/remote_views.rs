//! Behaviour behind the Remote Explorer and the Ports panel.

use super::{PendingLocalPrompt, WorkbenchWindow};
use crate::remote::{RemoteRequest, RemoteViewAction};
use crate::workbench_view::FocusedRegion;

#[derive(Default)]
pub(super) struct RemoteViewState {
    /// Whether the Remote Explorer was showing at the last poll.
    explorer_shown: bool,
    containers: Option<std::sync::mpsc::Receiver<Result<Vec<String>, String>>>,
    wsl_distros: Option<std::sync::mpsc::Receiver<Result<Vec<rustcode_remote::WslDistro>, String>>>,
}

impl RemoteViewState {
    pub(super) fn is_listing_containers(&self) -> bool {
        self.containers.is_some() || self.wsl_distros.is_some()
    }
}

impl WorkbenchWindow {
    /// Refresh the Remote Explorer when it is opened, and keep it and Ports in step with
    /// the connection.
    pub fn poll_remote_views(&mut self) {
        let connected = self.remote_label.is_some();
        self.view.ports_view.connected = connected;
        if !connected {
            self.view.ports_view.ports.clear();
            self.view.ports_view.metadata.clear();
            self.view.remote_explorer.extension_badges.clear();
        }
        self.view.remote_explorer.current = self.remote_label.clone();

        let shown = self.view.layout.sidebar_visible
            && self.view.layout.active_sidebar_view == "workbench.view.remote";
        if shown && !self.remote_views.explorer_shown {
            self.view.remote_explorer.ssh_hosts = crate::remote::configured_ssh_hosts();
            let ws_root = self
                .view
                .workspace
                .folders()
                .first()
                .map(|f| f.path.clone())
                .filter(|p| !rustcode_platform::workspace_fs::is_mounted_path(p));
            self.view.remote_explorer.compose_services = ws_root
                .as_deref()
                .map(crate::remote::discover_compose_targets)
                .unwrap_or_default();
            self.view.remote_explorer.active_devcontainer_folder = ws_root
                .filter(|p| crate::remote::has_devcontainer(p));

            let docker_path = self
                .config
                .get::<String>("remote.containers.dockerPath")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let (tx, rx) = std::sync::mpsc::channel();
            // `docker ps` / `podman ps` can take seconds when the daemon is down.
            std::thread::spawn(move || {
                let _ = tx.send(crate::remote::list_running_containers_with_runtime(
                    docker_path.as_deref(),
                ));
            });
            self.remote_views.containers = Some(rx);

            let (wtx, wrx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = wtx.send(crate::remote::configured_wsl_distros());
            });
            self.remote_views.wsl_distros = Some(wrx);
        }
        self.remote_views.explorer_shown = shown;

        let listed = self
            .remote_views
            .containers
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        if let Some(result) = listed {
            self.remote_views.containers = None;
            let (containers, error) = match result {
                Ok(containers) => (containers, None),
                Err(_) => (Vec::new(), Some("Docker is not available.".to_string())),
            };
            self.view.remote_explorer.containers = containers;
            self.view.remote_explorer.containers_error = error;
        }

        let wsl_listed = self
            .remote_views
            .wsl_distros
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        if let Some(result) = wsl_listed {
            self.remote_views.wsl_distros = None;
            match result {
                Ok(distros) => self.view.remote_explorer.set_wsl_distros(&distros),
                Err(err) => {
                    self.view.remote_explorer.wsl_distros.clear();
                    self.view.remote_explorer.wsl_error = Some(err);
                }
            }
        }
    }

    pub(super) fn focus_ports_view(&mut self) {
        self.view.layout.set_panel_tab("ports");
        self.view.focused_region = FocusedRegion::Panel;
        self.sync_focus_context_keys();
    }

    pub(super) fn prompt_forward_port(&mut self) {
        self.focus_ports_view();
        if self.remote_label.is_none() {
            self.view.notifications.push_builtin_info(
                "builtin:forwardPortLocal",
                "Connect to a remote before forwarding ports.",
                &[],
            );
            return;
        }
        self.pending_local_prompt = Some(PendingLocalPrompt::ForwardPortInput);
        self.view.prompt_overlay.open_local_input_box(
            "remote.forwardPort",
            Some("Forward a Port".to_string()),
            Some("Port number on the remote host".to_string()),
            Some("3000".to_string()),
            None,
        );
    }

    pub(super) fn handle_remote_view_action(&mut self, action: RemoteViewAction) {
        match action {
            RemoteViewAction::Command(command) => self.handle_builtin_command_effects(&command),
            RemoteViewAction::Connect(request) => self.request_remote(request),
            RemoteViewAction::StopForwarding(port) => {
                self.request_remote(RemoteRequest::StopForwarding { port });
            }
            RemoteViewAction::OpenPort(port) => {
                if let Some(bridge) = &self.language_bridge {
                    bridge
                        .env_manager
                        .open_external(&format!("http://localhost:{port}"));
                }
            }
        }
    }
}
