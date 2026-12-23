//! The Ports panel and the Remote Explorer side bar view (WSL distros, SSH targets &
//! auth/host-key prompt banners, Dev Containers + Compose + Rebuild, forwarded ports with
//! `portsAttributes` labels & auto-forward status, and Local UI vs Remote extension badges).

use super::{RemoteRequest, SshAuthPromptView};
use parking_lot::RwLock;
use rustcode_platform::render::{
    push_label_glyph_runs, Edges, EventResult, FontMetrics, GlyphRun, InputEvent, MouseButton,
    Point, Quad, Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};
use rustcode_remote::{ExtHostPlacement, OnAutoForward, ResolvedPortAttributes, WslDistro};
use std::collections::BTreeMap;
use std::path::PathBuf;

const ROW_H: f32 = 22.0;

/// A port of the remote host that is reachable on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardedPort {
    pub remote_port: u16,
    pub local_port: u16,
}

/// Optional `portsAttributes` / auto-forward display metadata stored alongside [`ForwardedPort`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PortDisplayMetadata {
    pub label: Option<String>,
    pub protocol: String,
    pub on_auto_forward: OnAutoForward,
    pub auto_forwarded: bool,
    pub process_name: Option<String>,
}

impl PortDisplayMetadata {
    pub fn from_resolved(attrs: &ResolvedPortAttributes, auto_forwarded: bool) -> Self {
        Self {
            label: attrs.label.clone(),
            protocol: attrs.protocol.clone(),
            on_auto_forward: attrs.on_auto_forward,
            auto_forwarded,
            process_name: None,
        }
    }
}

/// Row representing an installed WSL distribution in [`RemoteExplorerView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslDistroEntry {
    pub name: String,
    pub state: String,
    pub version: u8,
    pub is_default: bool,
}

impl From<&WslDistro> for WslDistroEntry {
    fn from(d: &WslDistro) -> Self {
        Self {
            name: d.name.clone(),
            state: d.state.as_label().to_string(),
            version: d.version,
            is_default: d.is_default,
        }
    }
}

/// Row representing a `dockerComposeFile` Dev Container service in [`RemoteExplorerView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeTargetEntry {
    pub name: String,
    pub folder: PathBuf,
    pub config_file: PathBuf,
    pub service: String,
}

/// Row displaying whether an extension executes in the Local UI or Remote Workspace host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionPlacementBadge {
    pub id: String,
    pub label: String,
    pub version: String,
    pub placement: ExtHostPlacement,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteViewAction {
    /// Run a command by id.
    Command(String),
    Connect(RemoteRequest),
    /// Open `http://localhost:<local port>` in the browser.
    OpenPort(u16),
    /// Stop forwarding the given remote port.
    StopForwarding(u16),
}

type Hits = RwLock<Vec<(Rect, RemoteViewAction)>>;

/// Lays out rows of text from the top and records which of them are links.
struct Rows<'a> {
    scene: &'a mut Scene,
    font: &'a FontMetrics,
    left: f32,
    width: f32,
    y: f32,
    hits: Vec<(Rect, RemoteViewAction)>,
}

impl Rows<'_> {
    /// Draw `text` at `offset` on the current row.
    fn cell(
        &mut self,
        text: &str,
        offset: f32,
        width: f32,
        color: Rgba,
        action: Option<RemoteViewAction>,
    ) {
        let width = width.min((self.width - offset).max(0.0));
        let rect = Rect::from_xywh(self.left + offset, self.y, width, ROW_H);
        let origin = Point::new(rect.min_x(), self.y + 3.0);
        let _ = push_label_glyph_runs(
            self.scene,
            text,
            origin,
            rect,
            self.font,
            self.font.font_size,
            color,
            false,
            false,
            false,
        );
        if let Some(action) = action {
            self.hits.push((rect, action));
        }
    }

    fn next_row(&mut self) {
        self.y += ROW_H;
    }

    /// Draw a canonical 24px uppercase sidebar section header matching other sidebar views.
    fn section(&mut self, title: &str, bounds: Rect, theme: &WorkbenchThemeStyles) {
        let section_h = 24.0;
        let rect = Rect::from_xywh(bounds.min_x(), self.y, bounds.width(), section_h);
        self.scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.chrome.side_section_bg)
                .with_border_edges(
                    theme.chrome.side_section_border,
                    Edges::new(1.0, 0.0, 0.0, 0.0),
                ),
        );
        let text_y = rect.min_y() + ((section_h - self.font.line_height) * 0.5).max(0.0);
        let _ = push_label_glyph_runs(
            self.scene,
            &format!("$(chevron-down) {title}"),
            Point::new(rect.min_x() + 8.0, text_y),
            Rect::from_xywh(
                rect.min_x() + 8.0,
                rect.min_y(),
                (rect.width() - 16.0).max(0.0),
                section_h,
            ),
            self.font,
            (self.font.font_size * 0.82).max(10.0),
            theme.sidebar_header_fg,
            true,
            false,
            false,
        );
        self.y += section_h;
    }
}

