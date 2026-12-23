//! Overlay scrollbar visibility shared by every scrollable view.
//!
//! VS Code's scrollable elements (`scrollbar.vertical: "auto"`) show their slider only when the
//! content overflows, while the pointer is over the view or just after it scrolled (wheel, drag
//! or keyboard), and fade it out afterwards: straight away when the pointer leaves, or after a
//! 500 ms pause following a scroll, over an 800 ms fade.
//!
//! [`ScrollbarFade`] holds that state for one scrollable view. Views that keep their own state
//! (the code editor) embed one; every other view draws its slider through
//! [`WorkbenchThemeStyles::push_scrollbar`](super::WorkbenchThemeStyles::push_scrollbar), which
//! looks its viewport up in a per-thread registry fed with the pointer position by the window
//! ([`scrollbar_pointer_moved`]).

use std::cell::RefCell;

use parking_lot::Mutex;
use std::time::{Duration, Instant};

use super::geometry::{Point, Rect};

/// How long a slider takes to fade out (VS Code's `.fade` transition: `opacity 800ms linear`).
pub const SCROLLBAR_FADE: Duration = Duration::from_millis(800);
/// How long a slider stays after a scroll before it starts to fade (VS Code's `HIDE_TIMEOUT`).
pub const SCROLLBAR_HIDE_DELAY: Duration = Duration::from_millis(500);

/// Slider visibility of one scrollable view. Methods take `&self` so views can update it while
/// drawing.
#[derive(Debug, Default)]
pub struct ScrollbarFade {
    state: Mutex<FadeState>,
}

#[derive(Debug, Default, Clone, Copy)]
struct FadeState {
    hovered: bool,
    /// When the fade starts (may lie in the future while a scroll keeps the slider shown).
    fade_from: Option<Instant>,
    /// Last scroll offsets seen, to notice scrolling from any source.
    last_scroll: Option<(f32, f32)>,
}

impl ScrollbarFade {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the pointer is over the view.
    pub fn is_hovered(&self) -> bool {
        self.state.lock().hovered
    }

    /// The pointer entered or left the view. Returns `true` on a change.
    pub fn set_hovered(&self, hovered: bool, now: Instant) -> bool {
        let mut st = self.state.lock();
        if st.hovered == hovered {
            return false;
        }
        st.hovered = hovered;
        if !hovered {
            // Fade straight away, unless a recent scroll still holds the slider.
            st.fade_from = Some(st.fade_from.map_or(now, |f| f.max(now)));
        }
        true
    }

    /// Show the slider now and start fading it after [`SCROLLBAR_HIDE_DELAY`].
    pub fn reveal(&self, now: Instant) {
        self.state.lock().fade_from = Some(now + SCROLLBAR_HIDE_DELAY);
    }

    /// Record the current scroll offsets; a change reveals the slider. Returns `true` on a change.
    pub fn note_scroll(&self, top: f32, left: f32, now: Instant) -> bool {
        let mut st = self.state.lock();
        let current = (top, left);
        let changed = st.last_scroll.is_some_and(|p| p != current);
        st.last_scroll = Some(current);
        if changed {
            st.fade_from = Some(now + SCROLLBAR_HIDE_DELAY);
        }
        changed
    }

    /// Slider opacity: 1 while hovered or just scrolled, then fading to 0.
    pub fn opacity(&self, now: Instant) -> f32 {
        let st = *self.state.lock();
        if st.hovered {
            return 1.0;
        }
        match st.fade_from {
            Some(from) if now < from => 1.0,
            Some(from) => {
                let t = now.duration_since(from).as_secs_f32() / SCROLLBAR_FADE.as_secs_f32();
                (1.0 - t).clamp(0.0, 1.0)
            }
            None => 0.0,
        }
    }

    /// `true` until a shown slider has faded out (the window keeps repainting meanwhile).
    pub fn is_animating(&self, now: Instant) -> bool {
        let st = *self.state.lock();
        !st.hovered && st.fade_from.is_some_and(|from| now < from + SCROLLBAR_FADE)
    }
}

