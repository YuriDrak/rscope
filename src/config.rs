//! Settings and presets (TOML).
//!
//! `Config` = `AudioConfig` (machine specific: devices, rates) + `ViewConfig`
//! (layout, look and per-scope settings). A preset is a `ViewConfig` saved
//! under `~/.config/rscope/presets/<name>.toml`, so presets can be shared
//! between machines without dragging device names along.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::dsp::{Coupling, Edge, Interp, TriggerMode};

pub const MAX_SCOPES: usize = 8;
/// Upper bound on traces in one scope (overlay of up to 8 channels).
pub const MAX_TRACES: usize = 8;

// ---------------------------------------------------------------------------
// Colour stored as "#rrggbbaa" in TOML
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba(pub [u8; 4]);

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self([r, g, b, 255])
    }
    pub fn to_hex(self) -> String {
        let [r, g, b, a] = self.0;
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
    pub fn from_hex(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches('#');
        let p = |i: usize| u8::from_str_radix(s.get(i..i + 2)?, 16).ok();
        match s.len() {
            6 => Some(Self([p(0)?, p(2)?, p(4)?, 255])),
            8 => Some(Self([p(0)?, p(2)?, p(4)?, p(6)?])),
            _ => None,
        }
    }
}

impl Serialize for Rgba {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Rgba::from_hex(&s).ok_or_else(|| serde::de::Error::custom(format!("bad colour {s:?}")))
    }
}

// ---------------------------------------------------------------------------
// Scope settings
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Mode {
    /// Amplitude over time.
    #[default]
    YT,
    /// Lissajous: first source channel on X, second on Y.
    XY,
    /// Several channels on the same time axis.
    Overlay,
}

/// Where a scope takes its signal from. Channels are 0-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Channel(u16),
    /// Stereo pair: two traces in Y-T, X/Y in XY mode.
    Pair(u16, u16),
    /// Average of the channels in the bit mask (bit n = channel n).
    Mix(u64),
}

