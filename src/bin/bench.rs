//! Headless CPU benchmark of the per-frame work: acquisition (trigger, coupling,
//! downsampling), geometry building, egui painting and tessellation.
//! GPU time is not included; run `rscope --test-signal --stats` for the full picture.
//!
//! Usage: rscope-bench [WIDTH HEIGHT] [FRAMES]

use std::time::Instant;

use egui::{Pos2, RawInput, Rect, vec2};
use rscope::audio::testsignal::Generator;
use rscope::config::{self, DisplayConfig, Mode, Source, ViewConfig};
use rscope::dsp::History;
use rscope::dsp::scope::ScopeState;
use rscope::render::{self, ScopeRender};

const SR: u32 = 48_000;
const CH: usize = 8;

struct Case {
    name: &'static str,
    display: DisplayConfig,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (w, h) = if args.len() >= 2 {
        (args[0].parse().unwrap_or(1920.0), args[1].parse().unwrap_or(1080.0))
    } else {
        (1920.0f32, 1080.0f32)
    };
    let frames: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(300);

    let mut pi = DisplayConfig::for_platform(true);
    pi.show_stats = false;
    let mut desk = DisplayConfig::for_platform(false);
    desk.show_stats = false;
    let mut heavy = desk.clone();
    heavy.persistence = true;
    heavy.persistence_frames = 8;
    let cases = [
        Case {
            name: "pi-default (no AA/glow/persist)",
            display: pi,
        },
        Case {
            name: "desktop (AA + glow)",
            display: desk,
        },
        Case {
            name: "AA + glow + persistence x8",
            display: heavy,
        },
    ];

    println!("rscope-bench: {w}x{h}, {frames} frames per case, {SR} Hz, {CH} ch test signal, 60 fps feed");
    println!(
        "{:<34} {:>6} {:>10} {:>10} {:>10} {:>10}",
        "case", "scopes", "dsp+geom", "paint+tess", "total", "p99 total"
    );
    for case in &cases {
        for n in [1usize, 2, 4, 8] {
            for (label, setup) in [("Y-T 1ms/div", 0u8), ("mixed modes", 1u8)] {
                let r = run(case, n, setup, w, h, frames);
                println!(
                    "{:<34} {:>6} {:>8.3}ms {:>8.3}ms {:>8.3}ms {:>8.3}ms  {label}",
                    case.name, n, r.0, r.1, r.2, r.3
                );
            }
        }
    }
}

fn run(case: &Case, n: usize, setup: u8, w: f32, h: f32, frames: usize) -> (f64, f64, f64, f64) {
    let mut view = ViewConfig::for_platform(true);
    view.display = case.display.clone();
    view.layout.count = n;
    for (i, s) in view.scopes.iter_mut().enumerate() {
        if setup == 1 {
            match i % 4 {
                0 => {}
                1 => {
                    s.mode = Mode::XY;
                    s.source = Source::Pair(0, 1);
                }
                2 => {
                    s.mode = Mode::Overlay;
                    s.overlay_mask = 0b1111;
                    s.time_per_div = 0.005;
                }
                _ => s.time_per_div = 0.0001, // zoomed in: polyline path
            }
        }
    }
    let mut hist = History::new(CH, SR as usize * 4);
    let mut generator = Generator::new(SR, CH);
    let block = (SR / 60) as usize;
    let mut buf = vec![0.0f32; block * CH];
    // Pre-fill one second.
    for _ in 0..60 {
        generator.fill(&mut buf);
        hist.push_interleaved(&buf);
    }
    let mut scopes: Vec<ScopeState> = (0..n).map(|_| ScopeState::new()).collect();
    let mut renders: Vec<ScopeRender> = (0..n).map(|_| ScopeRender::default()).collect();
    let ctx = egui::Context::default();
    ctx.tessellation_options_mut(|o| o.feathering = view.display.antialias);
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
    let (cols, rows) = view.layout.grid(w / h);
    let cw = w / cols as f32;
    let chh = h / rows as f32;

    let mut dsp = Vec::with_capacity(frames);
    let mut paint = Vec::with_capacity(frames);
    for _ in 0..frames {
        generator.fill(&mut buf);
        hist.push_interleaved(&buf);
        let t0 = Instant::now();
        let rects: Vec<Rect> = (0..n)
            .map(|i| {
                Rect::from_min_size(
                    Pos2::new((i % cols) as f32 * cw, (i / cols) as f32 * chh),
                    vec2(cw, chh),
                )
            })
            .collect();
        for i in 0..n {
            scopes[i].process(&hist, &view.scopes[i], SR as f32, hist.written(), false);
            let area = render::plot_area(rects[i], true);
            renders[i].update(&scopes[i], &view.scopes[i], &view.display, area.width() as usize);
        }
        let t1 = Instant::now();
        let input = RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| {
            let p = ui.painter().clone();
            for i in 0..n {
                renders[i].paint(&p, rects[i], &view.scopes[i], &view.display, &scopes[i], false, false);
            }
        });
        let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
        std::hint::black_box(&prims);
        let t2 = Instant::now();
        dsp.push((t1 - t0).as_secs_f64() * 1000.0);
        paint.push((t2 - t1).as_secs_f64() * 1000.0);
    }
    // Ignore warm-up.
    let skip = frames / 10;
    let mean = |v: &[f64]| v[skip..].iter().sum::<f64>() / (v.len() - skip) as f64;
    let mut total: Vec<f64> = dsp.iter().zip(&paint).map(|(a, b)| a + b).skip(skip).collect();
    total.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p99 = total[(total.len() as f64 * 0.99) as usize - 1];
    let _ = config::MAX_SCOPES;
    (mean(&dsp), mean(&paint), mean(&dsp) + mean(&paint), p99)
}
