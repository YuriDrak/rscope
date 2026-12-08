//! Hideable settings panel (mouse or touch).

use std::sync::atomic::Ordering::Relaxed;

use egui::{Color32, ComboBox, RichText, Slider, Ui};

use super::{ScopeApp, step_125};
use crate::audio::{self, Command};
use crate::config::{self, DrawStyle, LayoutConfig, MAX_SCOPES, Mode, Rgba, Source};
use crate::dsp::{Coupling, Edge, Interp, TriggerMode};
use crate::render::{fmt_time, fmt_units};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Audio,
    Scopes,
    Display,
    Presets,
    Help,
}

const RATES: [u32; 7] = [22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 192_000];
const BUFFERS: [u32; 9] = [0, 32, 64, 128, 256, 512, 1024, 2048, 4096];

pub fn show(app: &mut ScopeApp, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        for (t, label) in [
            (Tab::Audio, "Audio"),
            (Tab::Scopes, "Scopes"),
            (Tab::Display, "Display"),
            (Tab::Presets, "Presets"),
            (Tab::Help, "Help"),
        ] {
            ui.selectable_value(&mut app.panel_tab, t, label);
        }
    });
    ui.horizontal_wrapped(|ui| {
        let freeze = if app.frozen { "Run" } else { "Freeze" };
        if ui.button(freeze).clicked() {
            app.frozen = !app.frozen;
        }
        if ui.button("Hide panel").clicked() {
            app.panel_open = false;
        }
        if ui.button("Save").on_hover_text("Save settings (Ctrl+S)").clicked() {
            app.save_config();
        }
        if ui.button("Quit").clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    });
    ui.separator();
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| match app.panel_tab {
            Tab::Audio => audio_tab(app, ui),
            Tab::Scopes => scopes_tab(app, ui),
            Tab::Display => display_tab(app, ui),
            Tab::Presets => presets_tab(app, ui),
            Tab::Help => help_tab(ui),
        });
}

fn device_label(list: &[audio::DeviceInfo], id: &str) -> String {
    if id.is_empty() {
        return "(none)".into();
    }
    list.iter()
        .find(|d| d.id == id)
        .map(|d| format!("{} [{}]", d.name, d.max_channels))
        .unwrap_or_else(|| id.to_string())
}

