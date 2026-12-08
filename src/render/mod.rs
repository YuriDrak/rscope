//! Trace and graticule rendering.
//!
//! Geometry is built on the CPU into egui meshes and drawn by egui_glow with
//! a GLSL ES 1.00 shader on OpenGL ES 2.0 contexts. Main choices for speed:
//!
//! * When a column covers more than ~1.5 samples, the trace is drawn as a
//!   min/max *band*: one quad strip, 2 (or 4 with anti-aliasing) vertices per
//!   pixel column, whatever the time base. Peaks are never lost.
//! * When zoomed in, samples (or interpolated points) are drawn as an egui
//!   polyline, so there are at most about one point per pixel.
//! * Glow is the same geometry drawn wider with additive colour (premultiplied
//!   colour with alpha 0), so it costs extra vertices but no extra passes or FBOs.
//! * Persistence keeps the last N geometries (in signal units, reused buffers)
//!   and redraws them with decaying brightness.

use std::time::Instant;

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

use crate::config::{DisplayConfig, DrawStyle, MAX_TRACES, Mode, Rgba, ScopeConfig};
use crate::dsp::downsample::{self, Interp};
use crate::dsp::scope::{MARGIN, ScopeState, TrigStatus};

pub const HDIV: f32 = 10.0;
pub const VDIV: f32 = 8.0;
/// Maximum points drawn in XY mode per trace.
pub const XY_MAX_POINTS: usize = 4096;

