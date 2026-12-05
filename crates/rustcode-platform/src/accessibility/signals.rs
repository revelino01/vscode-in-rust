//! Audio Cues / Accessibility Signals (`accessibility.signals.*`).
//!
//! Covers VS Code's full signal catalog (diagnostics, breakpoints, folding, inline suggestions,
//! terminal bell/commands/quick fixes, tasks, diff lines, notebook cells, save/format/clear,
//! chat responses, debug breaks, progress) with per-signal sound and screen-reader announcement
//! configuration, deterministic pure-Rust chime synthesis descriptors, and a [`SignalSink`] trait.

use super::AccessibleLive;
use crate::configuration::ConfigurationService;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::sync::Arc;

/// Canonical VS Code Accessibility Signal identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccessibilitySignal {
    LineHasBreakpoint,
    LineHasError,
    LineHasWarning,
    LineHasFoldedArea,
    LineHasInlineSuggestion,
    TerminalQuickFix,
    TerminalBell,
    TerminalCommandFailed,
    TerminalCommandSucceeded,
    TaskCompleted,
    TaskFailed,
    DiffLineInserted,
    DiffLineDeleted,
    DiffLineModified,
    NotebookCellCompleted,
    NotebookCellFailed,
    NoInlayHints,
    Clear,
    Save,
    Format,
    ChatRequestSent,
    ChatResponseReceived,
    ChatUserActionRequired,
    OnDebugBreak,
    VoiceRecordingStarted,
    VoiceRecordingStopped,
    Progress,
}