fn audio_tab(app: &mut ScopeApp, ui: &mut Ui) {
    let mut dirty = false;
    ui.heading("Input");
    ui.horizontal(|ui| {
        ui.label("Host");
        let before = app.cfg.audio.host.clone();
        ComboBox::from_id_salt("host")
            .selected_text(&app.cfg.audio.host)
            .show_ui(ui, |ui| {
                for h in app.hosts.clone() {
                    ui.selectable_value(&mut app.cfg.audio.host, h.clone(), h);
                }
            });
        if before != app.cfg.audio.host || ui.button("Rescan").clicked() {
            app.enumerating = true;
            app.engine.send(Command::Enumerate(app.cfg.audio.host.clone()));
        }
        if app.enumerating {
            ui.spinner();
        }
    });

    let inputs = app.devices.inputs.clone();
    ComboBox::from_id_salt("in_dev")
        .width(ui.available_width() - 10.0)
        .selected_text(device_label(&inputs, &app.cfg.audio.input_device))
        .show_ui(ui, |ui| {
            for d in &inputs {
                let label = format!("{} [{} ch]  {}", d.name, d.max_channels, d.id);
                if ui
                    .selectable_value(&mut app.cfg.audio.input_device, d.id.clone(), label)
                    .changed()
                {
                    dirty = true;
                }
            }
        });
    if let Some(d) = inputs.iter().find(|d| d.id == app.cfg.audio.input_device) {
        let rates: Vec<String> = d
            .rates
            .iter()
            .map(|(a, b)| if a == b { format!("{a}") } else { format!("{a}-{b}") })
            .collect();
        ui.label(
            RichText::new(format!("rates {}  buffer {:?}", rates.join(", "), d.buffer_range))
                .small()
                .weak(),
        );
    }

    ui.horizontal(|ui| {
        ui.label("Rate");
        ComboBox::from_id_salt("rate")
            .selected_text(format!("{} Hz", app.cfg.audio.sample_rate))
            .show_ui(ui, |ui| {
                let dev = app.devices.inputs.iter().find(|d| d.id == app.cfg.audio.input_device);
                let supported = |r: u32| dev.is_none_or(|d| d.rates.iter().any(|&(lo, hi)| r >= lo && r <= hi));
                for r in RATES.into_iter().filter(|&r| supported(r)) {
                    dirty |= ui
                        .selectable_value(&mut app.cfg.audio.sample_rate, r, format!("{r} Hz"))
                        .changed();
                }
            });
        ui.label("Buffer");
        let bl = |b: u32| if b == 0 { "default".to_string() } else { format!("{b}") };
        ComboBox::from_id_salt("buf")
            .selected_text(bl(app.cfg.audio.buffer_frames))
            .show_ui(ui, |ui| {
                for b in BUFFERS {
                    dirty |= ui
                        .selectable_value(&mut app.cfg.audio.buffer_frames, b, bl(b))
                        .changed();
                }
            });
    });
    ui.horizontal(|ui| {
        ui.label("Channels (0 = all)");
        dirty |= ui
            .add(egui::DragValue::new(&mut app.cfg.audio.input_channels).range(0..=audio::MAX_IN_CHANNELS))
            .changed();
    });

    ui.separator();
    ui.heading("Pass-through output");
    dirty |= ui
        .checkbox(&mut app.cfg.audio.passthrough, "Play input to an output device")
        .changed();
    if app.cfg.audio.passthrough {
        let outputs = app.devices.outputs.clone();
        ComboBox::from_id_salt("out_dev")
            .width(ui.available_width() - 10.0)
            .selected_text(device_label(&outputs, &app.cfg.audio.output_device))
            .show_ui(ui, |ui| {
                for d in &outputs {
                    let label = format!("{} [{} ch]  {}", d.name, d.max_channels, d.id);
                    dirty |= ui
                        .selectable_value(&mut app.cfg.audio.output_device, d.id.clone(), label)
                        .changed();
                }
            });
        let in_ch = app.channels();
        ui.horizontal(|ui| {
            ui.label("Output channels");
            let mut n = app.cfg.audio.passthrough_map.len();
            if ui
                .add(egui::DragValue::new(&mut n).range(1..=audio::callback::MAX_OUT_CHANNELS))
                .changed()
            {
                let map = &mut app.cfg.audio.passthrough_map;
                while map.len() < n {
                    let i = map.len() as i16;
                    map.push(i);
                }
                map.truncate(n);
                dirty = true;
            }
        });
        for (o, src) in app.cfg.audio.passthrough_map.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.label(format!("out {} <-", o + 1));
                let label = |s: i16| {
                    if s < 0 {
                        "mute".to_string()
                    } else {
                        format!("in {}", s + 1)
                    }
                };
                ComboBox::from_id_salt(("map", o))
                    .selected_text(label(*src))
                    .show_ui(ui, |ui| {
                        dirty |= ui.selectable_value(src, -1, "mute").changed();
                        for c in 0..in_ch.max(2) as i16 {
                            dirty |= ui.selectable_value(src, c, label(c)).changed();
                        }
                    });
            });
        }
        dirty |= ui
            .add(
                Slider::new(&mut app.cfg.audio.passthrough_buffer_ms, 1.0..=200.0)
                    .logarithmic(true)
                    .text("ring target ms"),
            )
            .on_hover_text("Extra buffering between input and output; absorbs clock drift between two devices")
            .changed();
    }

    ui.separator();
    ui.horizontal(|ui| {
        if ui.button(RichText::new("Apply / restart").strong()).clicked() {
            app.start_audio();
        }
        if ui.button("Stop").clicked() {
            app.stop_audio();
        }
        if app.audio_dirty || dirty {
            ui.label(RichText::new("changes pending").color(Color32::YELLOW));
        }
    });
    if dirty {
        app.audio_dirty = true;
    }
    dirty = false;
    dirty |= ui
        .checkbox(&mut app.cfg.audio.auto_reconnect, "Reconnect automatically")
        .changed();
    dirty |= ui
        .add(Slider::new(&mut app.cfg.audio.history_seconds, 0.5..=20.0).text("history s"))
        .on_hover_text("Audio kept in memory; limits the slowest time base")
        .changed();
    if dirty {
        app.audio_dirty = true;
    }

    ui.separator();
    ui.heading("Latency & xruns");
    if let Some(s) = &app.stream {
        ui.label(format!(
            "{}: {} ch {} Hz {} buf {}",
            s.input_name,
            s.channels,
            s.sample_rate,
            s.in_format,
            s.in_buffer.map(|b| b.to_string()).unwrap_or("?".into())
        ));
        if let Some(o) = &s.output_name {
            ui.label(format!(
                "-> {}: {} ch {} buf {}",
                o,
                s.out_channels,
                s.out_format.clone().unwrap_or_default(),
                s.out_buffer.map(|b| b.to_string()).unwrap_or("?".into())
            ));
        }
    } else {
        ui.label("not running");
    }
    let l = app.latency();
    ui.label(format!("capture -> app      {:6.1} ms", l.input));
    ui.label(format!("capture -> screen   {:6.1} ms (est.)", l.display));
    if let Some(o) = l.output {
        ui.label(format!("capture -> output   {:6.1} ms (est.)", o));
    }
    let st = &app.engine.stats;
    ui.label(format!(
        "xruns: {}  (scope ring {}, out underrun {}, out ring full {}, backend {}, drift trims {}, errors {})",
        st.total_xruns(),
        st.overruns.load(Relaxed),
        st.underruns.load(Relaxed),
        st.pt_overruns.load(Relaxed),
        st.backend_xruns.load(Relaxed),
        st.drift_drops.load(Relaxed),
        st.stream_errors.load(Relaxed),
    ));
    if ui.button("Reset counters").clicked() {
        st.reset();
    }
    ui.checkbox(
        &mut app.cfg.audio.auto_visual_delay,
        "Auto visual delay (match output latency)",
    );
    ui.add_enabled(
        !app.cfg.audio.auto_visual_delay,
        Slider::new(&mut app.cfg.audio.visual_delay_ms, 0.0..=500.0).text("visual delay ms"),
    );
}

