//! eframe application: frame loop, scope grid, keyboard/touch input.

mod panel;
mod png;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Color32, Key, Modifiers, Rect, Sense, pos2, vec2};

use crate::audio::{self, AudioEngine, Command, DeviceList, Event, StreamInfo, StreamRequest};
use crate::config::{self, Config, MAX_SCOPES, Mode};
use crate::dsp::scope::ScopeState;
use crate::dsp::{Coupling, Edge, History, TriggerMode};
use crate::render::{self, ScopeRender};

/// Options from the command line.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub config_path: Option<PathBuf>,
    pub windowed: bool,
    pub low_power: bool,
    /// Print frame statistics to stdout once per second.
    pub print_stats: bool,
    /// Quit after this many seconds (benchmarks).
    pub run_for: Option<f32>,
    /// Force a number of scopes (benchmarks).
    pub scopes: Option<usize>,
    pub test_signal: bool,
    /// Save a PNG of the window after `screenshot_after` seconds.
    pub screenshot: Option<PathBuf>,
    pub screenshot_after: f32,
    /// Open the settings panel at start.
    pub panel: bool,
    pub panel_tab: Option<String>,
}

/// Rolling frame statistics.
pub struct FrameStats {
    last: Instant,
    pub fps: f32,
    pub frame_ms: f32,
    /// Time spent in acquisition + geometry (our code), ms.
    pub dsp_ms: f32,
    /// Time spent in the whole `ui()` call last frame, ms (from eframe).
    pub cpu_ms: f32,
    pub vertices: usize,
    window_start: Instant,
    window_frames: u32,
    window_dsp: f32,
    window_cpu: f32,
    window_max_frame: f32,
    pub report: String,
}