impl AccessibilitySignal {
    pub const ALL: &'static [AccessibilitySignal] = &[
        Self::LineHasBreakpoint,
        Self::LineHasError,
        Self::LineHasWarning,
        Self::LineHasFoldedArea,
        Self::LineHasInlineSuggestion,
        Self::TerminalQuickFix,
        Self::TerminalBell,
        Self::TerminalCommandFailed,
        Self::TerminalCommandSucceeded,
        Self::TaskCompleted,
        Self::TaskFailed,
        Self::DiffLineInserted,
        Self::DiffLineDeleted,
        Self::DiffLineModified,
        Self::NotebookCellCompleted,
        Self::NotebookCellFailed,
        Self::NoInlayHints,
        Self::Clear,
        Self::Save,
        Self::Format,
        Self::ChatRequestSent,
        Self::ChatResponseReceived,
        Self::ChatUserActionRequired,
        Self::OnDebugBreak,
        Self::VoiceRecordingStarted,
        Self::VoiceRecordingStopped,
        Self::Progress,
    ];

    /// camelCase slug used under `accessibility.signals.<slug>`.
    pub fn slug(self) -> &'static str {
        match self {
            Self::LineHasBreakpoint => "lineHasBreakpoint",
            Self::LineHasError => "lineHasError",
            Self::LineHasWarning => "lineHasWarning",
            Self::LineHasFoldedArea => "lineHasFoldedArea",
            Self::LineHasInlineSuggestion => "lineHasInlineSuggestion",
            Self::TerminalQuickFix => "terminalQuickFix",
            Self::TerminalBell => "terminalBell",
            Self::TerminalCommandFailed => "terminalCommandFailed",
            Self::TerminalCommandSucceeded => "terminalCommandSucceeded",
            Self::TaskCompleted => "taskCompleted",
            Self::TaskFailed => "taskFailed",
            Self::DiffLineInserted => "diffLineInserted",
            Self::DiffLineDeleted => "diffLineDeleted",
            Self::DiffLineModified => "diffLineModified",
            Self::NotebookCellCompleted => "notebookCellCompleted",
            Self::NotebookCellFailed => "notebookCellFailed",
            Self::NoInlayHints => "noInlayHints",
            Self::Clear => "clear",
            Self::Save => "save",
            Self::Format => "format",
            Self::ChatRequestSent => "chatRequestSent",
            Self::ChatResponseReceived => "chatResponseReceived",
            Self::ChatUserActionRequired => "chatUserActionRequired",
            Self::OnDebugBreak => "onDebugBreak",
            Self::VoiceRecordingStarted => "voiceRecordingStarted",
            Self::VoiceRecordingStopped => "voiceRecordingStopped",
            Self::Progress => "progress",
        }
    }

    /// Parse a signal from its camelCase slug or full `accessibility.signals.*` setting key.
    pub fn from_slug(raw: &str) -> Option<Self> {
        let key = raw
            .trim()
            .strip_prefix("accessibility.signals.")
            .or_else(|| raw.trim().strip_prefix("audioCues."))
            .unwrap_or(raw.trim());
        Self::ALL
            .iter()
            .copied()
            .find(|s| s.slug().eq_ignore_ascii_case(key))
    }

    /// VS Code setting key controlling this signal (`accessibility.signals.<slug>`).
    pub fn settings_key(self) -> String {
        format!("accessibility.signals.{}", self.slug())
    }

    /// Legacy VS Code setting key (`audioCues.<slug>`).
    pub fn legacy_audio_cue_key(self) -> String {
        format!("audioCues.{}", self.slug())
    }

    /// Default screen-reader announcement text when no custom message is supplied.
    pub fn default_announcement_text(self) -> &'static str {
        match self {
            Self::LineHasBreakpoint => "Breakpoint on line",
            Self::LineHasError => "Error on line",
            Self::LineHasWarning => "Warning on line",
            Self::LineHasFoldedArea => "Folded area on line",
            Self::LineHasInlineSuggestion => "Inline suggestion available",
            Self::TerminalQuickFix => "Terminal quick fix available",
            Self::TerminalBell => "Terminal bell",
            Self::TerminalCommandFailed => "Terminal command failed",
            Self::TerminalCommandSucceeded => "Terminal command succeeded",
            Self::TaskCompleted => "Task completed",
            Self::TaskFailed => "Task failed",
            Self::DiffLineInserted => "Inserted line",
            Self::DiffLineDeleted => "Deleted line",
            Self::DiffLineModified => "Modified line",
            Self::NotebookCellCompleted => "Notebook cell completed",
            Self::NotebookCellFailed => "Notebook cell failed",
            Self::NoInlayHints => "No inlay hints on line",
            Self::Clear => "Cleared",
            Self::Save => "File saved",
            Self::Format => "Document formatted",
            Self::ChatRequestSent => "Chat request sent",
            Self::ChatResponseReceived => "Chat response received",
            Self::ChatUserActionRequired => "Chat user action required",
            Self::OnDebugBreak => "Hit breakpoint",
            Self::VoiceRecordingStarted => "Voice recording started",
            Self::VoiceRecordingStopped => "Voice recording stopped",
            Self::Progress => "Operation in progress",
        }
    }

    /// Default politeness level for screen-reader live-region announcements.
    pub fn politeness(self) -> AccessibleLive {
        match self {
            Self::LineHasError
            | Self::TerminalCommandFailed
            | Self::TaskFailed
            | Self::NotebookCellFailed
            | Self::OnDebugBreak
            | Self::ChatUserActionRequired => AccessibleLive::Assertive,
            _ => AccessibleLive::Polite,
        }
    }

    /// Default per-signal sound/announcement config (matches VS Code defaults).
    pub fn default_config(self) -> SignalConfig {
        match self {
            Self::Save | Self::Format => SignalConfig {
                sound: SignalTriggerMode::UserGesture,
                announcement: SignalTriggerMode::Never,
            },
            Self::TerminalBell => SignalConfig {
                sound: SignalTriggerMode::On,
                announcement: SignalTriggerMode::Auto,
            },
            Self::LineHasInlineSuggestion | Self::NoInlayHints | Self::Progress => SignalConfig {
                sound: SignalTriggerMode::Auto,
                announcement: SignalTriggerMode::Off,
            },
            _ => SignalConfig {
                sound: SignalTriggerMode::Auto,
                announcement: SignalTriggerMode::Auto,
            },
        }
    }

    /// Distinct, musical, non-fatiguing pure-tone chime descriptor for this signal.
    pub fn default_tone_descriptor(self) -> ToneDescriptor {
        let single = |hz: f32, ms: u32, waveform: Waveform| ToneDescriptor {
            notes: vec![ToneNote {
                frequency_hz: hz,
                duration_ms: ms,
                delay_ms: 0,
                gain: 0.35,
                waveform,
            }],
            master_gain: 1.0,
        };
        let chord2 = |hz1: f32, hz2: f32, ms: u32, gap: u32, waveform: Waveform| ToneDescriptor {
            notes: vec![
                ToneNote {
                    frequency_hz: hz1,
                    duration_ms: ms,
                    delay_ms: 0,
                    gain: 0.35,
                    waveform,
                },
                ToneNote {
                    frequency_hz: hz2,
                    duration_ms: ms,
                    delay_ms: gap,
                    gain: 0.35,
                    waveform,
                },
            ],
            master_gain: 1.0,
        };

        match self {
            Self::LineHasError => chord2(440.0, 311.1, 75, 55, Waveform::Triangle),
            Self::LineHasWarning => single(523.25, 70, Waveform::Triangle),
            Self::LineHasBreakpoint => single(349.23, 65, Waveform::Sine),
            Self::LineHasFoldedArea => chord2(392.0, 293.66, 55, 40, Waveform::Sine),
            Self::LineHasInlineSuggestion => single(880.0, 45, Waveform::Sine),
            Self::TerminalQuickFix => chord2(587.33, 880.0, 50, 40, Waveform::Sine),
            Self::TerminalBell => single(1046.5, 90, Waveform::Sine),
            Self::TerminalCommandFailed | Self::TaskFailed | Self::NotebookCellFailed => {
                chord2(330.0, 220.0, 95, 70, Waveform::Triangle)
            }
            Self::TerminalCommandSucceeded | Self::TaskCompleted | Self::NotebookCellCompleted => {
                chord2(523.25, 783.99, 75, 55, Waveform::Sine)
            }
            Self::DiffLineInserted => single(659.25, 55, Waveform::Sine),
            Self::DiffLineDeleted => single(277.18, 55, Waveform::Triangle),
            Self::DiffLineModified => single(493.88, 55, Waveform::Sine),
            Self::NoInlayHints => single(246.94, 40, Waveform::Sine),
            Self::Clear => chord2(659.25, 440.0, 45, 35, Waveform::Sine),
            Self::Save => single(740.0, 45, Waveform::Sine),
            Self::Format => chord2(587.33, 783.99, 45, 35, Waveform::Sine),
            Self::ChatRequestSent => single(554.37, 50, Waveform::Sine),
            Self::ChatResponseReceived => chord2(554.37, 830.61, 65, 50, Waveform::Sine),
            Self::ChatUserActionRequired => chord2(698.46, 932.33, 80, 65, Waveform::Triangle),
            Self::OnDebugBreak => chord2(440.0, 659.25, 85, 60, Waveform::Square),
            Self::VoiceRecordingStarted => chord2(440.0, 880.0, 50, 35, Waveform::Sine),
            Self::VoiceRecordingStopped => chord2(880.0, 440.0, 50, 35, Waveform::Sine),
            Self::Progress => single(622.25, 35, Waveform::Sine),
        }
    }
}