impl Default for Source {
    fn default() -> Self {
        Source::Channel(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DrawStyle {
    #[default]
    Lines,
    Dots,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TriggerConfig {
    pub mode: TriggerMode,
    pub edge: Edge,
    /// Level in full-scale units (after coupling, before gain).
    pub level: f32,
    pub hysteresis: f32,
    pub holdoff_ms: f32,
    /// Horizontal trigger position, 0 = left edge, 1 = right edge.
    pub position: f32,
    /// Which trace of the scope (0-based) drives the trigger.
    pub trace: u8,
}

impl Default for TriggerConfig {
    fn default() -> Self {
        Self {
            mode: TriggerMode::Auto,
            edge: Edge::Rising,
            level: 0.0,
            hysteresis: 0.01,
            holdoff_ms: 0.0,
            position: 0.5,
            trace: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScopeConfig {
    pub name: String,
    pub mode: Mode,
    pub source: Source,
    /// Channels shown in overlay mode (bit n = channel n).
    pub overlay_mask: u64,
    /// Seconds per horizontal division (10 divisions).
    pub time_per_div: f32,
    /// Full-scale units per vertical division (8 divisions).
    pub units_per_div: f32,
    /// Vertical offset in divisions.
    pub offset_div: f32,
    pub coupling: Coupling,
    pub ac_cutoff_hz: f32,
    pub trigger: TriggerConfig,
    pub style: DrawStyle,
    pub interp: Interp,
    /// Colours of the first and second trace (overlay uses the global palette).
    pub colors: [Rgba; 2],
}

impl ScopeConfig {
    pub fn new(index: usize) -> Self {
        let palette = default_palette();
        Self {
            name: format!("Scope {}", index + 1),
            source: Source::Channel(index as u16),
            colors: [palette[index % 8], palette[(index + 1) % 8]],
            ..Default::default()
        }
    }
}

impl Default for ScopeConfig {
    fn default() -> Self {
        let palette = default_palette();
        Self {
            name: "Scope".into(),
            mode: Mode::YT,
            source: Source::Channel(0),
            overlay_mask: 0b11,
            time_per_div: 0.001,
            units_per_div: 0.25,
            offset_div: 0.0,
            coupling: Coupling::Dc,
            ac_cutoff_hz: 5.0,
            trigger: TriggerConfig::default(),
            style: DrawStyle::Lines,
            interp: Interp::Linear,
            colors: [palette[0], palette[1]],
        }
    }
}

// ---------------------------------------------------------------------------
// Display and layout
// ---------------------------------------------------------------------------

pub fn default_palette() -> [Rgba; 8] {
    [
        Rgba::rgb(0x3c, 0xff, 0x6e), // phosphor green
        Rgba::rgb(0xff, 0xd2, 0x3c), // amber
        Rgba::rgb(0x3c, 0xc8, 0xff), // cyan
        Rgba::rgb(0xff, 0x5a, 0xc8), // magenta
        Rgba::rgb(0xff, 0x8c, 0x3c), // orange
        Rgba::rgb(0xa0, 0x8c, 0xff), // violet
        Rgba::rgb(0xf0, 0xf0, 0xf0), // white
        Rgba::rgb(0xff, 0x46, 0x46), // red
    ]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayConfig {
    pub background: Rgba,
    pub grid_color: Rgba,
    pub text_color: Rgba,
    pub palette: [Rgba; 8],
    pub line_width: f32,
    pub show_grid: bool,
    pub show_labels: bool,
    pub glow: bool,
    pub glow_intensity: f32,
    pub persistence: bool,
    /// Number of afterimages kept (2..=16).
    pub persistence_frames: u8,
    /// Brightness multiplier applied per afterimage (0..1).
    pub persistence_decay: f32,
    /// When the signal stops, fade the last waveform out instead of cutting it.
    pub fade_out: bool,
    /// Fade-out duration in milliseconds.
    pub fade_out_ms: f32,
    /// Peak-to-peak level (dBFS) below which the input counts as "stopped".
    /// Must sit above the noise/hum floor of the input.
    pub fade_threshold_db: f32,
    /// Anti-aliasing (egui feathering). Costs vertices; off by default on the Pi.
    pub antialias: bool,
    pub target_fps: u32,
    pub vsync: bool,
    pub show_stats: bool,
    /// Larger widgets for touchscreens.
    pub touch_mode: bool,
    pub ui_scale: f32,
}

impl DisplayConfig {
    pub fn for_platform(low_power: bool) -> Self {
        Self {
            background: Rgba::rgb(0x05, 0x08, 0x06),
            grid_color: Rgba([0x50, 0x70, 0x58, 0x90]),
            text_color: Rgba::rgb(0xb0, 0xc8, 0xb8),
            palette: default_palette(),
            line_width: 1.5,
            show_grid: true,
            show_labels: true,
            glow: !low_power,
            glow_intensity: 0.5,
            persistence: false,
            persistence_frames: 6,
            persistence_decay: 0.6,
            fade_out: true,
            fade_out_ms: 800.0,
            fade_threshold_db: -40.0,
            antialias: !low_power,
            target_fps: if low_power { 30 } else { 60 },
            vsync: true,
            show_stats: true,
            touch_mode: false,
            ui_scale: 1.0,
        }
    }
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self::for_platform(false)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutConfig {
    /// Number of visible scopes (1..=8).
    pub count: usize,
    /// Grid columns; 0 = automatic.
    pub cols: usize,
    /// Grid rows; 0 = automatic.
    pub rows: usize,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            count: 1,
            cols: 0,
            rows: 0,
        }
    }
}

impl LayoutConfig {
    /// Resolves the grid as (cols, rows) for `count` scopes in an area of the given aspect.
    pub fn grid(&self, aspect: f32) -> (usize, usize) {
        let n = self.count.clamp(1, MAX_SCOPES);
        match (self.cols, self.rows) {
            (0, 0) => auto_grid(n, aspect),
            (c, 0) => (c, n.div_ceil(c)),
            (0, r) => (n.div_ceil(r), r),
            (c, r) if c * r >= n => (c, r),
            (c, _) => (c, n.div_ceil(c)),
        }
    }
}

/// Picks the grid whose cells are closest to the 10:8 scope aspect ratio.
pub fn auto_grid(n: usize, aspect: f32) -> (usize, usize) {
    let mut best = (n, 1);
    let mut best_score = f32::MAX;
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let cell_aspect = aspect * rows as f32 / cols as f32;
        let waste = (cols * rows - n) as f32;
        let score = (cell_aspect / 1.25).ln().abs() + waste * 0.3;
        if score < best_score {
            best_score = score;
            best = (cols, rows);
        }
    }
    best
}

/// Everything that a preset stores.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewConfig {
    pub layout: LayoutConfig,
    pub display: DisplayConfig,
    pub scopes: Vec<ScopeConfig>,
}

impl ViewConfig {
    pub fn for_platform(low_power: bool) -> Self {
        Self {
            layout: LayoutConfig::default(),
            display: DisplayConfig::for_platform(low_power),
            scopes: (0..MAX_SCOPES).map(ScopeConfig::new).collect(),
        }
    }

    /// Makes sure there are exactly MAX_SCOPES scope entries and values are sane.
    pub fn sanitize(&mut self) {
        while self.scopes.len() < MAX_SCOPES {
            let i = self.scopes.len();
            self.scopes.push(ScopeConfig::new(i));
        }
        self.scopes.truncate(MAX_SCOPES);
        self.layout.count = self.layout.count.clamp(1, MAX_SCOPES);
        self.layout.cols = self.layout.cols.min(MAX_SCOPES);
        self.layout.rows = self.layout.rows.min(MAX_SCOPES);
        let d = &mut self.display;
        d.line_width = d.line_width.clamp(0.5, 8.0);
        d.persistence_frames = d.persistence_frames.clamp(2, 16);
        d.persistence_decay = d.persistence_decay.clamp(0.05, 0.98);
        d.fade_out_ms = d.fade_out_ms.clamp(50.0, 10_000.0);
        d.fade_threshold_db = d.fade_threshold_db.clamp(-100.0, 0.0);
        d.glow_intensity = d.glow_intensity.clamp(0.0, 1.0);
        d.target_fps = d.target_fps.clamp(10, 240);
        d.ui_scale = d.ui_scale.clamp(0.5, 3.0);
        for s in &mut self.scopes {
            s.time_per_div = s.time_per_div.clamp(1e-6, 1.0);
            s.units_per_div = s.units_per_div.clamp(1e-4, 10.0);
            s.ac_cutoff_hz = s.ac_cutoff_hz.clamp(0.1, 1000.0);
            s.trigger.position = s.trigger.position.clamp(0.0, 1.0);
            s.trigger.holdoff_ms = s.trigger.holdoff_ms.clamp(0.0, 10_000.0);
            s.trigger.hysteresis = s.trigger.hysteresis.clamp(0.0, 1.0);
            s.trigger.trace = s.trigger.trace.min(MAX_TRACES as u8 - 1);
        }
    }
}

impl Default for ViewConfig {
    fn default() -> Self {
        Self::for_platform(false)
    }
}

// ---------------------------------------------------------------------------
// Audio
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Host used for device listing: "ALSA", "PipeWire", "PulseAudio", "JACK" or "Test".
    pub host: String,
    /// Input device id as printed by cpal ("alsa:hw:CARD=Device,DEV=0"), or "test:signal".
    pub input_device: String,
    /// Output device id for pass-through; empty = no output.
    pub output_device: String,
    pub sample_rate: u32,
    /// Frames per callback; 0 = backend default.
    pub buffer_frames: u32,
    /// Input channels to open; 0 = as many as the device offers (max 32).
    pub input_channels: u16,
    pub passthrough: bool,
    /// For each output channel: the input channel it plays, or -1 for silence.
    pub passthrough_map: Vec<i16>,
    /// Target fill of the pass-through ring in milliseconds (absorbs clock drift).
    pub passthrough_buffer_ms: f32,
    /// Delay applied to the display so it lines up with what you hear.
    pub visual_delay_ms: f32,
    /// Set the visual delay from the measured output latency.
    pub auto_visual_delay: bool,
    /// Seconds of audio kept for display (limits the slowest time base).
    pub history_seconds: f32,
    /// Try to reopen the device after it disappears.
    pub auto_reconnect: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            input_device: String::new(),
            output_device: String::new(),
            sample_rate: 48_000,
            buffer_frames: 256,
            input_channels: 0,
            passthrough: false,
            passthrough_map: vec![0, 1],
            passthrough_buffer_ms: 10.0,
            visual_delay_ms: 0.0,
            auto_visual_delay: true,
            history_seconds: 4.0,
            auto_reconnect: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub audio: AudioConfig,
    pub view: ViewConfig,
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("rscope")
}

pub fn default_config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn presets_dir() -> PathBuf {
    config_dir().join("presets")
}

pub fn load_config(path: &Path, low_power: bool) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut cfg: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if text.find("[view.display]").is_none() {
        cfg.view.display = DisplayConfig::for_platform(low_power);
    }
    cfg.view.sanitize();
    Ok(cfg)
}

pub fn save_toml<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let text = toml::to_string_pretty(value).map_err(|e| e.to_string())?;
    // Write to a temporary file first so a crash never leaves a truncated config.
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn list_presets() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(presets_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension()? != "toml" {
                return None;
            }
            Some(p.file_stem()?.to_string_lossy().into_owned())
        })
        .collect();
    names.sort();
    names
}

/// Keeps preset names to a safe file name.
pub fn preset_file_name(name: &str) -> Option<String> {
    let clean: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

pub fn save_preset(name: &str, view: &ViewConfig) -> Result<PathBuf, String> {
    let file = preset_file_name(name).ok_or("empty preset name")?;
    let path = presets_dir().join(format!("{file}.toml"));
    save_toml(&path, view)?;
    Ok(path)
}

pub fn load_preset(name: &str) -> Result<ViewConfig, String> {
    let path = presets_dir().join(format!("{name}.toml"));
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut v: ViewConfig = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    v.sanitize();
    Ok(v)
}

pub fn delete_preset(name: &str) -> Result<(), String> {
    let path = presets_dir().join(format!("{name}.toml"));
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// True on a Raspberry Pi (and other boards we treat as low power).
pub fn detect_low_power() -> bool {
    if let Ok(v) = std::env::var("RSCOPE_LOW_POWER") {
        return v == "1" || v.eq_ignore_ascii_case("true");
    }
    std::fs::read_to_string("/proc/device-tree/model")
        .map(|m| m.contains("Raspberry Pi") && !m.contains("Raspberry Pi 5"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_toml() {
        let mut c = Config::default();
        c.view.scopes[2].source = Source::Pair(2, 3);
        c.view.scopes[3].source = Source::Mix(0b1011);
        c.view.scopes[1].mode = Mode::XY;
        c.view.display.background = Rgba([1, 2, 3, 4]);
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn partial_file_uses_defaults() {
        let c: Config = toml::from_str("[audio]\nsample_rate = 44100\n").unwrap();
        assert_eq!(c.audio.sample_rate, 44100);
        assert_eq!(c.audio.buffer_frames, 256);
    }

    #[test]
    fn example_config_parses() {
        let c: Config = toml::from_str(include_str!("../packaging/config-pi-usb.toml")).unwrap();
        assert_eq!(c.audio.host, "ALSA");
        assert_eq!(c.view.layout.count, 4);
        assert_eq!(c.view.scopes[2].mode, Mode::XY);
        assert_eq!(c.view.scopes[2].source, Source::Pair(0, 1));
        assert!(!c.view.display.glow);
    }

    #[test]
    fn colors_parse() {
        assert_eq!(Rgba::from_hex("#ff0080"), Some(Rgba([255, 0, 128, 255])));
        assert_eq!(Rgba::from_hex("00000010"), Some(Rgba([0, 0, 0, 16])));
        assert_eq!(Rgba::from_hex("#xyz"), None);
    }

    #[test]
    fn grids() {
        let l = |count, cols, rows| LayoutConfig { count, cols, rows };
        assert_eq!(l(4, 0, 0).grid(16.0 / 9.0), (2, 2));
        assert_eq!(l(8, 0, 0).grid(16.0 / 9.0), (4, 2));
        assert_eq!(l(1, 0, 0).grid(16.0 / 9.0), (1, 1));
        assert_eq!(l(3, 1, 0).grid(1.0), (1, 3));
        assert_eq!(l(5, 2, 2).grid(1.0), (2, 3));
        for n in 1..=8 {
            let (c, r) = l(n, 0, 0).grid(16.0 / 9.0);
            assert!(c * r >= n);
        }
    }

    #[test]
    fn preset_names_are_sanitised() {
        assert_eq!(preset_file_name("../etc/passwd").as_deref(), Some("___etc_passwd"));
        assert_eq!(preset_file_name("  "), None);
    }
}