fn clicked(hits: &Hits, event: &InputEvent, bounds: Rect) -> Option<RemoteViewAction> {
    let InputEvent::MouseDown(mouse) = event else {
        return None;
    };
    if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
        return None;
    }
    hits.read()
        .iter()
        .find(|(rect, _)| rect.contains(mouse.position))
        .map(|(_, action)| action.clone())
}

#[derive(Default)]
pub struct PortsView {
    /// Whether a remote is connected.
    pub connected: bool,
    pub ports: Vec<ForwardedPort>,
    /// Optional `portsAttributes` label, protocol, and auto-forward status keyed by `remote_port`.
    pub metadata: BTreeMap<u16, PortDisplayMetadata>,
    hits: Hits,
    last_action: Option<RemoteViewAction>,
}

impl PortsView {
    pub fn set_port_metadata(&mut self, remote_port: u16, info: PortDisplayMetadata) {
        self.metadata.insert(remote_port, info);
    }

    pub fn take_last_action(&mut self) -> Option<RemoteViewAction> {
        self.last_action.take()
    }

    /// Links drawn by the last render.
    pub fn link_targets(&self) -> Vec<(Rect, RemoteViewAction)> {
        self.hits.read().clone()
    }
}

impl View for PortsView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }
        scene.push_clip(bounds);
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.panel_bg));
        let fg = theme.editor_foreground;
        let muted = theme.chrome.description_fg;
        let link = theme.chrome.link_fg;
        let mut rows = Rows {
            scene: &mut *scene,
            font,
            left: bounds.min_x() + 12.0,
            width: (bounds.width() - 24.0).max(0.0),
            y: bounds.min_y() + 6.0,
            hits: Vec::new(),
        };
        if !self.connected {
            rows.cell(
                "Connect to a remote to forward its ports.",
                0.0,
                480.0,
                muted,
                None,
            );
        } else {
            rows.cell(
                "$(add) Forward a Port",
                0.0,
                200.0,
                link,
                Some(RemoteViewAction::Command(
                    "remote.tunnel.forwardCommandPalette".to_string(),
                )),
            );
            rows.next_row();
            rows.cell("Port", 0.0, 120.0, muted, None);
            rows.cell("Forwarded Address", 130.0, 210.0, muted, None);
            rows.cell("Origin / Policy", 350.0, 140.0, muted, None);
            for port in &self.ports {
                rows.next_row();
                let meta = self.metadata.get(&port.remote_port);
                let port_label = match meta.and_then(|m| m.label.as_deref()) {
                    Some(lbl) if !lbl.is_empty() => format!("{} ({lbl})", port.remote_port),
                    _ => port.remote_port.to_string(),
                };
                let addr_label = match meta.map(|m| m.protocol.as_str()) {
                    Some("https") => format!("https://localhost:{}", port.local_port),
                    _ => format!("localhost:{}", port.local_port),
                };
                let status_label = match meta {
                    Some(m) => {
                        let origin = if m.auto_forwarded { "auto" } else { "user" };
                        format!("[{origin}: {}]", m.on_auto_forward.as_badge())
                    }
                    None => "[user]".to_string(),
                };
                rows.cell(&port_label, 0.0, 120.0, fg, None);
                rows.cell(&addr_label, 130.0, 210.0, fg, None);
                rows.cell(&status_label, 350.0, 140.0, muted, None);
                rows.cell(
                    "Open in Browser",
                    500.0,
                    120.0,
                    link,
                    Some(RemoteViewAction::OpenPort(port.local_port)),
                );
                rows.cell(
                    "Stop Forwarding",
                    630.0,
                    120.0,
                    link,
                    Some(RemoteViewAction::StopForwarding(port.remote_port)),
                );
            }
        }
        let hits = rows.hits;
        scene.pop_clip();
        *self.hits.write() = hits;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match clicked(&self.hits, event, bounds) {
            Some(action) => {
                self.last_action = Some(action);
                EventResult::Consumed
            }
            None => EventResult::Ignored,
        }
    }
}