pub fn color(c: Rgba) -> Color32 {
    let [r, g, b, a] = c.0;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// Premultiplied colour scaled by `k`, with alpha forced to 0 (additive blending).
fn additive(c: Color32, k: f32) -> Color32 {
    let k = k.clamp(0.0, 1.0);
    Color32::from_rgba_premultiplied(
        (c.r() as f32 * k) as u8,
        (c.g() as f32 * k) as u8,
        (c.b() as f32 * k) as u8,
        0,
    )
}

/// Colour scaled by `k` including alpha (normal "dimmer" blending).
fn dim(c: Color32, k: f32) -> Color32 {
    c.gamma_multiply(k.clamp(0.0, 1.0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GeomKind {
    /// `pts[c] = [min, max]` for each pixel column.
    #[default]
    Band,
    /// `pts[i] = [x (0..1 of width), value]`, joined by lines.
    Line,
    /// Same as Line but drawn as dots.
    Dots,
    /// `pts[i] = [x value, y value]` (XY mode).
    Xy,
}

#[derive(Clone, Default)]
pub struct TraceGeom {
    pub kind: GeomKind,
    pub pts: Vec<[f32; 2]>,
    pub color: Color32,
}

impl TraceGeom {
    fn copy_from(&mut self, o: &TraceGeom) {
        self.kind = o.kind;
        self.color = o.color;
        self.pts.clear();
        self.pts.extend_from_slice(&o.pts);
    }
}

/// Per-scope render state (reused every frame).
#[derive(Default)]
pub struct ScopeRender {
    pub geoms: Vec<TraceGeom>,
    pub n: usize,
    afterimages: Vec<Vec<TraceGeom>>,
    after_n: Vec<usize>,
    after_head: usize,
    after_count: usize,
    last_gen: u64,
    last_cols: usize,
    tmp: Vec<f32>,
    tmp2: Vec<[f32; 2]>,
    /// Vertices emitted last frame (for statistics).
    pub vertices: usize,
    /// Last waveform that carried signal, kept for the fade-out.
    ghost: Vec<TraceGeom>,
    ghost_n: usize,
    ghost_gen: u64,
    ghost_time: Option<Instant>,
}

/// The fade starts only after the signal has been gone this long (avoids flicker).
const FADE_GRACE_S: f32 = 0.1;

/// Phosphor-like decay: 1 during the grace period, then exponential, 0 after `fade_ms`.
pub fn fade_curve(age_s: f32, fade_ms: f32) -> f32 {
    let t = age_s - FADE_GRACE_S;
    let total = fade_ms * 0.001;
    if t <= 0.0 {
        1.0
    } else if t >= total {
        0.0
    } else {
        (-4.0 * t / total).exp()
    }
}

impl ScopeRender {
    pub fn clear_persistence(&mut self) {
        self.after_count = 0;
    }

    /// Rebuilds geometry if the scope data or the size changed.
    pub fn update(&mut self, st: &ScopeState, cfg: &ScopeConfig, disp: &DisplayConfig, cols: usize) {
        let cols = cols.max(2);
        if st.generation == self.last_gen && cols == self.last_cols && self.n == st.n_traces.min(MAX_TRACES) {
            // Colours may still change.
            self.apply_colors(cfg, disp, st);
            return;
        }
        // Push the previous image into the persistence ring.
        if disp.persistence && self.n > 0 && cols == self.last_cols {
            let slots = disp.persistence_frames as usize;
            if self.afterimages.len() != slots {
                self.afterimages.resize_with(slots, Vec::new);
                self.after_n.resize(slots, 0);
                self.after_head = 0;
                self.after_count = 0;
            }
            let slot = &mut self.afterimages[self.after_head];
            if slot.len() < self.n {
                slot.resize_with(self.n, TraceGeom::default);
            }
            for (dst, src) in slot.iter_mut().zip(&self.geoms[..self.n]) {
                dst.copy_from(src);
            }
            self.after_n[self.after_head] = self.n;
            self.after_head = (self.after_head + 1) % slots;
            self.after_count = (self.after_count + 1).min(slots);
        } else if !disp.persistence || cols != self.last_cols {
            self.after_count = 0;
        }
        if cols != self.last_cols {
            self.ghost_time = None; // geometry no longer matches the area
        }
        self.last_gen = st.generation;
        self.last_cols = cols;

        let n = st.n_traces.min(MAX_TRACES);
        if self.geoms.len() < MAX_TRACES {
            self.geoms.resize_with(MAX_TRACES, TraceGeom::default);
        }
        self.n = 0;
        if st.window == 0 || st.traces[0].len() < st.window + 2 * MARGIN + 1 {
            return;
        }
        self.n = n;

        if cfg.mode == Mode::XY {
            let g = &mut self.geoms[0];
            g.kind = GeomKind::Xy;
            g.pts.clear();
            let (xs, ys) = (&st.traces[0], &st.traces[1]);
            let stride = downsample::xy_stride(st.window, XY_MAX_POINTS);
            let mut i = MARGIN;
            while i < MARGIN + st.window {
                g.pts.push([xs[i], ys[i]]);
                i += stride;
            }
            self.n = 1;
            self.apply_colors(cfg, disp, st);
            return;
        }

        let w = st.window as f64;
        let spp = w / cols as f64;
        let start = MARGIN as f64 + st.frac;
        for k in 0..n {
            let src = &st.traces[k];
            let g = &mut self.geoms[k];
            g.pts.clear();
            if spp > 1.5 {
                // Peak-preserving min/max per column.
                downsample::minmax_columns(src, start, spp, cols, &mut self.tmp2);
                g.pts.extend_from_slice(&self.tmp2);
                g.kind = if cfg.style == DrawStyle::Dots {
                    GeomKind::Dots
                } else {
                    GeomKind::Band
                };
                if g.kind == GeomKind::Dots {
                    // Convert columns into dots at min and max.
                    let cols_f = cols as f32;
                    let band = std::mem::take(&mut g.pts);
                    for (c, mm) in band.iter().enumerate() {
                        let x = (c as f32 + 0.5) / cols_f;
                        g.pts.push([x, mm[0]]);
                        if mm[1] != mm[0] {
                            g.pts.push([x, mm[1]]);
                        }
                    }
                    self.tmp2 = band;
                }
            } else if cfg.style == DrawStyle::Dots {
                // One dot per real sample.
                g.kind = GeomKind::Dots;
                let first = (st.frac).ceil() as usize;
                let mut i = first;
                while (i as f64) <= w + st.frac {
                    let x = ((i as f64 - st.frac) / w) as f32;
                    g.pts.push([x, src[MARGIN + i]]);
                    i += 1;
                }
            } else {
                g.kind = GeomKind::Line;
                match cfg.interp {
                    Interp::Sinc => {
                        // One reconstructed point per pixel column (plus 1).
                        let step = w / cols as f64;
                        downsample::resample(src, start, step, cols + 1, Interp::Sinc, &mut self.tmp);
                        for (c, v) in self.tmp.iter().enumerate() {
                            g.pts.push([c as f32 / cols as f32, *v]);
                        }
                    }
                    Interp::Linear | Interp::Step => {
                        // Real samples, from the one just before the left edge to just after the right edge.
                        let i0 = st.frac.floor() as isize;
                        let i1 = (w + st.frac).ceil() as isize + 1;
                        let mut prev: Option<f32> = None;
                        for i in i0..=i1 {
                            let idx = (MARGIN as isize + i).clamp(0, src.len() as isize - 1) as usize;
                            let x = ((i as f64 - st.frac) / w) as f32;
                            let v = src[idx];
                            if cfg.interp == Interp::Step
                                && let Some(p) = prev
                            {
                                g.pts.push([x, p]);
                            }
                            g.pts.push([x, v]);
                            prev = Some(v);
                        }
                    }
                }
            }
        }
        self.apply_colors(cfg, disp, st);
    }

    fn apply_colors(&mut self, cfg: &ScopeConfig, disp: &DisplayConfig, st: &ScopeState) {
        for k in 0..self.n {
            self.geoms[k].color = trace_color(cfg, disp, st, k);
        }
    }

    /// Draws the scope: background, graticule, persistence, glow, traces, labels.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        p: &Painter,
        rect: Rect,
        cfg: &ScopeConfig,
        disp: &DisplayConfig,
        st: &ScopeState,
        selected: bool,
        maximized: bool,
    ) {
        let p = p.with_clip_rect(rect);
        p.rect_filled(rect, 0.0, color(disp.background));
        let area = plot_area(rect, disp.show_labels);
        if disp.show_grid {
            paint_grid(&p, area, color(disp.grid_color), cfg.mode == Mode::XY);
        }
        let map = Mapper::new(area, cfg);
        let mut mesh = Mesh::default();
        let lw = disp.line_width;
        let aa = disp.antialias;

        // Fade-out: remember the last waveform with signal; when the signal stops, either the
        // held trace itself (Normal mode) or that remembered copy (Auto mode, which already
        // shows the flat line) fades away. Freeze and finished Single shots never fade.
        let mut main_k = 1.0f32;
        let mut ghost_k = 0.0f32;
        let threshold = 10f32.powf(disp.fade_threshold_db / 20.0);
        if disp.fade_out && st.status != TrigStatus::Stopped {
            if self.n > 0 && st.generation != self.ghost_gen && st.pk_pk > threshold {
                if self.ghost.len() < self.n {
                    self.ghost.resize_with(self.n, TraceGeom::default);
                }
                for (dst, src) in self.ghost.iter_mut().zip(&self.geoms[..self.n]) {
                    dst.copy_from(src);
                }
                self.ghost_n = self.n;
                self.ghost_gen = st.generation;
                self.ghost_time = Some(Instant::now());
            }
            if let Some(t) = self.ghost_time {
                let k = fade_curve(t.elapsed().as_secs_f32(), disp.fade_out_ms);
                if st.generation == self.ghost_gen {
                    main_k = k;
                } else {
                    ghost_k = k;
                }
            }
        }
        if ghost_k > 0.01 {
            for g in &self.ghost[..self.ghost_n] {
                if disp.glow {
                    emit(
                        &mut mesh,
                        &p,
                        &map,
                        g,
                        lw + 4.0,
                        additive(g.color, 0.25 * disp.glow_intensity * ghost_k),
                        false,
                    );
                }
                emit(&mut mesh, &p, &map, g, lw, dim(g.color, ghost_k), false);
            }
        }

        // Persistence (oldest first, dimmer).
        if disp.persistence && self.after_count > 0 {
            let slots = self.afterimages.len();
            for age in (1..=self.after_count).rev() {
                let idx = (self.after_head + slots - age) % slots;
                let k = disp.persistence_decay.powi(age as i32);
                for g in &self.afterimages[idx][..self.after_n[idx]] {
                    emit(&mut mesh, &p, &map, g, lw, dim(g.color, k * 0.8), false);
                }
            }
        }
        // Glow: two wide additive passes.
        let n = if main_k > 0.01 { self.n } else { 0 };
        if disp.glow {
            let gi = disp.glow_intensity * main_k;
            for g in &self.geoms[..n] {
                emit(&mut mesh, &p, &map, g, lw + 6.0, additive(g.color, 0.18 * gi), false);
                emit(&mut mesh, &p, &map, g, lw + 2.5, additive(g.color, 0.35 * gi), false);
            }
        }
        for g in &self.geoms[..n] {
            let c = if main_k < 1.0 { dim(g.color, main_k) } else { g.color };
            emit(&mut mesh, &p, &map, g, lw, c, aa);
        }
        self.vertices = mesh.vertices.len();
        if !mesh.is_empty() {
            p.add(Shape::mesh(mesh));
        }

        if disp.show_labels {
            paint_labels(&p, rect, area, cfg, disp, st, &map, self);
        }
        if selected && !maximized {
            p.rect_stroke(
                rect.shrink(1.0),
                0.0,
                Stroke::new(1.0, dim(color(disp.text_color), 0.6)),
                egui::StrokeKind::Inside,
            );
        }
    }
}

pub fn trace_color(cfg: &ScopeConfig, disp: &DisplayConfig, st: &ScopeState, k: usize) -> Color32 {
    if cfg.mode == Mode::Overlay {
        let ch = match st.sel[k] {
            crate::dsp::scope::TraceSel::Channel(c) => c,
            crate::dsp::scope::TraceSel::Mix(_) => k,
        };
        return color(disp.palette[ch % 8]);
    }
    color(cfg.colors[k.min(1)])
}

/// Leaves room for the labels at the top and bottom.
pub fn plot_area(rect: Rect, labels: bool) -> Rect {
    if labels && rect.height() > 120.0 {
        Rect::from_min_max(rect.min + vec2(4.0, 18.0), rect.max - vec2(4.0, 18.0))
    } else {
        rect.shrink(2.0)
    }
}

/// Signal units → screen coordinates.
pub struct Mapper {
    area: Rect,
    cx: f32,
    cy: f32,
    /// Pixels per signal unit, vertical.
    ky: f32,
    /// Pixels per signal unit in XY mode (square).
    kxy: f32,
    off_px: f32,
}

impl Mapper {
    pub fn new(area: Rect, cfg: &ScopeConfig) -> Self {
        let div_h = area.height() / VDIV;
        let div_w = area.width() / HDIV;
        let upd = cfg.units_per_div.max(1e-6);
        Self {
            area,
            cx: area.center().x,
            cy: area.center().y,
            ky: div_h / upd,
            kxy: div_h.min(div_w) / upd,
            off_px: cfg.offset_div * div_h,
        }
    }
    #[inline]
    pub fn y(&self, v: f32) -> f32 {
        self.cy - v * self.ky - self.off_px
    }
    #[inline]
    pub fn x(&self, t: f32) -> f32 {
        self.area.left() + t * self.area.width()
    }
    #[inline]
    pub fn xy(&self, a: f32, b: f32) -> Pos2 {
        pos2(self.cx + a * self.kxy, self.cy - b * self.kxy - self.off_px)
    }
}

/// Appends the geometry of one trace to `mesh` (or to the painter for polylines).
fn emit(mesh: &mut Mesh, p: &Painter, map: &Mapper, g: &TraceGeom, width: f32, col: Color32, aa: bool) {
    if g.pts.is_empty() {
        return;
    }
    let hw = width * 0.5;
    match g.kind {
        GeomKind::Band => {
            let cols = g.pts.len();
            let colw = map.area.width() / cols as f32;
            let feather = if aa { 1.0 } else { 0.0 };
            let clear = Color32::TRANSPARENT;
            let per = if aa { 4 } else { 2 };
            mesh.reserve_vertices(cols * per);
            mesh.reserve_triangles((cols - 1) * (per - 1) * 2);
            let base = mesh.vertices.len() as u32;
            for (c, mm) in g.pts.iter().enumerate() {
                let x = map.area.left() + (c as f32 + 0.5) * colw;
                let top = map.y(mm[1]) - hw;
                let bot = map.y(mm[0]) + hw;
                if aa {
                    push_v(mesh, x, top - feather, clear);
                }
                push_v(mesh, x, top, col);
                push_v(mesh, x, bot, col);
                if aa {
                    push_v(mesh, x, bot + feather, clear);
                }
            }
            for c in 0..cols as u32 - 1 {
                let a = base + c * per as u32;
                let b = a + per as u32;
                for s in 0..per as u32 - 1 {
                    mesh.add_triangle(a + s, a + s + 1, b + s);
                    mesh.add_triangle(a + s + 1, b + s + 1, b + s);
                }
            }
        }
        GeomKind::Dots => {
            let r = hw.max(0.75);
            mesh.reserve_vertices(g.pts.len() * 4);
            mesh.reserve_triangles(g.pts.len() * 2);
            for pt in &g.pts {
                let x = map.x(pt[0]);
                let y = map.y(pt[1]);
                quad(mesh, x - r, y - r, x + r, y + r, col);
            }
        }
        GeomKind::Line => {
            let pts: Vec<Pos2> = g.pts.iter().map(|pt| pos2(map.x(pt[0]), map.y(pt[1]))).collect();
            if aa {
                p.add(Shape::line(pts, Stroke::new(width, col)));
            } else {
                thick_polyline(mesh, &pts, hw, col);
            }
        }
        GeomKind::Xy => {
            let pts: Vec<Pos2> = g.pts.iter().map(|pt| map.xy(pt[0], pt[1])).collect();
            if aa {
                p.add(Shape::line(pts, Stroke::new(width, col)));
            } else {
                thick_polyline(mesh, &pts, hw, col);
            }
        }
    }
}

#[inline]
fn push_v(mesh: &mut Mesh, x: f32, y: f32, color: Color32) {
    mesh.vertices.push(Vertex {
        pos: pos2(x, y),
        uv: WHITE_UV,
        color,
    });
}

fn quad(mesh: &mut Mesh, x0: f32, y0: f32, x1: f32, y1: f32, c: Color32) {
    let i = mesh.vertices.len() as u32;
    push_v(mesh, x0, y0, c);
    push_v(mesh, x1, y0, c);
    push_v(mesh, x1, y1, c);
    push_v(mesh, x0, y1, c);
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
}

/// Cheap thick polyline without anti-aliasing: one quad per segment (no joins);
/// adequate for thin oscilloscope traces and much cheaper than a full tessellation.
fn thick_polyline(mesh: &mut Mesh, pts: &[Pos2], hw: f32, c: Color32) {
    if pts.len() < 2 {
        return;
    }
    mesh.reserve_vertices((pts.len() - 1) * 4);
    mesh.reserve_triangles((pts.len() - 1) * 2);
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let d = b - a;
        let len = d.length();
        if len < 1e-3 {
            continue;
        }
        // Extend each segment by hw along its direction so joints overlap.
        let dir = d / len;
        let n = vec2(-dir.y, dir.x) * hw;
        let a = a - dir * (hw * 0.5);
        let b = b + dir * (hw * 0.5);
        let i = mesh.vertices.len() as u32;
        mesh.vertices.push(Vertex {
            pos: a + n,
            uv: WHITE_UV,
            color: c,
        });
        mesh.vertices.push(Vertex {
            pos: b + n,
            uv: WHITE_UV,
            color: c,
        });
        mesh.vertices.push(Vertex {
            pos: b - n,
            uv: WHITE_UV,
            color: c,
        });
        mesh.vertices.push(Vertex {
            pos: a - n,
            uv: WHITE_UV,
            color: c,
        });
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i, i + 2, i + 3);
    }
}

pub fn paint_grid(p: &Painter, area: Rect, col: Color32, xy: bool) {
    let faint = dim(col, 0.45);
    let mut mesh = Mesh::default();
    let dw = area.width() / HDIV;
    let dh = area.height() / VDIV;
    for i in 0..=HDIV as i32 {
        let x = (area.left() + i as f32 * dw).round() + 0.5;
        let c = if i == 5 { col } else { faint };
        quad(&mut mesh, x - 0.5, area.top(), x + 0.5, area.bottom(), c);
    }
    for j in 0..=VDIV as i32 {
        let y = (area.top() + j as f32 * dh).round() + 0.5;
        let c = if j == 4 { col } else { faint };
        quad(&mut mesh, area.left(), y - 0.5, area.right(), y + 0.5, c);
    }
    // Minor ticks on the centre axes (5 per division).
    let (cx, cy) = (area.center().x, area.center().y);
    for i in 0..(HDIV as i32 * 5) {
        let x = area.left() + i as f32 * dw / 5.0;
        quad(&mut mesh, x - 0.5, cy - 3.0, x + 0.5, cy + 3.0, col);
    }
    for j in 0..(VDIV as i32 * 5) {
        let y = area.top() + j as f32 * dh / 5.0;
        quad(&mut mesh, cx - 3.0, y - 0.5, cx + 3.0, y + 0.5, col);
    }
    let _ = xy;
    p.add(Shape::mesh(mesh));
}

pub fn fmt_time(s: f32) -> String {
    let a = s.abs();
    if a >= 1.0 {
        format!("{s:.3} s")
    } else if a >= 1e-3 {
        format!("{:.3} ms", s * 1e3)
    } else {
        format!("{:.1} µs", s * 1e6)
    }
    .replace(".000", "")
    .replace(".00 ", " ")
}

pub fn fmt_units(v: f32) -> String {
    let a = v.abs();
    if a == 0.0 {
        "0".to_string()
    } else if a >= 1.0 {
        format!("{v:.2}")
    } else if a >= 0.01 {
        format!("{v:.3}")
    } else {
        format!("{v:.1e}")
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_labels(
    p: &Painter,
    rect: Rect,
    area: Rect,
    cfg: &ScopeConfig,
    disp: &DisplayConfig,
    st: &ScopeState,
    map: &Mapper,
    r: &ScopeRender,
) {
    let tc = color(disp.text_color);
    let font = FontId::monospace(12.0);
    let mode = match cfg.mode {
        Mode::YT => "Y-T",
        Mode::XY => "XY",
        Mode::Overlay => "OVL",
    };
    let src = match cfg.source {
        crate::config::Source::Channel(c) => format!("ch{}", c + 1),
        crate::config::Source::Pair(a, b) => format!("ch{}/{}", a + 1, b + 1),
        crate::config::Source::Mix(_) => "mix".to_string(),
    };
    let coupling = match cfg.coupling {
        crate::dsp::Coupling::Ac => "AC",
        crate::dsp::Coupling::Dc => "DC",
    };
    p.text(
        rect.left_top() + vec2(6.0, 2.0),
        Align2::LEFT_TOP,
        format!("{}  {mode} {src} {coupling}", cfg.name),
        font.clone(),
        tc,
    );

    // Trigger status, coloured.
    let (status_col, status) = if cfg.mode == Mode::XY {
        (tc, "XY".to_string())
    } else {
        let c = match st.status {
            crate::dsp::scope::TrigStatus::Triggered => Color32::from_rgb(80, 220, 120),
            crate::dsp::scope::TrigStatus::Auto => Color32::from_rgb(230, 200, 80),
            crate::dsp::scope::TrigStatus::Stopped => Color32::from_rgb(240, 90, 90),
            _ => Color32::from_rgb(150, 160, 255),
        };
        let edge = if cfg.trigger.edge == crate::dsp::Edge::Rising {
            "↑"
        } else {
            "↓"
        };
        let mode = match cfg.trigger.mode {
            crate::dsp::TriggerMode::Auto => "A",
            crate::dsp::TriggerMode::Normal => "N",
            crate::dsp::TriggerMode::Single => "S",
        };
        (
            c,
            format!("{mode} {edge}{} {}", fmt_units(cfg.trigger.level), st.status.label()),
        )
    };
    p.text(
        rect.right_top() + vec2(-6.0, 2.0),
        Align2::RIGHT_TOP,
        status,
        font.clone(),
        status_col,
    );

    let bottom = if cfg.mode == Mode::XY {
        format!(
            "{}/div  win {}",
            fmt_units(cfg.units_per_div),
            fmt_time(cfg.time_per_div * HDIV)
        )
    } else {
        format!(
            "{}/div  {}/div",
            fmt_time(cfg.time_per_div),
            fmt_units(cfg.units_per_div)
        )
    };
    let left = p.layout_no_wrap(bottom, font.clone(), tc);
    let room = rect.width() - left.size().x - 24.0;
    p.galley(rect.left_bottom() + vec2(6.0, -2.0 - left.size().y), left, tc);
    // Measurements, shortened until they fit next to the scale label.
    let freq = (st.freq > 0.0 && cfg.mode != Mode::XY).then(|| format!("{:.1} Hz", st.freq));
    let candidates = [
        format!(
            "pp {}  rms {}{}",
            fmt_units(st.pk_pk),
            fmt_units(st.rms),
            freq.as_ref().map(|f| format!("  {f}")).unwrap_or_default()
        ),
        format!(
            "pp {}{}",
            fmt_units(st.pk_pk),
            freq.as_ref().map(|f| format!("  {f}")).unwrap_or_default()
        ),
        freq.clone().unwrap_or_else(|| format!("pp {}", fmt_units(st.pk_pk))),
    ];
    for text in candidates {
        let g = p.layout_no_wrap(text, font.clone(), tc);
        if g.size().x <= room {
            p.galley(rect.right_bottom() + vec2(-6.0 - g.size().x, -2.0 - g.size().y), g, tc);
            break;
        }
    }

    if cfg.mode != Mode::XY {
        // Trigger level marker on the right edge, position marker on the top edge.
        let y = map.y(cfg.trigger.level).clamp(area.top(), area.bottom());
        let x = area.right();
        let mk = dim(
            r.geoms.get(cfg.trigger.trace as usize).map(|g| g.color).unwrap_or(tc),
            0.9,
        );
        p.add(Shape::convex_polygon(
            vec![pos2(x, y), pos2(x - 7.0, y - 5.0), pos2(x - 7.0, y + 5.0)],
            mk,
            Stroke::NONE,
        ));
        let tx = area.left() + area.width() * cfg.trigger.position;
        p.add(Shape::convex_polygon(
            vec![
                pos2(tx, area.top() + 7.0),
                pos2(tx - 5.0, area.top()),
                pos2(tx + 5.0, area.top()),
            ],
            mk,
            Stroke::NONE,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_curve_shape() {
        assert_eq!(fade_curve(0.0, 800.0), 1.0);
        assert_eq!(fade_curve(0.09, 800.0), 1.0);
        let mid = fade_curve(0.5, 800.0);
        assert!(mid > 0.05 && mid < 0.5, "{mid}");
        assert!(fade_curve(0.3, 800.0) > fade_curve(0.6, 800.0));
        assert_eq!(fade_curve(1.0, 800.0), 0.0);
    }

    #[test]
    fn time_format() {
        assert_eq!(fmt_time(0.001), "1 ms");
        assert_eq!(fmt_time(0.0005), "500.0 µs");
        assert_eq!(fmt_time(0.02), "20 ms");
    }
}
