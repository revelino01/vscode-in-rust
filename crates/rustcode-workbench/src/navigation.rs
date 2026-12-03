//! Editor history: Go Back / Go Forward, reopen closed editor and recently used editors.

/// Cursor jumps of at most this many lines stay part of the current history entry.
const SAME_PLACE_LINES: usize = 10;
const MAX_ENTRIES: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavLocation {
    pub uri: String,
    /// Zero-based line.
    pub line: usize,
    /// Zero-based UTF-16 column.
    pub column: usize,
}

#[derive(Debug, Clone, Default)]
pub struct NavigationHistory {
    back: Vec<NavLocation>,
    forward: Vec<NavLocation>,
    current: Option<NavLocation>,
    open_uris: Vec<String>,
    closed: Vec<String>,
    recent: Vec<String>,
}

fn push_bounded<T>(stack: &mut Vec<T>, value: T) {
    if stack.len() >= MAX_ENTRIES {
        stack.remove(0);
    }
    stack.push(value);
}

impl NavigationHistory {
    /// Record the active cursor location and the set of open editors after any user action.
    pub fn observe(&mut self, active: Option<NavLocation>, open_uris: &[String]) {
        for uri in &self.open_uris {
            if !open_uris.contains(uri) {
                self.closed.retain(|c| c != uri);
                push_bounded(&mut self.closed, uri.clone());
            }
        }
        self.open_uris = open_uris.to_vec();
        self.closed.retain(|uri| !open_uris.contains(uri));
        self.recent.retain(|uri| open_uris.contains(uri));

        let Some(active) = active else {
            return;
        };
        if self.recent.first() != Some(&active.uri) {
            self.recent.retain(|uri| uri != &active.uri);
            self.recent.insert(0, active.uri.clone());
        }
        match self.current.take() {
            Some(previous)
                if previous.uri != active.uri
                    || previous.line.abs_diff(active.line) > SAME_PLACE_LINES =>
            {
                push_bounded(&mut self.back, previous);
                self.forward.clear();
            }
            _ => {}
        }
        self.current = Some(active);
    }

    /// The location Go Back should move to.
    pub fn go_back(&mut self) -> Option<NavLocation> {
        let target = self.back.pop()?;
        if let Some(current) = self.current.replace(target.clone()) {
            push_bounded(&mut self.forward, current);
        }
        Some(target)
    }

    /// The location Go Forward should move to.
    pub fn go_forward(&mut self) -> Option<NavLocation> {
        let target = self.forward.pop()?;
        if let Some(current) = self.current.replace(target.clone()) {
            push_bounded(&mut self.back, current);
        }
        Some(target)
    }

    /// Most recently closed editor that is still closed.
    pub fn pop_closed(&mut self) -> Option<String> {
        self.closed.pop()
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Open editors, most recently used first.
    pub fn recently_used(&self) -> &[String] {
        &self.recent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(uri: &str, line: usize) -> Option<NavLocation> {
        Some(NavLocation {
            uri: uri.to_string(),
            line,
            column: 0,
        })
    }

    #[test]
    fn test_back_forward_ignores_small_moves() {
        let mut history = NavigationHistory::default();
        let open = vec!["a".to_string(), "b".to_string()];
        history.observe(at("a", 0), &open);
        history.observe(at("a", 3), &open);
        history.observe(at("a", 100), &open);
        history.observe(at("b", 0), &open);
        assert_eq!(history.go_back(), at("a", 100));
        assert_eq!(history.go_back(), at("a", 3));
        assert_eq!(history.go_back(), None);
        assert_eq!(history.go_forward(), at("a", 100));
    }

    #[test]
    fn test_closed_and_recently_used_editors() {
        let mut history = NavigationHistory::default();
        let both = vec!["a".to_string(), "b".to_string()];
        history.observe(at("a", 0), &both);
        history.observe(at("b", 0), &both);
        assert_eq!(history.recently_used(), ["b".to_string(), "a".to_string()]);
        history.observe(at("a", 0), &both[..1]);
        assert_eq!(history.pop_closed(), Some("b".to_string()));
        assert_eq!(history.pop_closed(), None);
    }
}
