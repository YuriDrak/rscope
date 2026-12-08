use rscope::config;
use rscope::ui::{Options, ScopeApp};

const USAGE: &str = "\
rscope - real-time audio oscilloscope

USAGE: rscope [OPTIONS]

OPTIONS:
  -c, --config <FILE>   settings file (default ~/.config/rscope/config.toml)
  -w, --windowed        start in a window instead of full screen
      --test-signal     use the built-in 8-channel test signal
      --scopes <N>      number of scopes to show (1-8)
      --low-power       Raspberry Pi defaults (30 fps, no glow/persistence/AA)
      --high-power      desktop defaults even on a Pi
      --stats           print fps and frame cost once per second
      --run-for <SEC>   quit after SEC seconds (benchmarking)
      --list-devices    print audio hosts and devices, then exit
      --panel [TAB]     open the settings panel at start (audio|scopes|display|presets|help)
      --screenshot <FILE> <SEC>  save a PNG of the window after SEC seconds
      --gles2-shaders   force GLSL ES 1.00 shaders (GLES 2.0 drivers without sRGB)
  -h, --help            this help

ENVIRONMENT:
  RUST_LOG=info         log details (e.g. which GL context was created)
  RSCOPE_LOW_POWER=1    same as --low-power
";

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let mut opts = Options {
        low_power: config::detect_low_power(),
        ..Default::default()
    };
    let mut gles2_shaders = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-c" | "--config" => opts.config_path = args.next().map(Into::into),
            "-w" | "--windowed" => opts.windowed = true,
            "--test-signal" => opts.test_signal = true,
            "--scopes" => opts.scopes = args.next().and_then(|v| v.parse().ok()),
            "--low-power" => opts.low_power = true,
            "--high-power" => opts.low_power = false,
            "--stats" => opts.print_stats = true,
            "--run-for" => opts.run_for = args.next().and_then(|v| v.parse().ok()),
            "--gles2-shaders" => gles2_shaders = true,
            "--panel" => {
                opts.panel = true;
                if let Some(t) = std::env::args()
                    .skip_while(|x| x != "--panel")
                    .nth(1)
                    .filter(|t| !t.starts_with('-'))
                {
                    opts.panel_tab = Some(t);
                    args.next();
                }
            }
            "--screenshot" => {
                opts.screenshot = args.next().map(Into::into);
                opts.screenshot_after = args.next().and_then(|v| v.parse().ok()).unwrap_or(2.0);
            }
            "--list-devices" => {
                list_devices();
                return;
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                return;
            }
            other => {
                eprintln!("unknown option {other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    // VSync preference is read from the config before the window exists.
    let vsync = opts
        .config_path
        .clone()
        .unwrap_or_else(config::default_config_path)
        .exists()
        .then(|| {
            let p = opts.config_path.clone().unwrap_or_else(config::default_config_path);
            config::load_config(&p, opts.low_power)
                .ok()
                .map(|c| c.view.display.vsync)
        })
        .flatten()
        .unwrap_or(true);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("rscope")
        .with_app_id("rscope")
        .with_inner_size([1280.0, 720.0])
        .with_min_inner_size([320.0, 240.0]);
    if !opts.windowed {
        viewport = viewport.with_fullscreen(true).with_decorations(false);
    }
    if opts.run_for.is_some() {
        // Benchmark/test runs: do not grab keyboard focus from whatever the user is typing in.
        viewport = viewport.with_active(false);
    }
    let mut native = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        persist_window: false,
        ..Default::default()
    };
    native.glow_options.vsync = vsync;
    if gles2_shaders {
        native.glow_options.shader_version = Some(eframe::egui_glow::ShaderVersion::Es100);
    }

    let result = eframe::run_native(
        "rscope",
        native,
        Box::new(move |cc| {
            if let Some(gl) = cc.gl.as_ref() {
                use eframe::glow::HasContext;
                // SAFETY: plain glGetString queries on the current context.
                let (ver, renderer) = unsafe {
                    (
                        gl.get_parameter_string(eframe::glow::VERSION),
                        gl.get_parameter_string(eframe::glow::RENDERER),
                    )
                };
                log::info!("GL context: {ver} on {renderer}");
                println!("GL: {ver} / {renderer}");
            }
            Ok(Box::new(ScopeApp::new(cc, opts)))
        }),
    );
    if let Err(e) = result {
        eprintln!("rscope: {e}");
        std::process::exit(1);
    }
}

fn list_devices() {
    for host in rscope::audio::available_hosts() {
        println!("== {host}");
        match rscope::audio::enumerate(&host) {
            Ok(list) => {
                for d in &list.inputs {
                    println!("  in  {:<50} {:>2} ch  {}", d.id, d.max_channels, d.name);
                }
                for d in &list.outputs {
                    println!("  out {:<50} {:>2} ch  {}", d.id, d.max_channels, d.name);
                }
            }
            Err(e) => println!("  error: {e}"),
        }
    }
}