/// Regions not drawn for this long are forgotten.
const REGION_TTL: Duration = Duration::from_secs(10);

struct Region {
    rect: Rect,
    overflows: bool,
    seen: Instant,
    fade: ScrollbarFade,
}

#[derive(Default)]
struct Registry {
    pointer: Option<Point>,
    regions: Vec<Region>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

fn same_rect(a: Rect, b: Rect) -> bool {
    (a.min_x() - b.min_x()).abs() < 0.5
        && (a.min_y() - b.min_y()).abs() < 0.5
        && (a.width() - b.width()).abs() < 0.5
        && (a.height() - b.height()).abs() < 0.5
}

/// Tell the shared scrollbars where the pointer is (`None`: it left the window). Returns `true`
/// when a slider appears or starts to fade, so the window repaints.
pub fn scrollbar_pointer_moved(pos: Option<Point>) -> bool {
    scrollbar_pointer_moved_at(pos, Instant::now())
}

/// [`scrollbar_pointer_moved`] at a given time.
pub fn scrollbar_pointer_moved_at(pos: Option<Point>, now: Instant) -> bool {
    REGISTRY.with(|reg| {
        let mut reg = reg.borrow_mut();
        reg.pointer = pos;
        let mut changed = false;
        for region in &reg.regions {
            let inside = pos.is_some_and(|p| region.rect.contains(p));
            changed |= region.fade.set_hovered(inside, now) && region.overflows;
        }
        changed
    })
}

/// The pointer position last given to [`scrollbar_pointer_moved`].
pub fn scrollbar_pointer() -> Option<Point> {
    REGISTRY.with(|reg| reg.borrow().pointer)
}

/// Opacity of the slider of the scrollable `viewport` this frame, given whether its content
/// overflows and its scroll offsets. Called while drawing; a viewport seen for the first time
/// starts hidden unless the pointer is over it.
pub fn scrollbar_opacity(viewport: Rect, overflows: bool, scroll: (f32, f32), now: Instant) -> f32 {
    REGISTRY.with(|reg| {
        let mut reg = reg.borrow_mut();
        let pointer = reg.pointer;
        let index = match reg.regions.iter().position(|r| same_rect(r.rect, viewport)) {
            Some(index) => index,
            None => {
                reg.regions
                    .retain(|r| now.saturating_duration_since(r.seen) < REGION_TTL);
                let fade = ScrollbarFade::new();
                fade.set_hovered(pointer.is_some_and(|p| viewport.contains(p)), now);
                reg.regions.push(Region {
                    rect: viewport,
                    overflows,
                    seen: now,
                    fade,
                });
                reg.regions.len() - 1
            }
        };
        let region = &mut reg.regions[index];
        region.overflows = overflows;
        region.seen = now;
        region.fade.note_scroll(scroll.0, scroll.1, now);
        if overflows {
            region.fade.opacity(now)
        } else {
            0.0
        }
    })
}

/// `true` while any shared slider is still fading out.
pub fn scrollbars_animating(now: Instant) -> bool {
    REGISTRY.with(|reg| {
        reg.borrow()
            .regions
            .iter()
            .any(|r| r.overflows && r.fade.is_animating(now))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_shows_while_hovered_and_fades_after_leaving() {
        let t0 = Instant::now();
        let fade = ScrollbarFade::new();
        assert_eq!(fade.opacity(t0), 0.0);
        assert!(fade.set_hovered(true, t0));
        assert_eq!(fade.opacity(t0 + Duration::from_secs(5)), 1.0);
        assert!(!fade.is_animating(t0));
        assert!(fade.set_hovered(false, t0));
        assert!(fade.is_animating(t0));
        let half = fade.opacity(t0 + SCROLLBAR_FADE / 2);
        assert!((half - 0.5).abs() < 0.01, "{half}");
        assert_eq!(fade.opacity(t0 + SCROLLBAR_FADE), 0.0);
        assert!(!fade.is_animating(t0 + SCROLLBAR_FADE));
    }

    #[test]
    fn scrolling_reveals_then_fades_after_a_pause() {
        let t0 = Instant::now();
        let fade = ScrollbarFade::new();
        assert!(!fade.note_scroll(0.0, 0.0, t0), "the first offsets are only recorded");
        assert_eq!(fade.opacity(t0), 0.0);
        assert!(fade.note_scroll(40.0, 0.0, t0));
        assert_eq!(fade.opacity(t0 + SCROLLBAR_HIDE_DELAY), 1.0);
        assert!(fade.is_animating(t0));
        assert_eq!(fade.opacity(t0 + SCROLLBAR_HIDE_DELAY + SCROLLBAR_FADE), 0.0);
    }

    /// Hand-test note P3: list and tree sliders (drawn by `push_scrollbar`) show only while the
    /// pointer is over an overflowing view.
    #[test]
    fn shared_list_scrollbar_shows_on_hover_only_when_overflowing() {
        use crate::render::{Scene, WorkbenchThemeStyles};
        let theme = WorkbenchThemeStyles::dark_default();
        let list = Rect::from_xywh(0.0, 100.0, 250.0, 400.0);
        let sliders = |content_h: f32| {
            let mut scene = Scene::new();
            theme.push_scrollbar(&mut scene, list, content_h, 0.0);
            scene.quads().len()
        };
        scrollbar_pointer_moved(None);
        assert_eq!(sliders(2000.0), 0, "hidden while the pointer is elsewhere");
        assert!(scrollbar_pointer_moved(Some(Point::new(40.0, 300.0))));
        assert_eq!(sliders(2000.0), 1, "shown while hovered");
        assert_eq!(sliders(300.0), 0, "no slider when the content fits");
        assert_eq!(sliders(2000.0), 1);
        scrollbar_pointer_moved(Some(Point::new(600.0, 300.0)));
        assert!(scrollbars_animating(Instant::now()), "fades out after the pointer leaves");
    }

    #[test]
    fn registry_tracks_pointer_and_scrolling_per_viewport() {
        let t0 = Instant::now();
        let list = Rect::from_xywh(0.0, 0.0, 200.0, 300.0);
        let other = Rect::from_xywh(300.0, 0.0, 200.0, 300.0);
        scrollbar_pointer_moved_at(None, t0);
        assert_eq!(scrollbar_opacity(list, true, (0.0, 0.0), t0), 0.0);
        assert_eq!(scrollbar_opacity(other, true, (0.0, 0.0), t0), 0.0);

        assert!(scrollbar_pointer_moved_at(Some(Point::new(10.0, 10.0)), t0));
        assert_eq!(scrollbar_opacity(list, true, (0.0, 0.0), t0), 1.0);
        assert_eq!(scrollbar_opacity(other, true, (0.0, 0.0), t0), 0.0);
        assert_eq!(
            scrollbar_opacity(list, false, (0.0, 0.0), t0),
            0.0,
            "no slider when nothing overflows"
        );
        scrollbar_opacity(list, true, (0.0, 0.0), t0);

        assert!(scrollbar_pointer_moved_at(None, t0));
        assert!(scrollbars_animating(t0));
        assert_eq!(scrollbar_opacity(list, true, (0.0, 0.0), t0 + SCROLLBAR_FADE), 0.0);
        assert!(!scrollbars_animating(t0 + SCROLLBAR_FADE));

        // Keyboard scrolling with the pointer elsewhere still shows the slider for a moment.
        let t1 = t0 + Duration::from_secs(2);
        assert_eq!(scrollbar_opacity(other, true, (60.0, 0.0), t1), 1.0);
        assert!(scrollbars_animating(t1));
        assert_eq!(
            scrollbar_opacity(other, true, (60.0, 0.0), t1 + SCROLLBAR_HIDE_DELAY + SCROLLBAR_FADE),
            0.0
        );
    }
}