/// Per-channel trigger mode (`accessibility.signals.<signal>.{sound,announcement}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SignalTriggerMode {
    /// Active only when a screen reader is attached/enabled.
    #[default]
    Auto,
    /// Always emit.
    On,
    /// Never emit.
    Off,
    /// Emit only when initiated by an explicit user gesture (e.g. manual save/format).
    UserGesture,
    /// Alias for `On` used by VS Code `save`/`format` signals.
    Always,
    /// Alias for `Off` used by VS Code `save`/`format` signals.
    Never,
}

impl SignalTriggerMode {
    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "on" => Self::On,
            "off" => Self::Off,
            "always" => Self::Always,
            "never" => Self::Never,
            "usergesture" | "user-gesture" | "user_gesture" => Self::UserGesture,
            _ => Self::Auto,
        }
    }

    pub fn should_fire(self, screen_reader_active: bool, is_user_gesture: bool) -> bool {
        match self {
            Self::On | Self::Always => true,
            Self::Off | Self::Never => false,
            Self::Auto => screen_reader_active,
            Self::UserGesture => is_user_gesture,
        }
    }
}

/// Sound and announcement activation configuration for a single signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalConfig {
    #[serde(default)]
    pub sound: SignalTriggerMode,
    #[serde(default)]
    pub announcement: SignalTriggerMode,
}