#[derive(Default)]
pub struct RemoteExplorerView {
    /// Label of the connected remote.
    pub current: Option<String>,
    /// Installed WSL distributions (`wsl.exe --list --verbose`).
    pub wsl_distros: Vec<WslDistroEntry>,
    /// Why WSL distributions could not be listed.
    pub wsl_error: Option<String>,
    pub ssh_hosts: Vec<String>,
    /// Active interactive SSH authentication / host-key verification prompt, if any.
    pub pending_ssh_prompt: Option<SshAuthPromptView>,
    pub containers: Vec<String>,
    /// Discovered `dockerComposeFile` services for the open workspace folder.
    pub compose_services: Vec<ComposeTargetEntry>,
    /// Local folder of the active or open Dev Container workspace (enables Rebuild links).
    pub active_devcontainer_folder: Option<PathBuf>,
    /// Why running containers could not be listed.
    pub containers_error: Option<String>,
    /// Extension placement badges (`Local UI` vs `Remote`).
    pub extension_badges: Vec<ExtensionPlacementBadge>,
    hits: Hits,
    last_action: Option<RemoteViewAction>,
}

impl RemoteExplorerView {
    pub fn set_wsl_distros(&mut self, distros: &[WslDistro]) {
        self.wsl_distros = distros
            .iter()
            .filter(|d| !d.is_internal())
            .map(WslDistroEntry::from)
            .collect();
        self.wsl_error = None;
    }

    pub fn take_last_action(&mut self) -> Option<RemoteViewAction> {
        self.last_action.take()
    }

    pub fn link_targets(&self) -> Vec<(Rect, RemoteViewAction)> {
        self.hits.read().clone()
    }
}