fn scope_selector(app: &mut ScopeApp, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        for i in 0..app.cfg.view.layout.count {
            let label = format!("{}", i + 1);
            if ui.selectable_label(app.selected == i, label).clicked() {
                app.selected = i;
            }
        }
        let max = app.maximized.is_some();
        if ui.selectable_label(max, "Maximize").clicked() {
            app.maximized = if max { None } else { Some(app.selected) };
        }
    });
}

fn channel_combo(ui: &mut Ui, id: &str, ch: &mut u16, n: usize) -> bool {
    let mut changed = false;
    ComboBox::from_id_salt(id)
        .selected_text(format!("ch {}", *ch + 1))
        .width(70.0)
        .show_ui(ui, |ui| {
            for c in 0..n.max(1) as u16 {
                changed |= ui.selectable_value(ch, c, format!("ch {}", c + 1)).changed();
            }
        });
    changed
}

fn mask_editor(ui: &mut Ui, mask: &mut u64, n: usize) {
    ui.horizontal_wrapped(|ui| {
        for c in 0..n.min(32) {
            let mut on = *mask & (1 << c) != 0;
            if ui.checkbox(&mut on, format!("{}", c + 1)).changed() {
                if on {
                    *mask |= 1 << c;
                } else {
                    *mask &= !(1 << c);
                }
            }
        }
    });
}