/// Waveform shape for synthesized audio cue chimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Waveform {
    Sine,
    Triangle,
    Square,
}

/// Single note within a [`ToneDescriptor`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToneNote {
    pub frequency_hz: f32,
    pub duration_ms: u32,
    pub delay_ms: u32,
    pub gain: f32,
    pub waveform: Waveform,
}

/// Pure-data descriptor of an audio cue chime that an OS audio backend can play or render.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToneDescriptor {
    pub notes: Vec<ToneNote>,
    pub master_gain: f32,
}

impl ToneDescriptor {
    pub fn scaled_by_volume(&self, volume_percent: u8) -> Self {
        let scale = (volume_percent.min(100) as f32) / 100.0;
        Self {
            notes: self.notes.clone(),
            master_gain: (self.master_gain * scale).clamp(0.0, 1.0),
        }
    }

    /// Total duration of the tone in milliseconds.
    pub fn total_duration_ms(&self) -> u32 {
        self.notes
            .iter()
            .map(|n| n.delay_ms.saturating_add(n.duration_ms))
            .max()
            .unwrap_or(0)
    }
}

/// Synthesize a mono `f32` PCM buffer (`-1.0..=1.0`) for `tone` at `sample_rate_hz`, applying
/// a smooth linear fade-in/fade-out envelope per note to eliminate audio clicks.
pub fn synthesize_pcm_mono_f32(tone: &ToneDescriptor, sample_rate_hz: u32) -> Vec<f32> {
    if sample_rate_hz == 0 || tone.notes.is_empty() || tone.master_gain <= 0.0 {
        return Vec::new();
    }
    let total_ms = tone.total_duration_ms();
    let total_samples = ((u64::from(total_ms) * u64::from(sample_rate_hz)) / 1000) as usize;
    let mut buf = vec![0.0f32; total_samples];
    let sr = sample_rate_hz as f32;

    for note in &tone.notes {
        if note.duration_ms == 0 || note.frequency_hz <= 0.0 || note.gain <= 0.0 {
            continue;
        }
        let start = ((u64::from(note.delay_ms) * u64::from(sample_rate_hz)) / 1000) as usize;
        let len = ((u64::from(note.duration_ms) * u64::from(sample_rate_hz)) / 1000) as usize;
        let fade = (len / 10).clamp(1, 256);
        for i in 0..len {
            let idx = start + i;
            if idx >= buf.len() {
                break;
            }
            let phase = (i as f32 * note.frequency_hz / sr).fract();
            let raw = match note.waveform {
                Waveform::Sine => (phase * TAU).sin(),
                Waveform::Triangle => 1.0 - 4.0 * (phase - 0.5).abs(),
                Waveform::Square => {
                    if phase < 0.5 {
                        0.6
                    } else {
                        -0.6
                    }
                }
            };
            let env = if i < fade {
                i as f32 / fade as f32
            } else if i + fade >= len {
                (len - i) as f32 / fade as f32
            } else {
                1.0
            };
            buf[idx] = (buf[idx] + raw * note.gain * tone.master_gain * env).clamp(-1.0, 1.0);
        }
    }
    buf
}

/// Global + per-signal configuration loaded from `accessibility.signalOptions.*` and
/// `accessibility.signals.*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilitySignalsConfig {
    /// Master volume in range `0..=100` (`accessibility.signalOptions.volume`, default `70`).
    pub volume: u8,
    /// Per-signal configuration overrides.
    pub signals: BTreeMap<AccessibilitySignal, SignalConfig>,
}

impl Default for AccessibilitySignalsConfig {
    fn default() -> Self {
        Self {
            volume: 70,
            signals: BTreeMap::new(),
        }
    }
}

impl AccessibilitySignalsConfig {
    pub fn config_for(&self, signal: AccessibilitySignal) -> SignalConfig {
        self.signals
            .get(&signal)
            .copied()
            .unwrap_or_else(|| signal.default_config())
    }

    pub fn set_signal_config(&mut self, signal: AccessibilitySignal, config: SignalConfig) {
        self.signals.insert(signal, config);
    }