impl View for RemoteExplorerView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }
        scene.push_clip(bounds);
        scene.push_finite_quad(
            Quad::new(bounds)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.sidebar_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );
        let header_h = 28.0f32.min(bounds.height());
        let title_x = bounds.min_x() + 12.0;
        let title_y = bounds.min_y() + ((header_h - font.line_height) * 0.5).max(0.0);
        let title_w = (bounds.width() - 24.0).max(0.0);
        if title_w > 0.0 && header_h > 0.0 {
            scene.push_finite_text(
                GlyphRun::new(
                    "Remote Explorer".to_string(),
                    Point::new(title_x, title_y),
                    Rect::from_xywh(title_x, title_y, title_w, font.line_height.min(header_h)),
                    theme.sidebar_header_fg,
                    theme.modern.title_size(font.font_size),
                )
                .with_font_metrics(font)
                .with_style(theme.modern.enabled, false, false),
            );
        }

        let fg = theme.editor_foreground;
        let muted = theme.chrome.description_fg;
        let link = theme.chrome.link_fg;
        let width = (bounds.width() - 20.0).max(0.0);
        let mut rows = Rows {
            scene: &mut *scene,
            font,
            left: bounds.min_x() + 12.0,
            width,
            y: bounds.min_y() + header_h,
            hits: Vec::new(),
        };
        if let Some(current) = &self.current {
            rows.cell(
                &format!("$(remote) Connected: {current}"),
                0.0,
                width,
                fg,
                None,
            );
            rows.next_row();
            rows.cell(
                "Close Remote Connection",
                16.0,
                width,
                link,
                Some(RemoteViewAction::Connect(RemoteRequest::Close)),
            );
            rows.next_row();
        }
        if let Some(prompt) = &self.pending_ssh_prompt {
            rows.cell(
                &format!("$(shield) {}", prompt.title),
                0.0,
                width,
                link,
                Some(RemoteViewAction::Command(
                    "remote-ssh.respondAuthPrompt".to_string(),
                )),
            );
            rows.next_row();
            if let Some(fp) = &prompt.fingerprint {
                rows.cell(fp, 16.0, width, muted, None);
                rows.next_row();
            }
        }
        rows.section("WSL TARGETS", bounds, theme);
        for distro in &self.wsl_distros {
            let star = if distro.is_default { "* " } else { "" };
            rows.cell(
                &format!(
                    "$(terminal-linux) {star}{} [WSL{} · {}]",
                    distro.name, distro.version, distro.state
                ),
                12.0,
                width,
                fg,
                Some(RemoteViewAction::Connect(RemoteRequest::ConnectWsl {
                    distro: Some(distro.name.clone()),
                })),
            );
            rows.next_row();
        }
        if let Some(err) = &self.wsl_error {
            rows.cell(err, 12.0, width, muted, None);
            rows.next_row();
        }
        rows.cell(
            "Connect to WSL...",
            12.0,
            width,
            link,
            Some(RemoteViewAction::Command(
                "remote-wsl.connectUsingDistro".to_string(),
            )),
        );
        rows.next_row();
        rows.section("SSH", bounds, theme);
        for host in &self.ssh_hosts {
            rows.cell(
                &format!("$(vm) {host}"),
                12.0,
                width,
                fg,
                Some(RemoteViewAction::Connect(RemoteRequest::ConnectSsh {
                    host: host.clone(),
                })),
            );
            rows.next_row();
        }
        rows.cell(
            "Connect to Host...",
            12.0,
            width,
            link,
            Some(RemoteViewAction::Command(
                "remote-ssh.connectToHost".to_string(),
            )),
        );
        rows.next_row();
        rows.section("DEV CONTAINERS", bounds, theme);
        for compose in &self.compose_services {
            rows.cell(
                &format!("$(layers) {} [compose:{}]", compose.name, compose.service),
                12.0,
                width,
                fg,
                Some(RemoteViewAction::Connect(
                    RemoteRequest::OpenComposeContainer {
                        folder: compose.folder.clone(),
                        config_file: compose.config_file.clone(),
                        service: compose.service.clone(),
                    },
                )),
            );
            rows.next_row();
        }
        for container in &self.containers {
            rows.cell(
                &format!("$(package) {container}"),
                12.0,
                width,
                fg,
                Some(RemoteViewAction::Connect(RemoteRequest::AttachContainer {
                    container: container.clone(),
                })),
            );
            rows.next_row();
        }
        if let Some(folder) = &self.active_devcontainer_folder {
            rows.cell(
                "Rebuild Container",
                12.0,
                width,
                link,
                Some(RemoteViewAction::Connect(RemoteRequest::RebuildContainer {
                    folder: folder.clone(),
                    no_cache: false,
                })),
            );
            rows.next_row();
            rows.cell(
                "Rebuild Without Cache",
                12.0,
                width,
                link,
                Some(RemoteViewAction::Connect(RemoteRequest::RebuildContainer {
                    folder: folder.clone(),
                    no_cache: true,
                })),
            );
            rows.next_row();
        }
        if let Some(error) = &self.containers_error {
            rows.cell(error, 12.0, width, muted, None);
            rows.next_row();
        }
        if !self.extension_badges.is_empty() {
            rows.section("EXTENSIONS (LOCAL / REMOTE)", bounds, theme);
            for ext in &self.extension_badges {
                rows.cell(
                    &format!("{} {} [{}]", ext.label, ext.version, ext.placement.badge()),
                    12.0,
                    width,
                    fg,
                    None,
                );
                rows.next_row();
            }
        }
        rows.section("TUNNELS", bounds, theme);
        rows.cell(
            "Connect to Tunnel...",
            12.0,
            width,
            link,
            Some(RemoteViewAction::Command(
                "workbench.action.remote.connectToTunnel".to_string(),
            )),
        );
        let hits = rows.hits;
        scene.pop_clip();
        *self.hits.write() = hits;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match clicked(&self.hits, event, bounds) {
            Some(action) => {
                self.last_action = Some(action);
                EventResult::Consumed
            }
            None => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::MouseEvent;

    #[test]
    fn test_ports_view_renders_attributes_and_stops_a_forwarded_port_on_click() {
        let mut view = PortsView {
            connected: true,
            ports: vec![ForwardedPort {
                remote_port: 3000,
                local_port: 3001,
            }],
            ..Default::default()
        };
        view.set_port_metadata(
            3000,
            PortDisplayMetadata {
                label: Some("Web UI".into()),
                protocol: "https".into(),
                on_auto_forward: OnAutoForward::OpenBrowserOnce,
                auto_forwarded: true,
                process_name: Some("node".into()),
            },
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 200.0);
        let mut scene = Scene::new();
        view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        assert!(scene.contains_text("3000 (Web UI)"));
        assert!(scene.contains_text("https://localhost:3001"));
        assert!(scene.contains_text("[auto: browser-once]"));
        let (rect, action) = view.link_targets().pop().unwrap();
        assert_eq!(action, RemoteViewAction::StopForwarding(3000));
        let click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(rect.min_x() + 2.0, rect.min_y() + 2.0),
            MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&click, bounds), EventResult::Consumed);
        assert_eq!(view.take_last_action(), Some(action));
    }

    #[test]
    fn test_remote_explorer_lists_wsl_ssh_compose_rebuild_and_extension_badges() {
        let view = RemoteExplorerView {
            wsl_distros: vec![WslDistroEntry {
                name: "Ubuntu-22.04".into(),
                state: "Running".into(),
                version: 2,
                is_default: true,
            }],
            ssh_hosts: vec!["build-box".to_string()],
            compose_services: vec![ComposeTargetEntry {
                name: "Backend".into(),
                folder: PathBuf::from("/proj"),
                config_file: PathBuf::from("/proj/.devcontainer/devcontainer.json"),
                service: "api".into(),
            }],
            containers: vec!["web".to_string()],
            active_devcontainer_folder: Some(PathBuf::from("/proj")),
            extension_badges: vec![
                ExtensionPlacementBadge {
                    id: "dracula.theme".into(),
                    label: "Dracula".into(),
                    version: "2.0.0".into(),
                    placement: ExtHostPlacement::LocalUi,
                },
                ExtensionPlacementBadge {
                    id: "rust-lang.rust-analyzer".into(),
                    label: "rust-analyzer".into(),
                    version: "0.3.0".into(),
                    placement: ExtHostPlacement::RemoteWorkspace,
                },
            ],
            ..Default::default()
        };
        let mut scene = Scene::new();
        view.render(
            Rect::from_xywh(0.0, 0.0, 320.0, 800.0),
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        assert!(scene.contains_text("Ubuntu-22.04"));
        assert!(scene.contains_text("Dracula 2.0.0 [Local UI]"));
        assert!(scene.contains_text("rust-analyzer 0.3.0 [Remote]"));
        let targets: Vec<RemoteViewAction> =
            view.link_targets().into_iter().map(|(_, a)| a).collect();
        assert!(targets.contains(&RemoteViewAction::Connect(RemoteRequest::ConnectWsl {
            distro: Some("Ubuntu-22.04".into()),
        })));
        assert!(targets.contains(&RemoteViewAction::Connect(RemoteRequest::ConnectSsh {
            host: "build-box".to_string(),
        })));
        assert!(targets.contains(&RemoteViewAction::Connect(
            RemoteRequest::AttachContainer {
                container: "web".to_string(),
            }
        )));
        assert!(targets.contains(&RemoteViewAction::Connect(
            RemoteRequest::RebuildContainer {
                folder: PathBuf::from("/proj"),
                no_cache: true,
            }
        )));
    }
}
