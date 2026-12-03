//! The Ports panel and the Remote Explorer side bar view.

use super::RemoteRequest;
use parking_lot::RwLock;
use rustcode_platform::render::{
    push_label_glyph_runs, EventResult, FontMetrics, InputEvent, MouseButton, Point, Quad, Rect,
    Rgba, Scene, View, WorkbenchThemeStyles,
};

const ROW_H: f32 = 22.0;

/// A port of the remote host that is reachable on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardedPort {
    pub remote_port: u16,
    pub local_port: u16,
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
    hits: Hits,
    last_action: Option<RemoteViewAction>,
}

impl PortsView {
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
            rows.cell("Connect to a remote to forward its ports.", 0.0, 480.0, muted, None);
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
            rows.cell("Port", 0.0, 90.0, muted, None);
            rows.cell("Forwarded Address", 100.0, 220.0, muted, None);
            for port in &self.ports {
                rows.next_row();
                rows.cell(&port.remote_port.to_string(), 0.0, 90.0, fg, None);
                rows.cell(&format!("localhost:{}", port.local_port), 100.0, 220.0, fg, None);
                rows.cell(
                    "Open in Browser",
                    330.0,
                    130.0,
                    link,
                    Some(RemoteViewAction::OpenPort(port.local_port)),
                );
                rows.cell(
                    "Stop Forwarding",
                    470.0,
                    130.0,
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
    pub ssh_hosts: Vec<String>,
    pub containers: Vec<String>,
    /// Why running containers could not be listed.
    pub containers_error: Option<String>,
    hits: Hits,
    last_action: Option<RemoteViewAction>,
}

impl RemoteExplorerView {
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
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.sidebar_bg));
        let fg = theme.editor_foreground;
        let muted = theme.chrome.description_fg;
        let link = theme.chrome.link_fg;
        let width = (bounds.width() - 20.0).max(0.0);
        let mut rows = Rows {
            scene: &mut *scene,
            font,
            left: bounds.min_x() + 12.0,
            width,
            y: bounds.min_y() + 6.0,
            hits: Vec::new(),
        };
        rows.cell("REMOTE EXPLORER", 0.0, width, theme.sidebar_header_fg, None);
        if let Some(current) = &self.current {
            rows.next_row();
            rows.cell(&format!("$(remote) Connected: {current}"), 0.0, width, fg, None);
            rows.next_row();
            rows.cell(
                "Close Remote Connection",
                16.0,
                width,
                link,
                Some(RemoteViewAction::Connect(RemoteRequest::Close)),
            );
        }
        rows.next_row();
        rows.cell("SSH", 0.0, width, muted, None);
        for host in &self.ssh_hosts {
            rows.next_row();
            rows.cell(
                &format!("$(vm) {host}"),
                16.0,
                width,
                fg,
                Some(RemoteViewAction::Connect(RemoteRequest::ConnectSsh {
                    host: host.clone(),
                })),
            );
        }
        rows.next_row();
        rows.cell(
            "Connect to Host...",
            16.0,
            width,
            link,
            Some(RemoteViewAction::Command("remote-ssh.connectToHost".to_string())),
        );
        rows.next_row();
        rows.cell("DEV CONTAINERS", 0.0, width, muted, None);
        for container in &self.containers {
            rows.next_row();
            rows.cell(
                &format!("$(package) {container}"),
                16.0,
                width,
                fg,
                Some(RemoteViewAction::Connect(RemoteRequest::AttachContainer {
                    container: container.clone(),
                })),
            );
        }
        if let Some(error) = &self.containers_error {
            rows.next_row();
            rows.cell(error, 16.0, width, muted, None);
        }
        rows.next_row();
        rows.cell("TUNNELS", 0.0, width, muted, None);
        rows.next_row();
        rows.cell(
            "Connect to Tunnel...",
            16.0,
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
    fn test_ports_view_stops_a_forwarded_port_on_click() {
        let mut view = PortsView {
            connected: true,
            ports: vec![ForwardedPort {
                remote_port: 3000,
                local_port: 3001,
            }],
            ..Default::default()
        };
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 200.0);
        let mut scene = Scene::new();
        view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        assert!(scene.contains_text("localhost:3001"));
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
    fn test_remote_explorer_lists_hosts_and_containers() {
        let view = RemoteExplorerView {
            ssh_hosts: vec!["build-box".to_string()],
            containers: vec!["web".to_string()],
            ..Default::default()
        };
        let mut scene = Scene::new();
        view.render(
            Rect::from_xywh(0.0, 0.0, 280.0, 600.0),
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        let targets: Vec<RemoteViewAction> =
            view.link_targets().into_iter().map(|(_, a)| a).collect();
        assert!(targets.contains(&RemoteViewAction::Connect(RemoteRequest::ConnectSsh {
            host: "build-box".to_string(),
        })));
        assert!(targets.contains(&RemoteViewAction::Connect(
            RemoteRequest::AttachContainer {
                container: "web".to_string(),
            }
        )));
    }
}