    /// Populate volume and per-signal overrides from a [`ConfigurationService`].
    pub fn from_config(config: &ConfigurationService) -> Self {
        let mut out = Self::default();
        if let Some(vol) = config
            .get::<u64>("accessibility.signalOptions.volume")
            .or_else(|| config.get::<u64>("audioCues.volume"))
        {
            out.volume = vol.min(100) as u8;
        }
        for &sig in AccessibilitySignal::ALL {
            let mut sc = sig.default_config();
            let mut modified = false;
            if let Some(legacy) = config.get::<String>(&sig.legacy_audio_cue_key()) {
                sc.sound = SignalTriggerMode::from_config_str(&legacy);
                modified = true;
            }
            if let Some(obj) = config.get::<serde_json::Value>(&sig.settings_key()) {
                if let Some(sound) = obj.get("sound").and_then(serde_json::Value::as_str) {
                    sc.sound = SignalTriggerMode::from_config_str(sound);
                    modified = true;
                }
                if let Some(ann) = obj.get("announcement").and_then(serde_json::Value::as_str) {
                    sc.announcement = SignalTriggerMode::from_config_str(ann);
                    modified = true;
                }
            }
            if let Some(sound) = config.get::<String>(&format!("{}.sound", sig.settings_key())) {
                sc.sound = SignalTriggerMode::from_config_str(&sound);
                modified = true;
            }
            if let Some(ann) =
                config.get::<String>(&format!("{}.announcement", sig.settings_key()))
            {
                sc.announcement = SignalTriggerMode::from_config_str(&ann);
                modified = true;
            }
            if modified {
                out.signals.insert(sig, sc);
            }
        }
        out
    }
}

/// Concrete emitted signal delivered to a [`SignalSink`].
#[derive(Debug, Clone, PartialEq)]
pub struct SignalEvent {
    pub signal: AccessibilitySignal,
    pub play_sound: bool,
    pub tone: Option<ToneDescriptor>,
    pub announcement: Option<String>,
    pub politeness: AccessibleLive,
    pub user_gesture: bool,
}

/// Output sink receiving resolved audio cue tones and screen-reader announcements.
pub trait SignalSink: Send + Sync {
    fn emit(&self, event: &SignalEvent);
}

/// Thread-safe recording [`SignalSink`] for headless execution and unit tests.
#[derive(Debug, Default, Clone)]
pub struct RecordingSignalSink {
    events: Arc<Mutex<Vec<SignalEvent>>>,
}

impl RecordingSignalSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<SignalEvent> {
        self.events.lock().clone()
    }

    pub fn take_events(&self) -> Vec<SignalEvent> {
        std::mem::take(&mut *self.events.lock())
    }

    pub fn clear(&self) {
        self.events.lock().clear();
    }
}

impl SignalSink for RecordingSignalSink {
    fn emit(&self, event: &SignalEvent) {
        self.events.lock().push(event.clone());
    }
}

/// Resolves and dispatches [`AccessibilitySignal`]s to a registered [`SignalSink`].
pub struct AccessibilitySignalService {
    config: AccessibilitySignalsConfig,
    sink: Arc<dyn SignalSink>,
}

impl AccessibilitySignalService {
    pub fn new(sink: Arc<dyn SignalSink>) -> Self {
        Self {
            config: AccessibilitySignalsConfig::default(),
            sink,
        }
    }

    pub fn with_config(mut self, config: AccessibilitySignalsConfig) -> Self {
        self.config = config;
        self
    }

    pub fn config(&self) -> &AccessibilitySignalsConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut AccessibilitySignalsConfig {
        &mut self.config
    }

    pub fn sync_from_config(&mut self, config: &ConfigurationService) {
        self.config = AccessibilitySignalsConfig::from_config(config);
    }