fn scopes_tab(app: &mut ScopeApp, ui: &mut Ui) {
    ui.heading("Layout");
    ui.horizontal(|ui| {
        ui.label("Scopes");
        ui.add(Slider::new(&mut app.cfg.view.layout.count, 1..=MAX_SCOPES));
    });
    ui.horizontal_wrapped(|ui| {
        for (label, count, cols, rows) in [
            ("1", 1, 1, 1),
            ("2 rows", 2, 1, 2),
            ("2 cols", 2, 2, 1),
            ("2x2", 4, 2, 2),
            ("3x2", 6, 3, 2),
            ("4x2", 8, 4, 2),
            ("2x4", 8, 2, 4),
            ("auto", 0, 0, 0),
        ] {
            if ui.button(label).clicked() {
                let c = if count == 0 { app.cfg.view.layout.count } else { count };
                app.cfg.view.layout = LayoutConfig { count: c, cols, rows };
                app.maximized = None;
            }
        }
    });
    ui.horizontal(|ui| {
        ui.label("Columns");
        ui.add(egui::DragValue::new(&mut app.cfg.view.layout.cols).range(0..=MAX_SCOPES));
        ui.label("Rows");
        ui.add(egui::DragValue::new(&mut app.cfg.view.layout.rows).range(0..=MAX_SCOPES));
        ui.label(RichText::new("0 = auto").weak());
    });
    if app.selected >= app.cfg.view.layout.count {
        app.selected = 0;
    }

    ui.separator();
    ui.heading("Scope");
    scope_selector(app, ui);
    let n_ch = app.channels();
    let sel = app.selected;
    let mut rearm = false;
    let s = &mut app.cfg.view.scopes[sel];
    ui.horizontal(|ui| {
        ui.label("Name");
        ui.text_edit_singleline(&mut s.name);
    });
    ui.horizontal(|ui| {
        ui.label("Mode");
        ui.selectable_value(&mut s.mode, Mode::YT, "Y-T");
        ui.selectable_value(&mut s.mode, Mode::XY, "XY");
        ui.selectable_value(&mut s.mode, Mode::Overlay, "Overlay");
    });
    if s.mode == Mode::Overlay {
        ui.label("Channels shown");
        mask_editor(ui, &mut s.overlay_mask, n_ch);
    } else {
        ui.horizontal(|ui| {
            ui.label("Source");
            let kind = match s.source {
                Source::Channel(_) => 0,
                Source::Pair(..) => 1,
                Source::Mix(_) => 2,
            };
            let mut k = kind;
            ui.selectable_value(&mut k, 0, "Channel");
            ui.selectable_value(&mut k, 1, "Pair");
            ui.selectable_value(&mut k, 2, "Mix");
            if k != kind {
                s.source = match k {
                    0 => Source::Channel(0),
                    1 => Source::Pair(0, 1.min(n_ch.saturating_sub(1)) as u16),
                    _ => Source::Mix(0b11),
                };
            }
        });
        ui.horizontal(|ui| match &mut s.source {
            Source::Channel(c) => {
                channel_combo(ui, "src_a", c, n_ch);
            }
            Source::Pair(a, b) => {
                ui.label(if s.mode == Mode::XY { "X" } else { "A" });
                channel_combo(ui, "src_a", a, n_ch);
                ui.label(if s.mode == Mode::XY { "Y" } else { "B" });
                channel_combo(ui, "src_b", b, n_ch);
            }
            Source::Mix(m) => {
                ui.vertical(|ui| {
                    ui.label("Average of");
                    mask_editor(ui, m, n_ch);
                });
            }
        });
    }

    ui.separator();
    ui.label(RichText::new("Horizontal / vertical").strong());
    ui.horizontal(|ui| {
        if ui.button(" < ").clicked() {
            s.time_per_div = step_125(s.time_per_div, false).max(1e-6);
        }
        ui.label(format!("{:>9}/div", fmt_time(s.time_per_div)));
        if ui.button(" > ").clicked() {
            s.time_per_div = step_125(s.time_per_div, true).min(1.0);
        }
        ui.add(
            egui::DragValue::new(&mut s.time_per_div)
                .speed(0.00001)
                .range(1e-6..=1.0)
                .max_decimals(6)
                .suffix(" s"),
        );
    });
    ui.horizontal(|ui| {
        if ui.button(" - ").clicked() {
            s.units_per_div = step_125(s.units_per_div, true).min(10.0);
        }
        ui.label(format!("{:>7}/div", fmt_units(s.units_per_div)));
        if ui.button(" + ").clicked() {
            s.units_per_div = step_125(s.units_per_div, false).max(1e-4);
        }
        ui.add(
            egui::DragValue::new(&mut s.units_per_div)
                .speed(0.001)
                .range(1e-4..=10.0)
                .max_decimals(4),
        );
    });
    ui.add(Slider::new(&mut s.offset_div, -4.0..=4.0).text("offset div"));
    ui.horizontal(|ui| {
        ui.label("Coupling");
        ui.selectable_value(&mut s.coupling, Coupling::Dc, "DC");
        ui.selectable_value(&mut s.coupling, Coupling::Ac, "AC");
        if s.coupling == Coupling::Ac {
            ui.add(
                egui::DragValue::new(&mut s.ac_cutoff_hz)
                    .range(0.1..=1000.0)
                    .suffix(" Hz"),
            );
        }
    });

    ui.separator();
    ui.label(RichText::new("Trigger").strong());
    ui.horizontal(|ui| {
        for (m, l) in [
            (TriggerMode::Auto, "Auto"),
            (TriggerMode::Normal, "Normal"),
            (TriggerMode::Single, "Single"),
        ] {
            if ui.selectable_value(&mut s.trigger.mode, m, l).changed() {
                rearm = true;
            }
        }
        if s.trigger.mode == TriggerMode::Single && ui.button("Arm").clicked() {
            rearm = true;
        }
    });
    ui.horizontal(|ui| {
        ui.selectable_value(&mut s.trigger.edge, Edge::Rising, "Rising");
        ui.selectable_value(&mut s.trigger.edge, Edge::Falling, "Falling");
    });
    ui.add(Slider::new(&mut s.trigger.level, -1.0..=1.0).text("level"));
    ui.add(Slider::new(&mut s.trigger.hysteresis, 0.0..=0.2).text("hysteresis"));
    ui.add(
        Slider::new(&mut s.trigger.holdoff_ms, 0.0..=1000.0)
            .logarithmic(true)
            .max_decimals(1)
            .text("holdoff ms"),
    );
    ui.add(Slider::new(&mut s.trigger.position, 0.0..=1.0).text("position"));
    if s.mode != Mode::XY {
        ui.horizontal(|ui| {
            ui.label("Trigger on trace");
            let mut t = s.trigger.trace as usize + 1;
            ui.add(egui::DragValue::new(&mut t).range(1..=config::MAX_TRACES));
            s.trigger.trace = (t - 1) as u8;
        });
    }

    ui.separator();
    ui.label(RichText::new("Drawing").strong());
    ui.horizontal(|ui| {
        ui.selectable_value(&mut s.style, DrawStyle::Lines, "Lines");
        ui.selectable_value(&mut s.style, DrawStyle::Dots, "Dots");
    });
    ui.horizontal(|ui| {
        ui.label("Interpolation");
        ui.selectable_value(&mut s.interp, Interp::Linear, "Linear");
        ui.selectable_value(&mut s.interp, Interp::Step, "Step");
        ui.selectable_value(&mut s.interp, Interp::Sinc, "Sinc");
    });
    ui.label(
        RichText::new("(min/max peak downsampling is used automatically when samples outnumber pixels)")
            .small()
            .weak(),
    );
    ui.horizontal(|ui| {
        ui.label("Colours");
        color_edit(ui, &mut s.colors[0]);
        color_edit(ui, &mut s.colors[1]);
    });
    let copy_all = ui.button("Copy settings to all scopes").clicked();
    if copy_all {
        let src = s.clone();
        {
            for (i, d) in app.cfg.view.scopes.iter_mut().enumerate() {
                if i != sel {
                    let (name, source, colors) = (d.name.clone(), d.source, d.colors);
                    *d = src.clone();
                    d.name = name;
                    d.source = source;
                    d.colors = colors;
                }
            }
        }
    }
    if rearm {
        app.scopes[sel].arm();
    }
}