impl FrameStats {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            last: now,
            fps: 0.0,
            frame_ms: 0.0,
            dsp_ms: 0.0,
            cpu_ms: 0.0,
            vertices: 0,
            window_start: now,
            window_frames: 0,
            window_dsp: 0.0,
            window_cpu: 0.0,
            window_max_frame: 0.0,
            report: String::new(),
        }
    }

    /// Returns a report line once per second.
    fn tick(&mut self, dsp_ms: f32, cpu_ms: f32) -> Option<String> {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32();
        self.last = now;
        self.frame_ms = self.frame_ms * 0.9 + dt * 1000.0 * 0.1;
        self.dsp_ms = self.dsp_ms * 0.9 + dsp_ms * 0.1;
        self.cpu_ms = self.cpu_ms * 0.9 + cpu_ms * 0.1;
        self.window_frames += 1;
        self.window_dsp += dsp_ms;
        self.window_cpu += cpu_ms;
        self.window_max_frame = self.window_max_frame.max(dt * 1000.0);
        let span = (now - self.window_start).as_secs_f32();
        if span >= 1.0 {
            let n = self.window_frames as f32;
            self.fps = n / span;
            self.report = format!(
                "fps {:5.1}  dsp+geom {:6.3} ms  ui cpu {:6.3} ms  worst frame {:5.1} ms  vertices {}",
                self.fps,
                self.window_dsp / n,
                self.window_cpu / n,
                self.window_max_frame,
                self.vertices
            );
            self.window_start = now;
            self.window_frames = 0;
            self.window_dsp = 0.0;
            self.window_cpu = 0.0;
            self.window_max_frame = 0.0;
            return Some(self.report.clone());
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LinkState {
    Stopped,
    Running,
    Disconnected,
}

pub struct ScopeApp {
    pub cfg: Config,
    cfg_path: PathBuf,
    opts: Options,
    engine: AudioEngine,
    consumer: Option<rtrb::Consumer<f32>>,
    stream: Option<StreamInfo>,
    link: LinkState,
    history: History,
    scopes: Vec<ScopeState>,
    renders: Vec<ScopeRender>,
    hosts: Vec<String>,
    devices: DeviceList,
    enumerating: bool,
    messages: Vec<(Instant, String)>,
    panel_open: bool,
    maximized: Option<usize>,
    selected: usize,
    frozen: bool,
    preset_name: String,
    presets: Vec<String>,
    stats: FrameStats,
    started: Instant,
    applied_aa: Option<bool>,
    applied_touch: Option<(bool, f32)>,
    fullscreen: bool,
    audio_dirty: bool,
    panel_tab: panel::Tab,
    frame_geom_ms: f32,
    next_frame: Instant,
}

impl ScopeApp {
    pub fn new(cc: &eframe::CreationContext<'_>, opts: Options) -> Self {
        let cfg_path = opts.config_path.clone().unwrap_or_else(config::default_config_path);
        let mut messages = Vec::new();
        let mut cfg = if cfg_path.exists() {
            match config::load_config(&cfg_path, opts.low_power) {
                Ok(c) => c,
                Err(e) => {
                    messages.push((Instant::now(), format!("Config error, using defaults: {e}")));
                    default_config(opts.low_power)
                }
            }
        } else {
            default_config(opts.low_power)
        };
        if let Some(n) = opts.scopes {
            cfg.view.layout.count = n.clamp(1, MAX_SCOPES);
        }
        if opts.test_signal {
            cfg.audio.host = audio::TEST_HOST.into();
            cfg.audio.input_device = audio::testsignal::TEST_DEVICE_ID.into();
        }
        if cfg.audio.host.is_empty() {
            cfg.audio.host = audio::default_host_name();
        }
        cfg.view.sanitize();

        let ctx = cc.egui_ctx.clone();
        let engine = AudioEngine::new(move || ctx.request_repaint());
        engine.send(Command::Enumerate(cfg.audio.host.clone()));

        let mut app = Self {
            cfg_path,
            engine,
            consumer: None,
            stream: None,
            link: LinkState::Stopped,
            history: History::new(1, 1024),
            scopes: (0..MAX_SCOPES).map(|_| ScopeState::new()).collect(),
            renders: (0..MAX_SCOPES).map(|_| ScopeRender::default()).collect(),
            hosts: audio::available_hosts(),
            devices: DeviceList::default(),
            enumerating: true,
            messages,
            panel_open: false,
            maximized: None,
            selected: 0,
            frozen: false,
            preset_name: String::new(),
            presets: config::list_presets(),
            stats: FrameStats::new(),
            started: Instant::now(),
            applied_aa: None,
            applied_touch: None,
            fullscreen: !opts.windowed,
            audio_dirty: false,
            panel_tab: panel::Tab::Audio,
            frame_geom_ms: 0.0,
            next_frame: Instant::now(),
            opts,
            cfg,
        };
        app.panel_open = app.opts.panel;
        app.panel_tab = match app.opts.panel_tab.as_deref() {
            Some("scopes") => panel::Tab::Scopes,
            Some("display") => panel::Tab::Display,
            Some("presets") => panel::Tab::Presets,
            Some("help") => panel::Tab::Help,
            _ => panel::Tab::Audio,
        };
        if !app.cfg.audio.input_device.is_empty() {
            app.start_audio();
        } else {
            app.panel_open = true;
            app.message("Select an input device in the Audio tab (Tab key toggles this panel).");
        }
        app
    }

    pub fn message(&mut self, m: impl Into<String>) {
        let m = m.into();
        log::info!("{m}");
        self.messages.push((Instant::now(), m));
        if self.messages.len() > 6 {
            self.messages.remove(0);
        }
    }

    pub fn start_audio(&mut self) {
        let a = &self.cfg.audio;
        let ring_frames = (a.sample_rate as usize / 2).max(16_384);
        let req = StreamRequest {
            input: a.input_device.clone(),
            output: (a.passthrough && !a.output_device.is_empty()).then(|| a.output_device.clone()),
            sample_rate: a.sample_rate,
            buffer_frames: a.buffer_frames,
            channels: a.input_channels,
            passthrough_map: a.passthrough_map.clone(),
            passthrough_buffer_frames: (a.passthrough_buffer_ms * 0.001 * a.sample_rate as f32) as usize,
            ring_frames,
            auto_reconnect: a.auto_reconnect,
        };
        self.engine.send(Command::Start(req));
        self.audio_dirty = false;
    }

    pub fn stop_audio(&mut self) {
        self.engine.send(Command::Stop);
    }

    fn handle_events(&mut self) {
        while let Ok(ev) = self.engine.rx.try_recv() {
            match ev {
                Event::Devices(list) => {
                    self.enumerating = false;
                    if list.host.eq_ignore_ascii_case(&self.cfg.audio.host) {
                        self.devices = list;
                    }
                }
                Event::Started(info, consumer) => {
                    if info.sample_rate != self.cfg.audio.sample_rate {
                        self.message(format!(
                            "{} Hz is not supported by this device: using {} Hz",
                            self.cfg.audio.sample_rate, info.sample_rate
                        ));
                        self.cfg.audio.sample_rate = info.sample_rate;
                    }
                    let frames = (self.cfg.audio.history_seconds.clamp(0.5, 30.0) * info.sample_rate as f32) as usize;
                    // Re-allocate the history only when the shape changes.
                    if self.history.channels() != info.channels as usize
                        || self.history.capacity() < frames
                        || self.history.capacity() > frames * 2
                    {
                        self.history = History::new(info.channels as usize, frames);
                    } else {
                        self.history.clear();
                    }
                    for s in &mut self.scopes {
                        s.reset();
                    }
                    for r in &mut self.renders {
                        r.clear_persistence();
                    }
                    self.message(format!(
                        "Audio running: {} ({} ch, {} Hz, {}){}",
                        info.input_name,
                        info.channels,
                        info.sample_rate,
                        info.in_format,
                        info.output_name
                            .as_ref()
                            .map(|o| format!(" -> {o}"))
                            .unwrap_or_default()
                    ));
                    self.consumer = Some(consumer);
                    self.stream = Some(info);
                    self.link = LinkState::Running;
                }
                Event::Stopped => {
                    self.consumer = None;
                    self.stream = None;
                    self.link = LinkState::Stopped;
                    self.message("Audio stopped");
                }
                Event::Error(e) => {
                    self.enumerating = false;
                    self.message(format!("Audio error: {e}"));
                }
                Event::Disconnected(d) => {
                    self.consumer = None;
                    self.link = LinkState::Disconnected;
                    self.message(format!("Device disconnected: {d}"));
                }
                Event::Reconnecting => {}
            }
        }
    }

    /// Moves everything from the lock-free ring into the history.
    fn drain_audio(&mut self) {
        let Some(c) = self.consumer.as_mut() else { return };
        let ch = self.history.channels();
        let n = c.slots() / ch * ch;
        if n == 0 {
            return;
        }
        if let Ok(chunk) = c.read_chunk(n) {
            if !self.frozen {
                let (a, b) = chunk.as_slices();
                // Both halves hold whole frames because writer and reader only move whole frames.
                self.history.push_interleaved(a);
                self.history.push_interleaved(b);
            }
            chunk.commit_all();
        }
    }

    pub fn sample_rate(&self) -> f32 {
        self.stream
            .as_ref()
            .map(|s| s.sample_rate as f32)
            .unwrap_or(self.cfg.audio.sample_rate as f32)
    }

    pub fn channels(&self) -> usize {
        self.stream.as_ref().map(|s| s.channels as usize).unwrap_or(2)
    }

    /// Latency estimates in milliseconds.
    pub fn latency(&self) -> Latency {
        use std::sync::atomic::Ordering::Relaxed;
        let st = &self.engine.stats;
        let sr = self.sample_rate().max(1.0);
        let info = self.stream.as_ref();
        let in_block = info
            .and_then(|i| i.in_buffer)
            .unwrap_or_else(|| st.last_in_block.load(Relaxed)) as f32;
        let input = in_block / sr * 1000.0 + st.in_latency_us.load(Relaxed) as f32 / 1000.0;
        let frame = 1000.0 / self.cfg.view.display.target_fps.max(1) as f32;
        // Captured data waits on average half a frame for the next redraw, then one
        // frame of rendering + swap (vsync).
        let display = input + frame * 1.5;
        let output = info.filter(|i| i.output_name.is_some()).map(|i| {
            let out_block = i.out_buffer.unwrap_or_else(|| st.last_out_block.load(Relaxed)) as f32;
            input
                + st.pt_fill.load(Relaxed) as f32 / sr * 1000.0
                + out_block / sr * 1000.0
                + st.out_latency_us.load(Relaxed) as f32 / 1000.0
        });
        Latency { input, display, output }
    }

    fn visual_delay_frames(&self) -> u64 {
        let ms = if self.cfg.audio.auto_visual_delay {
            let l = self.latency();
            l.output.map(|o| (o - l.display).max(0.0)).unwrap_or(0.0)
        } else {
            self.cfg.audio.visual_delay_ms
        };
        (ms * 0.001 * self.sample_rate()) as u64
    }

    fn apply_style(&mut self, ctx: &egui::Context) {
        let d = &self.cfg.view.display;
        if self.applied_aa != Some(d.antialias) {
            ctx.tessellation_options_mut(|o| o.feathering = d.antialias);
            self.applied_aa = Some(d.antialias);
        }
        if self.applied_touch != Some((d.touch_mode, d.ui_scale)) {
            let touch = d.touch_mode;
            ctx.all_styles_mut(|s| {
                if touch {
                    s.spacing.interact_size = vec2(48.0, 32.0);
                    s.spacing.item_spacing = vec2(10.0, 10.0);
                    s.spacing.button_padding = vec2(10.0, 6.0);
                    s.spacing.slider_width = 180.0;
                    s.spacing.scroll.bar_width = 16.0;
                } else {
                    let def = egui::Style::default();
                    s.spacing = def.spacing.clone();
                }
            });
            ctx.set_zoom_factor(d.ui_scale);
            self.applied_touch = Some((d.touch_mode, d.ui_scale));
        }
    }

    fn save_config(&mut self) {
        match config::save_toml(&self.cfg_path, &self.cfg) {
            Ok(()) => {
                let p = self.cfg_path.display().to_string();
                self.message(format!("Settings saved to {p}"));
            }
            Err(e) => self.message(format!("Save failed: {e}")),
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Do not steal keys while a text field has focus.
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let count = self.cfg.view.layout.count;
        let sel = self.selected.min(MAX_SCOPES - 1);
        let mut actions: Vec<Key> = Vec::new();
        let mut ctrl_s = false;
        let mut quit = false;
        ctx.input_mut(|i| {
            if i.consume_key(Modifiers::CTRL, Key::S) {
                ctrl_s = true;
            }
            if i.consume_key(Modifiers::CTRL, Key::Q) {
                quit = true;
            }
            for k in [
                Key::Tab,
                Key::H,
                Key::F1,
                Key::F,
                Key::F11,
                Key::Space,
                Key::S,
                Key::T,
                Key::Enter,
                Key::Z,
                Key::Escape,
                Key::ArrowLeft,
                Key::ArrowRight,
                Key::ArrowUp,
                Key::ArrowDown,
                Key::PageUp,
                Key::PageDown,
                Key::OpenBracket,
                Key::CloseBracket,
                Key::E,
                Key::C,
                Key::M,
                Key::L,
                Key::G,
                Key::P,
                Key::O,
                Key::R,
                Key::D,
                Key::Num1,
                Key::Num2,
                Key::Num3,
                Key::Num4,
                Key::Num5,
                Key::Num6,
                Key::Num7,
                Key::Num8,
            ] {
                if i.consume_key(Modifiers::NONE, k) || (k == Key::Tab && i.consume_key(Modifiers::SHIFT, k)) {
                    actions.push(k);
                }
            }
        });
        if quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if ctrl_s {
            self.save_config();
        }
        for k in actions {
            log::debug!("shortcut {k:?}");
            let s = &mut self.cfg.view.scopes[sel];
            match k {
                Key::Tab | Key::H | Key::F1 => self.panel_open = !self.panel_open,
                Key::F | Key::F11 => {
                    self.fullscreen = !self.fullscreen;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
                }
                Key::Space => self.frozen = !self.frozen,
                Key::S => {
                    for (st, c) in self.scopes.iter_mut().zip(self.cfg.view.scopes.iter_mut()) {
                        c.trigger.mode = TriggerMode::Single;
                        st.arm();
                    }
                }
                Key::T => {
                    s.trigger.mode = match s.trigger.mode {
                        TriggerMode::Auto => TriggerMode::Normal,
                        TriggerMode::Normal => TriggerMode::Single,
                        TriggerMode::Single => TriggerMode::Auto,
                    };
                    self.scopes[sel].arm();
                }
                Key::R => self.scopes[sel].arm(),
                Key::Enter | Key::Z => {
                    self.maximized = if self.maximized.is_some() { None } else { Some(sel) };
                }
                Key::Escape => {
                    if self.maximized.is_some() {
                        self.maximized = None;
                    } else if self.panel_open {
                        self.panel_open = false;
                    }
                }
                Key::ArrowLeft => s.time_per_div = step_125(s.time_per_div, false).max(1e-6),
                Key::ArrowRight => s.time_per_div = step_125(s.time_per_div, true).min(1.0),
                Key::ArrowUp => s.units_per_div = step_125(s.units_per_div, false).max(1e-4),
                Key::ArrowDown => s.units_per_div = step_125(s.units_per_div, true).min(10.0),
                Key::PageUp => s.offset_div = (s.offset_div + 0.5).min(8.0),
                Key::PageDown => s.offset_div = (s.offset_div - 0.5).max(-8.0),
                Key::CloseBracket => s.trigger.level = (s.trigger.level + s.units_per_div * 0.2).min(2.0),
                Key::OpenBracket => s.trigger.level = (s.trigger.level - s.units_per_div * 0.2).max(-2.0),
                Key::E => {
                    s.trigger.edge = if s.trigger.edge == Edge::Rising {
                        Edge::Falling
                    } else {
                        Edge::Rising
                    }
                }
                Key::C => {
                    s.coupling = if s.coupling == Coupling::Dc {
                        Coupling::Ac
                    } else {
                        Coupling::Dc
                    }
                }
                Key::M => {
                    s.mode = match s.mode {
                        Mode::YT => Mode::XY,
                        Mode::XY => Mode::Overlay,
                        Mode::Overlay => Mode::YT,
                    };
                    if s.mode == Mode::XY && !matches!(s.source, config::Source::Pair(..)) {
                        s.source = config::Source::Pair(0, 1);
                    }
                }
                Key::L => {
                    let next = match count {
                        1 => 2,
                        2 => 4,
                        3 | 4 => 6,
                        5 | 6 => 8,
                        _ => 1,
                    };
                    self.cfg.view.layout = config::LayoutConfig {
                        count: next,
                        cols: 0,
                        rows: 0,
                    };
                    self.maximized = None;
                }
                Key::G => self.cfg.view.display.show_grid = !self.cfg.view.display.show_grid,
                Key::P => self.cfg.view.display.persistence = !self.cfg.view.display.persistence,
                Key::O => self.cfg.view.display.glow = !self.cfg.view.display.glow,
                Key::D => {
                    let d = &mut self.cfg.view.display;
                    d.fade_out = !d.fade_out;
                    let m = format!("Fade-out {}", if d.fade_out { "on" } else { "off" });
                    self.message(m);
                }
                Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 | Key::Num6 | Key::Num7 | Key::Num8 => {
                    let idx = match k {
                        Key::Num1 => 0,
                        Key::Num2 => 1,
                        Key::Num3 => 2,
                        Key::Num4 => 3,
                        Key::Num5 => 4,
                        Key::Num6 => 5,
                        Key::Num7 => 6,
                        _ => 7,
                    };
                    if idx < count {
                        if self.maximized.is_some() {
                            self.maximized = Some(idx);
                        }
                        self.selected = idx;
                    }
                }
                _ => {}
            }
        }
    }

    /// Lays out, processes and paints the scopes.
    fn scopes_ui(&mut self, ui: &mut egui::Ui) {
        let full = ui.max_rect();
        let (resp_rect, _) = ui.allocate_exact_size(full.size(), Sense::hover());
        let painter = ui.painter_at(resp_rect);
        painter.rect_filled(resp_rect, 0.0, Color32::BLACK);

        let count = self.cfg.view.layout.count.clamp(1, MAX_SCOPES);
        let rects: Vec<(usize, Rect)> = match self.maximized.filter(|&m| m < count) {
            Some(m) => vec![(m, resp_rect)],
            None => {
                let (cols, rows) = self
                    .cfg
                    .view
                    .layout
                    .grid(resp_rect.width() / resp_rect.height().max(1.0));
                let gap = 2.0;
                let cw = (resp_rect.width() - gap * (cols as f32 - 1.0)) / cols as f32;
                let ch = (resp_rect.height() - gap * (rows as f32 - 1.0)) / rows as f32;
                (0..count)
                    .map(|i| {
                        let (c, r) = (i % cols, i / cols);
                        let min = resp_rect.min + vec2(c as f32 * (cw + gap), r as f32 * (ch + gap));
                        (i, Rect::from_min_size(min, vec2(cw, ch)))
                    })
                    .collect()
            }
        };

        let t0 = Instant::now();
        let sr = self.sample_rate();
        let delay = self.visual_delay_frames();
        let end = self.history.written().saturating_sub(delay);
        let has_data = self.consumer.is_some() || self.history.written() > 0;
        let ppp = ui.ctx().pixels_per_point();
        let mut vertices = 0;
        for &(i, rect) in &rects {
            let cfg = &self.cfg.view.scopes[i];
            if has_data {
                self.scopes[i].process(&self.history, cfg, sr, end, self.frozen);
            }
            let area = render::plot_area(rect, self.cfg.view.display.show_labels);
            let cols = (area.width() * ppp).round() as usize;
            self.renders[i].update(&self.scopes[i], cfg, &self.cfg.view.display, cols);
        }
        let geom_ms = t0.elapsed().as_secs_f32() * 1000.0;

        for &(i, rect) in &rects {
            let cfg = &self.cfg.view.scopes[i];
            self.renders[i].paint(
                &painter,
                rect,
                cfg,
                &self.cfg.view.display,
                &self.scopes[i],
                i == self.selected,
                self.maximized.is_some(),
            );
            vertices += self.renders[i].vertices;

            // Interaction: click selects, double click maximises, wheel changes time base
            // (with Ctrl: vertical scale, with Shift: offset).
            let resp = ui.interact(rect, ui.scope_id().with(("scope", i)), Sense::click());
            if resp.clicked() {
                self.selected = i;
            }
            if resp.double_clicked() {
                self.maximized = if self.maximized.is_some() { None } else { Some(i) };
            }
            if resp.hovered() {
                // Discrete wheel steps (one 1-2-5 step per notch), from the raw events.
                let (scroll, mods) = ui.input(|inp| {
                    let mut dy = 0.0;
                    for e in &inp.raw.events {
                        if let egui::Event::MouseWheel { delta, .. } = e {
                            dy += delta.y;
                        }
                    }
                    (dy, inp.modifiers)
                });
                if scroll != 0.0 {
                    let up = scroll < 0.0;
                    let s = &mut self.cfg.view.scopes[i];
                    if mods.ctrl {
                        s.units_per_div = step_125(s.units_per_div, up).clamp(1e-4, 10.0);
                    } else if mods.shift {
                        s.offset_div = (s.offset_div + if up { -0.25 } else { 0.25 }).clamp(-8.0, 8.0);
                    } else {
                        s.time_per_div = step_125(s.time_per_div, up).clamp(1e-6, 1.0);
                    }
                }
            }
        }
        self.stats.vertices = vertices;

        // Overlay: status line, stats, menu button.
        self.overlay(ui, resp_rect, geom_ms);
        self.frame_geom_ms = geom_ms;
    }

    fn overlay(&mut self, ui: &mut egui::Ui, rect: Rect, _geom_ms: f32) {
        let painter = ui.painter_at(rect);
        let font = egui::FontId::monospace(12.0);
        let tc = render::color(self.cfg.view.display.text_color);

        // Menu button for touch / mouse users (top-centre).
        let btn = Rect::from_center_size(pos2(rect.center().x, rect.top() + 14.0), vec2(44.0, 24.0));
        let resp = ui.interact(btn, ui.scope_id().with("menu_btn"), Sense::click());
        let alpha = if resp.hovered() { 200 } else { 70 };
        painter.rect_filled(btn, 4.0, Color32::from_black_alpha(alpha));
        // Hamburger icon drawn with lines (not every font has U+2630).
        for k in -1..=1 {
            let y = btn.center().y + k as f32 * 5.0;
            painter.line_segment(
                [pos2(btn.center().x - 9.0, y), pos2(btn.center().x + 9.0, y)],
                egui::Stroke::new(2.0, tc),
            );
        }
        if resp.clicked() {
            self.panel_open = !self.panel_open;
        }

        // Messages stack upwards from just above the stats line.
        let n_lines = self.frozen as usize
            + matches!(self.link, LinkState::Disconnected | LinkState::Stopped) as usize
            + self.messages.len();
        let mut y = rect.bottom() - 36.0 - 15.0 * n_lines as f32;
        let mut line = |text: String, col: Color32| {
            let g = painter.layout_no_wrap(text, font.clone(), col);
            let r = Rect::from_min_size(pos2(rect.center().x - g.size().x / 2.0, y), g.size()).expand(2.0);
            painter.rect_filled(r, 2.0, Color32::from_black_alpha(160));
            painter.galley(r.min + vec2(2.0, 2.0), g, col);
            y += 15.0;
        };
        if self.frozen {
            line("FROZEN (Space)".into(), Color32::from_rgb(255, 90, 90));
        }
        match self.link {
            LinkState::Disconnected => line(
                "Device disconnected — waiting for it to come back".into(),
                Color32::from_rgb(255, 150, 60),
            ),
            LinkState::Stopped if self.consumer.is_none() => line(
                "No audio input (open the panel: Tab or the top button)".into(),
                Color32::from_rgb(255, 200, 80),
            ),
            _ => {}
        }
        let now = Instant::now();
        self.messages
            .retain(|(t, _)| now.duration_since(*t) < Duration::from_secs(6));
        for (_, m) in &self.messages {
            line(m.clone(), tc);
        }
        if self.cfg.view.display.show_stats {
            use std::sync::atomic::Ordering::Relaxed;
            let st = &self.engine.stats;
            let l = self.latency();
            let txt = format!(
                "{:.0} fps  {:.2} ms dsp  {:.1} ms ui  lat in {:.1} disp {:.1}{} ms  xruns {} (ovr {} und {} dev {})",
                self.stats.fps,
                self.stats.dsp_ms,
                self.stats.cpu_ms,
                l.input,
                l.display,
                l.output.map(|o| format!(" out {o:.1}")).unwrap_or_default(),
                st.total_xruns(),
                st.overruns.load(Relaxed),
                st.underruns.load(Relaxed),
                st.backend_xruns.load(Relaxed),
            );
            painter.text(
                rect.left_bottom() + vec2(6.0, -18.0),
                egui::Align2::LEFT_BOTTOM,
                txt,
                egui::FontId::monospace(11.0),
                dim(tc),
            );
        }
    }
}

fn dim(c: Color32) -> Color32 {
    c.gamma_multiply(0.7)
}

#[derive(Clone, Copy, Debug)]
pub struct Latency {
    /// Capture to "available to the app".
    pub input: f32,
    /// Capture to photons (estimate).
    pub display: f32,
    /// Capture to speaker for pass-through.
    pub output: Option<f32>,
}

fn default_config(low_power: bool) -> Config {
    let mut c = Config {
        view: config::ViewConfig::for_platform(low_power),
        ..Default::default()
    };
    if low_power {
        c.audio.buffer_frames = 256;
        c.audio.history_seconds = 3.0;
    }
    c
}

/// Next value in the 1-2-5 sequence (up = larger).
pub fn step_125(v: f32, up: bool) -> f32 {
    let v = v.max(1e-9);
    let exp = v.log10().floor();
    let base = 10f32.powf(exp);
    let m = (v / base * 1000.0).round() / 1000.0;
    let steps = [1.0, 2.0, 5.0, 10.0];
    if up {
        let next = steps.iter().copied().find(|&s| s > m + 1e-3).unwrap_or(10.0);
        next * base
    } else {
        let prev = steps.iter().rev().copied().find(|&s| s < m - 1e-3).unwrap_or(0.5);
        prev * base
    }
}

impl eframe::App for ScopeApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let t0 = Instant::now();
        self.handle_events();
        self.drain_audio();
        self.apply_style(&ctx);
        self.handle_keys(&ctx);

        if self.panel_open {
            egui::Panel::right("settings")
                .resizable(true)
                .default_size(if self.cfg.view.display.touch_mode { 420.0 } else { 340.0 })
                .show(ui, |ui| panel::show(self, ui));
        }
        egui::CentralPanel::no_frame().show(ui, |ui| self.scopes_ui(ui));

        // Frame pacing: with vsync the swap blocks; when the target is lower than the
        // refresh rate, ask for the next frame only when due.
        let period = Duration::from_secs_f64(1.0 / self.cfg.view.display.target_fps.max(1) as f64);
        let now = Instant::now();
        self.next_frame = (self.next_frame + period).max(now);
        if self.next_frame > now + period {
            self.next_frame = now + period;
        }
        ctx.request_repaint_after(self.next_frame - now);
        let _ = t0;

        let cpu = frame.info().cpu_usage.unwrap_or(0.0) * 1000.0;
        if let Some(r) = self.stats.tick(self.frame_geom_ms, cpu)
            && self.opts.print_stats
        {
            let n = self.cfg.view.layout.count;
            println!("[{n} scopes] {r}");
        }
        if let Some(path) = self.opts.screenshot.clone()
            && self.started.elapsed().as_secs_f32() > self.opts.screenshot_after
        {
            self.opts.screenshot = None;
            ctx.request_screenshot(move |img| match png::save(&path, &img) {
                Ok(()) => println!("screenshot saved: {}", path.display()),
                Err(e) => eprintln!("screenshot failed: {e}"),
            });
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Runs even when the window is hidden, so `--run-for` always quits.
        if let Some(t) = self.opts.run_for {
            if self.started.elapsed().as_secs_f32() > t {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop_audio();
    }
}

#[cfg(test)]
mod tests {
    use super::step_125;

    #[test]
    fn steps() {
        assert!((step_125(1.0, true) - 2.0).abs() < 1e-6);
        assert!((step_125(2.0, true) - 5.0).abs() < 1e-6);
        assert!((step_125(5.0, true) - 10.0).abs() < 1e-5);
        assert!((step_125(0.001, false) - 0.0005).abs() < 1e-9);
        assert!((step_125(0.002, false) - 0.001).abs() < 1e-9);
        assert!((step_125(0.25, true) - 0.5).abs() < 1e-6);
        assert!((step_125(0.25, false) - 0.2).abs() < 1e-6);
    }
}