    /// Evaluate and emit `signal` if either its sound or announcement is active.
    /// Returns `Some(SignalEvent)` when emitted, or `None` when suppressed.
    pub fn play_signal(
        &self,
        signal: AccessibilitySignal,
        screen_reader_active: bool,
        user_gesture: bool,
        custom_announcement: Option<&str>,
    ) -> Option<SignalEvent> {
        let sc = self.config.config_for(signal);
        let play_sound = self.config.volume > 0
            && sc.sound.should_fire(screen_reader_active, user_gesture);
        let should_announce = sc
            .announcement
            .should_fire(screen_reader_active, user_gesture);
        if !play_sound && !should_announce {
            return None;
        }
        let tone = play_sound.then(|| {
            signal
                .default_tone_descriptor()
                .scaled_by_volume(self.config.volume)
        });
        let announcement = should_announce.then(|| {
            custom_announcement
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| signal.default_announcement_text())
                .to_string()
        });
        let event = SignalEvent {
            signal,
            play_sound,
            tone,
            announcement,
            politeness: signal.politeness(),
            user_gesture,
        };
        self.sink.emit(&event);
        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_signals_have_unique_slugs_announcements_and_tones() {
        let mut slugs = std::collections::HashSet::new();
        for &sig in AccessibilitySignal::ALL {
            assert!(slugs.insert(sig.slug()), "duplicate slug {}", sig.slug());
            assert_eq!(AccessibilitySignal::from_slug(sig.slug()), Some(sig));
            assert_eq!(
                AccessibilitySignal::from_slug(&sig.settings_key()),
                Some(sig)
            );
            assert!(!sig.default_announcement_text().is_empty());
            let tone = sig.default_tone_descriptor();
            assert!(!tone.notes.is_empty());
            assert!(tone.total_duration_ms() > 0);
        }
    }

    #[test]
    fn test_signal_service_gating_volume_and_pcm_synthesis() {
        let sink = Arc::new(RecordingSignalSink::new());
        let mut svc = AccessibilitySignalService::new(sink.clone());

        // Auto mode stays quiet when no screen reader is active.
        assert!(svc
            .play_signal(AccessibilitySignal::LineHasError, false, false, None)
            .is_none());

        // Fires both sound & assertive announcement when screen reader is active.
        let ev = svc
            .play_signal(
                AccessibilitySignal::LineHasError,
                true,
                false,
                Some("Expected semicolon"),
            )
            .unwrap();
        assert!(ev.play_sound);
        assert_eq!(ev.announcement.as_deref(), Some("Expected semicolon"));
        assert_eq!(ev.politeness, AccessibleLive::Assertive);
        let pcm = synthesize_pcm_mono_f32(ev.tone.as_ref().unwrap(), 16_000);
        assert!(!pcm.is_empty());
        assert!(pcm.iter().all(|s| s.is_finite() && (-1.0..=1.0).contains(s)));

        // Save defaults to userGesture sound only.
        assert!(svc
            .play_signal(AccessibilitySignal::Save, true, false, None)
            .is_none());
        let save_ev = svc
            .play_signal(AccessibilitySignal::Save, false, true, None)
            .unwrap();
        assert!(save_ev.play_sound);
        assert!(save_ev.announcement.is_none());

        // Terminal bell is `On` even without screen reader.
        let bell = svc
            .play_signal(AccessibilitySignal::TerminalBell, false, false, None)
            .unwrap();
        assert!(bell.play_sound);
        assert!(bell.announcement.is_none());

        // Volume 0 mutes sound but still emits announcement when configured.
        svc.config_mut().volume = 0;
        let muted = svc
            .play_signal(AccessibilitySignal::TaskFailed, true, false, None)
            .unwrap();
        assert!(!muted.play_sound);
        assert!(muted.tone.is_none());
        assert_eq!(muted.announcement.as_deref(), Some("Task failed"));
        assert_eq!(sink.events().len(), 4);
    }

    #[test]
    fn test_signals_load_from_configuration_service() {
        let cfg = ConfigurationService::new();
        cfg.load_user_settings(
            r#"{
                "accessibility.signalOptions.volume": 45,
                "accessibility.signals.lineHasWarning": { "sound": "on", "announcement": "off" },
                "audioCues.diffLineInserted": "on"
            }"#,
        )
        .unwrap();
        let loaded = AccessibilitySignalsConfig::from_config(&cfg);
        assert_eq!(loaded.volume, 45);
        assert_eq!(
            loaded.config_for(AccessibilitySignal::LineHasWarning),
            SignalConfig {
                sound: SignalTriggerMode::On,
                announcement: SignalTriggerMode::Off,
            }
        );
        assert_eq!(
            loaded.config_for(AccessibilitySignal::DiffLineInserted).sound,
            SignalTriggerMode::On
        );
    }
}