fn color_edit(ui: &mut Ui, c: &mut Rgba) {
    let mut v = c.0;
    if ui.color_edit_button_srgba_unmultiplied(&mut v).changed() {
        c.0 = v;
    }
}

fn display_tab(app: &mut ScopeApp, ui: &mut Ui) {
    let sel = app.selected.min(MAX_SCOPES - 1);
    let level_db = 20.0 * app.scopes[sel].pk_pk.max(1e-6).log10();
    let d = &mut app.cfg.view.display;
    ui.heading("Colours");
    egui::Grid::new("colors").num_columns(2).show(ui, |ui| {
        ui.label("Background");
        color_edit(ui, &mut d.background);
        ui.end_row();
        ui.label("Grid");
        color_edit(ui, &mut d.grid_color);
        ui.end_row();
        ui.label("Text");
        color_edit(ui, &mut d.text_color);
        ui.end_row();
        ui.label("Overlay palette");
        ui.horizontal(|ui| {
            for c in d.palette.iter_mut() {
                color_edit(ui, c);
            }
        });
        ui.end_row();
    });
    ui.separator();
    ui.heading("Trace");
    ui.add(Slider::new(&mut d.line_width, 0.5..=8.0).text("line width"));
    ui.checkbox(&mut d.show_grid, "Grid (G)");
    ui.checkbox(&mut d.show_labels, "Labels and measurements");
    ui.checkbox(&mut d.antialias, "Anti-aliasing (more vertices)");
    ui.horizontal(|ui| {
        ui.checkbox(&mut d.glow, "Glow (O)");
        ui.add_enabled(d.glow, Slider::new(&mut d.glow_intensity, 0.0..=1.0));
    });
    ui.checkbox(&mut d.persistence, "Persistence / phosphor (P)");
    ui.add_enabled(
        d.persistence,
        Slider::new(&mut d.persistence_frames, 2..=16).text("afterimages"),
    );
    ui.add_enabled(
        d.persistence,
        Slider::new(&mut d.persistence_decay, 0.05..=0.98).text("decay"),
    );
    ui.horizontal(|ui| {
        ui.checkbox(&mut d.fade_out, "Fade out when the signal stops (D)");
    });
    ui.add_enabled(
        d.fade_out,
        Slider::new(&mut d.fade_out_ms, 50.0..=10_000.0)
            .logarithmic(true)
            .max_decimals(0)
            .text("fade ms"),
    );
    ui.add_enabled(
        d.fade_out,
        Slider::new(&mut d.fade_threshold_db, -90.0..=-10.0)
            .max_decimals(0)
            .text("silence below dBFS"),
    );
    let below = level_db < d.fade_threshold_db;
    ui.label(
        RichText::new(format!(
            "scope {} now: {level_db:.0} dBFS pk-pk ({})",
            sel + 1,
            if below { "counts as silence" } else { "counts as signal" }
        ))
        .small()
        .color(if below {
            Color32::from_rgb(120, 200, 120)
        } else {
            Color32::from_rgb(230, 190, 90)
        }),
    );
    ui.label(
        RichText::new("Set it a few dB above what this shows when nothing is playing.")
            .small()
            .weak(),
    );
    ui.separator();
    ui.heading("Performance");
    ui.horizontal(|ui| {
        ui.label("Target fps");
        for f in [20, 30, 60] {
            ui.selectable_value(&mut d.target_fps, f, f.to_string());
        }
        ui.add(egui::DragValue::new(&mut d.target_fps).range(10..=240));
    });
    ui.checkbox(&mut d.vsync, "VSync (applies on restart)");
    ui.checkbox(&mut d.show_stats, "Show fps / latency / xruns");
    if !app.stats.report.is_empty() {
        ui.label(RichText::new(&app.stats.report).small().monospace());
    }
    ui.separator();
    ui.heading("Interface");
    ui.checkbox(&mut d.touch_mode, "Touchscreen mode (bigger controls)");
    ui.add(Slider::new(&mut d.ui_scale, 0.5..=3.0).text("UI scale"));
    if ui.button("Reset look to defaults for this machine").clicked() {
        *d = config::DisplayConfig::for_platform(config::detect_low_power());
    }
}

fn presets_tab(app: &mut ScopeApp, ui: &mut Ui) {
    ui.heading("Presets");
    ui.label(
        RichText::new(format!("Stored in {}", config::presets_dir().display()))
            .small()
            .weak(),
    );
    ui.horizontal(|ui| {
        ui.text_edit_singleline(&mut app.preset_name);
        if ui.button("Save preset").clicked() {
            match config::save_preset(&app.preset_name, &app.cfg.view) {
                Ok(p) => {
                    app.message(format!("Preset saved: {}", p.display()));
                    app.presets = config::list_presets();
                }
                Err(e) => app.message(format!("Preset not saved: {e}")),
            }
        }
    });
    if ui.button("Refresh list").clicked() {
        app.presets = config::list_presets();
    }
    let mut load = None;
    let mut delete = None;
    for name in &app.presets {
        ui.horizontal(|ui| {
            ui.label(name);
            if ui.button("Load").clicked() {
                load = Some(name.clone());
            }
            if ui.button("Delete").clicked() {
                delete = Some(name.clone());
            }
        });
    }
    if let Some(n) = load {
        match config::load_preset(&n) {
            Ok(v) => {
                app.cfg.view = v;
                app.preset_name = n.clone();
                app.maximized = None;
                for s in &mut app.scopes {
                    s.arm();
                }
                app.message(format!("Preset loaded: {n}"));
            }
            Err(e) => app.message(format!("Preset error: {e}")),
        }
    }
    if let Some(n) = delete {
        match config::delete_preset(&n) {
            Ok(()) => app.message(format!("Preset deleted: {n}")),
            Err(e) => app.message(format!("Delete failed: {e}")),
        }
        app.presets = config::list_presets();
    }
    ui.separator();
    ui.heading("Settings file");
    ui.label(RichText::new(app.cfg_path.display().to_string()).small().weak());
    ui.horizontal(|ui| {
        if ui.button("Save now").clicked() {
            app.save_config();
        }
        if ui.button("Reload").clicked() {
            match config::load_config(&app.cfg_path, app.opts.low_power) {
                Ok(c) => {
                    app.cfg = c;
                    app.message("Settings reloaded; press Apply in Audio to reopen devices");
                }
                Err(e) => app.message(format!("Reload failed: {e}")),
            }
        }
        if ui.button("Reset view to defaults").clicked() {
            app.cfg.view = config::ViewConfig::for_platform(app.opts.low_power);
        }
    });
}

fn help_tab(ui: &mut Ui) {
    ui.heading("Keyboard");
    egui::Grid::new("keys").num_columns(2).striped(true).show(ui, |ui| {
        for (k, d) in [
            ("Tab / H / F1", "show / hide this panel"),
            ("F / F11", "toggle full screen"),
            ("Space", "freeze / run"),
            ("1 … 8", "select scope"),
            ("Enter / Z", "maximize selected scope / restore"),
            ("Esc", "restore grid, then hide panel"),
            ("← →", "time per division"),
            ("↑ ↓", "units per division (gain)"),
            ("PgUp / PgDn", "vertical offset"),
            ("[ ]", "trigger level"),
            ("E", "trigger edge"),
            ("T", "trigger mode Auto > Normal > Single"),
            ("S", "single shot on all scopes (re-arm)"),
            ("R", "re-arm selected scope"),
            ("C", "AC / DC coupling"),
            ("M", "mode Y-T > XY > Overlay"),
            ("L", "cycle layouts 1/2/4/6/8"),
            ("G / O / P", "grid / glow / persistence"),
            ("D", "fade-out when the signal stops"),
            ("Ctrl+S", "save settings"),
            ("Ctrl+Q", "quit"),
        ] {
            ui.label(RichText::new(k).monospace());
            ui.label(d);
            ui.end_row();
        }
    });
    ui.separator();
    ui.heading("Mouse / touch");
    ui.label("Tap a scope to select it, double-tap to maximize or restore.");
    ui.label("Wheel: time base. Ctrl+wheel: gain. Shift+wheel: offset.");
    ui.label("The menu button at the top centre opens this panel.");
}
