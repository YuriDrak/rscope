//! Audio I/O.
//!
//! A control thread ("rscope-audio") owns all cpal streams. The UI talks to it
//! with [`Command`]s and receives [`Event`]s, so slow operations (device
//! enumeration, opening ALSA devices, reconnect attempts) never stall
//! rendering. Captured samples flow through a wait-free `rtrb` ring whose
//! consumer is handed to the UI in [`Event::Started`].

pub mod callback;
pub mod testsignal;

use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, DeviceId, ErrorKind, SampleFormat, StreamConfig, SupportedBufferSize};

use callback::{InputProcessor, MAX_OUT_CHANNELS, OutputProcessor};
use testsignal::{TEST_CHANNELS, TEST_DEVICE_ID, TestStream};

/// Name of the pseudo host that provides the test signal.
pub const TEST_HOST: &str = "Test";
/// Upper bound on captured channels.
pub const MAX_IN_CHANNELS: u16 = 32;

/// Counters shared between the callbacks and the UI. All `Relaxed`: they are statistics.
#[derive(Default)]
pub struct AudioStats {
    pub callbacks: AtomicU64,
    pub in_frames: AtomicU64,
    /// Scope ring full: samples dropped because rendering fell behind.
    pub overruns: AtomicU64,
    /// Pass-through ring full (output slower than input).
    pub pt_overruns: AtomicU64,
    /// Output callback found too little data (input slower than output / startup).
    pub underruns: AtomicU64,
    /// Xruns reported by the backend (ALSA/PipeWire/JACK).
    pub backend_xruns: AtomicU64,
    /// Times the pass-through ring was trimmed to correct clock drift.
    pub drift_drops: AtomicU64,
    pub stream_errors: AtomicU64,
    pub last_in_block: AtomicU32,
    pub last_out_block: AtomicU32,
    pub in_latency_us: AtomicU32,
    pub out_latency_us: AtomicU32,
    /// Pass-through ring fill in frames.
    pub pt_fill: AtomicU32,
    /// Set by an error callback when the device went away.
    pub device_lost: AtomicBool,
}

impl AudioStats {
    pub fn reset(&self) {
        for a in [
            &self.callbacks,
            &self.in_frames,
            &self.overruns,
            &self.pt_overruns,
            &self.underruns,
            &self.backend_xruns,
            &self.drift_drops,
            &self.stream_errors,
        ] {
            a.store(0, Relaxed);
        }
    }

    pub fn total_xruns(&self) -> u64 {
        self.overruns.load(Relaxed)
            + self.underruns.load(Relaxed)
            + self.backend_xruns.load(Relaxed)
            + self.pt_overruns.load(Relaxed)
    }
}

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    /// cpal device id, "host:device" (parseable by `DeviceId::from_str`).
    pub id: String,
    pub name: String,
    pub max_channels: u16,
    /// Supported sample-rate ranges.
    pub rates: Vec<(u32, u32)>,
    /// Supported buffer-size range, if the backend reports one.
    pub buffer_range: Option<(u32, u32)>,
}

#[derive(Clone, Debug, Default)]
pub struct DeviceList {
    pub host: String,
    pub inputs: Vec<DeviceInfo>,
    pub outputs: Vec<DeviceInfo>,
}

#[derive(Clone, Debug)]
pub struct StreamRequest {
    pub input: String,
    pub output: Option<String>,
    pub sample_rate: u32,
    /// 0 = backend default.
    pub buffer_frames: u32,
    /// 0 = maximum the device offers (capped to MAX_IN_CHANNELS).
    pub channels: u16,
    pub passthrough_map: Vec<i16>,
    pub passthrough_buffer_frames: usize,
    /// Capacity of the scope ring in frames.
    pub ring_frames: usize,
    pub auto_reconnect: bool,
}

#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub input_name: String,
    pub output_name: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub out_channels: u16,
    pub in_format: String,
    pub out_format: Option<String>,
    /// Frames per callback if known.
    pub in_buffer: Option<u32>,
    pub out_buffer: Option<u32>,
    pub passthrough_buffer_frames: usize,
}

pub enum Event {
    Devices(DeviceList),
    Started(StreamInfo, rtrb::Consumer<f32>),
    Stopped,
    /// Something went wrong; human-readable.
    Error(String),
    /// The device disappeared; reconnect attempts may follow.
    Disconnected(String),
    Reconnecting,
}

pub enum Command {
    Enumerate(String),
    Start(StreamRequest),
    Stop,
    Shutdown,
}

/// UI-side handle to the control thread.
pub struct AudioEngine {
    tx: Sender<Command>,
    pub rx: Receiver<Event>,
    pub stats: Arc<AudioStats>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl AudioEngine {
    /// `wake` is called whenever an event is queued (to request a UI repaint).
    pub fn new(wake: impl Fn() + Send + 'static) -> Self {
        let (tx, crx) = channel();
        let (etx, rx) = channel();
        let stats = Arc::new(AudioStats::default());
        let st = stats.clone();
        let handle = std::thread::Builder::new()
            .name("rscope-audio".into())
            .spawn(move || Controller::new(etx, st, Box::new(wake)).run(crx))
            .expect("spawn audio control thread");
        Self {
            tx,
            rx,
            stats,
            handle: Some(handle),
        }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Host names offered in the UI, most preferred first.
pub fn available_hosts() -> Vec<String> {
    let mut v: Vec<String> = cpal::available_hosts()
        .into_iter()
        .map(|h| h.name().to_string())
        .collect();
    v.push(TEST_HOST.to_string());
    v
}

pub fn default_host_name() -> String {
    cpal::default_host().id().name().to_string()
}

fn host_by_name(name: &str) -> Option<cpal::Host> {
    let id = cpal::available_hosts()
        .into_iter()
        .find(|h| h.name().eq_ignore_ascii_case(name))?;
    cpal::host_from_id(id).ok()
}

/// Enumerates input and output devices of a host. Can take a while on ALSA.
pub fn enumerate(host_name: &str) -> Result<DeviceList, String> {
    let mut list = DeviceList {
        host: host_name.to_string(),
        ..Default::default()
    };
    if host_name.eq_ignore_ascii_case(TEST_HOST) {
        list.inputs.push(DeviceInfo {
            id: TEST_DEVICE_ID.into(),
            name: "Built-in test signal (8 ch)".into(),
            max_channels: TEST_CHANNELS,
            rates: vec![(8_000, 192_000)],
            buffer_range: Some((16, 8192)),
        });
        // Pass-through from the test signal goes to a device of the default host.
        if let Ok(d) = enumerate(&default_host_name()) {
            list.outputs = d.outputs;
        }
        return Ok(list);
    }
    let host = host_by_name(host_name).ok_or_else(|| format!("audio host {host_name} not available"))?;
    let devices = host.devices().map_err(|e| format!("{host_name}: {e}"))?;
    for dev in devices {
        let Ok(id) = dev.id() else { continue };
        if id.id().is_empty() {
            continue; // transient PipeWire stream nodes without a stable id
        }
        let name = dev
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| id.id().to_string());
        if dev.supports_input()
            && let Ok(cfgs) = dev.supported_input_configs()
        {
            let cfgs: Vec<_> = cfgs.collect();
            if !cfgs.is_empty() {
                list.inputs.push(describe(&id, &name, &cfgs));
            }
        }
        if dev.supports_output()
            && let Ok(cfgs) = dev.supported_output_configs()
        {
            let cfgs: Vec<_> = cfgs.collect();
            if !cfgs.is_empty() {
                list.outputs.push(describe(&id, &name, &cfgs));
            }
        }
    }
    Ok(list)
}

fn describe(id: &DeviceId, name: &str, cfgs: &[cpal::SupportedStreamConfigRange]) -> DeviceInfo {
    let mut rates: Vec<(u32, u32)> = cfgs
        .iter()
        .map(|c| (c.min_sample_rate(), c.max_sample_rate()))
        .collect();
    rates.sort();
    rates.dedup();
    let buffer_range = cfgs.iter().find_map(|c| match c.buffer_size() {
        SupportedBufferSize::Range { min, max } => Some((*min, *max)),
        SupportedBufferSize::Unknown => None,
    });
    DeviceInfo {
        id: id.to_string(),
        name: name.to_string(),
        max_channels: cfgs.iter().map(|c| c.channels()).max().unwrap_or(0),
        rates,
        buffer_range,
    }
}

// ---------------------------------------------------------------------------
// Control thread
// ---------------------------------------------------------------------------

enum Running {
    Cpal {
        _input: cpal::Stream,
        _output: Option<cpal::Stream>,
    },
    Test {
        _input: TestStream,
        _output: Option<cpal::Stream>,
    },
}

struct Controller {
    events: Sender<Event>,
    stats: Arc<AudioStats>,
    wake: Box<dyn Fn() + Send>,
    running: Option<Running>,
    last_request: Option<StreamRequest>,
    reconnect_at: Option<Instant>,
    /// Stall detection: callback counter and when it last moved.
    last_callbacks: u64,
    last_progress: Instant,
    last_errors: u64,
}

impl Controller {
    fn new(events: Sender<Event>, stats: Arc<AudioStats>, wake: Box<dyn Fn() + Send>) -> Self {
        Self {
            events,
            stats,
            wake,
            running: None,
            last_request: None,
            reconnect_at: None,
            last_callbacks: 0,
            last_progress: Instant::now(),
            last_errors: 0,
        }
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
        (self.wake)();
    }

    fn run(mut self, rx: Receiver<Command>) {
        loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Command::Enumerate(host)) => match enumerate(&host) {
                    Ok(list) => self.emit(Event::Devices(list)),
                    Err(e) => self.emit(Event::Error(e)),
                },
                Ok(Command::Start(req)) => {
                    self.reconnect_at = None;
                    self.start(req, false);
                }
                Ok(Command::Stop) => {
                    self.running = None;
                    self.last_request = None;
                    self.reconnect_at = None;
                    self.emit(Event::Stopped);
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.watchdog();
        }
        self.running = None;
    }

    /// Detects lost devices and retries opening them.
    fn watchdog(&mut self) {
        let errors = self.stats.stream_errors.load(Relaxed);
        if errors != self.last_errors {
            log::warn!(
                "audio backend reported {} stream error(s)",
                errors.wrapping_sub(self.last_errors)
            );
            self.last_errors = errors;
        }
        // Some backends (e.g. PipeWire when a node is removed) just stop calling back
        // instead of reporting an error: treat a stall of 1.5 s as a lost device.
        if self.running.is_some() {
            let cb = self.stats.callbacks.load(Relaxed);
            if cb != self.last_callbacks {
                self.last_callbacks = cb;
                self.last_progress = Instant::now();
            } else if self.last_progress.elapsed() > Duration::from_millis(1500) {
                log::warn!("no audio callbacks for 1.5 s: assuming the device is gone");
                self.stats.device_lost.store(true, Relaxed);
            }
        }
        if self.running.is_some() && self.stats.device_lost.swap(false, Relaxed) {
            self.running = None;
            let name = self.last_request.as_ref().map(|r| r.input.clone()).unwrap_or_default();
            self.emit(Event::Disconnected(name));
            if self.last_request.as_ref().is_some_and(|r| r.auto_reconnect) {
                self.reconnect_at = Some(Instant::now() + Duration::from_secs(1));
            }
        }
        if let Some(at) = self.reconnect_at
            && Instant::now() >= at
        {
            if let Some(req) = self.last_request.clone() {
                self.emit(Event::Reconnecting);
                if !self.start(req, true) {
                    self.reconnect_at = Some(Instant::now() + Duration::from_secs(2));
                    return;
                }
            }
            self.reconnect_at = None;
        }
    }

    /// Opens the streams. Returns false on failure.
    fn start(&mut self, req: StreamRequest, quiet: bool) -> bool {
        // Close the previous streams first: some ALSA devices can only be opened once.
        self.running = None;
        self.stats.device_lost.store(false, Relaxed);
        self.last_request = Some(req.clone());
        match self.open(&req) {
            Ok((running, info, consumer)) => {
                self.running = Some(running);
                self.stats.reset();
                self.last_callbacks = 0;
                self.last_errors = 0;
                // Give slow devices time to deliver the first buffer.
                self.last_progress = Instant::now() + Duration::from_secs(2);
                log::info!("audio started: {info:?}");
                self.emit(Event::Started(info, consumer));
                true
            }
            Err(e) => {
                log::warn!("audio start failed: {e}");
                if !quiet {
                    self.emit(Event::Error(e));
                }
                if req.auto_reconnect && self.reconnect_at.is_none() && quiet {
                    self.reconnect_at = Some(Instant::now() + Duration::from_secs(2));
                }
                false
            }
        }
    }

    fn open(&mut self, req: &StreamRequest) -> Result<(Running, StreamInfo, rtrb::Consumer<f32>), String> {
        let is_test = req.input == TEST_DEVICE_ID;
        let out_dev = match req.output.as_ref().filter(|s| !s.is_empty()) {
            Some(id) => Some((find_device(id)?, id.clone())),
            None => None,
        };
        let in_dev = if is_test { None } else { Some(find_device(&req.input)?) };

        // --- sample rate negotiation ---
        // Input and output must share one rate (no resampling). Devices such as PipeWire
        // nodes run at a fixed graph rate, so fall back to the device's own default rate.
        let mut rate = req.sample_rate;
        if let Some(dev) = &in_dev
            && !supports_rate(dev, true, rate)
        {
            rate = default_rate(dev, true).ok_or_else(|| format!("input: {rate} Hz not supported"))?;
        }
        if let Some((dev, _)) = &out_dev
            && !supports_rate(dev, false, rate)
        {
            match (is_test, default_rate(dev, false)) {
                (true, Some(r)) => rate = r,
                _ => {
                    return Err(format!(
                        "output device does not support {rate} Hz (input rate); choose devices that share a rate"
                    ));
                }
            }
        }
        if rate != req.sample_rate {
            log::info!("{} Hz not supported, using {rate} Hz", req.sample_rate);
        }

        // --- input side configuration ---
        let (in_dev, in_cfg, in_fmt, in_name) = if is_test {
            (None, None, SampleFormat::F32, "Test signal".to_string())
        } else {
            let dev = in_dev.expect("input device");
            let (cfg, fmt) = pick_config(&dev, true, req.channels, rate, req.buffer_frames)?;
            let name = dev
                .description()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|_| req.input.clone());
            (Some(dev), Some(cfg), fmt, name)
        };
        let channels = match &in_cfg {
            Some(c) => c.channels,
            None => {
                if req.channels == 0 {
                    TEST_CHANNELS
                } else {
                    req.channels.min(MAX_IN_CHANNELS)
                }
            }
        };
        let in_ch = channels as usize;

        // --- output side ---
        let mut out_parts = None;
        if let Some((dev, out_id)) = out_dev {
            let out_id = &out_id;
            let wanted = req.passthrough_map.len().clamp(1, MAX_OUT_CHANNELS) as u16;
            let (cfg, fmt) = pick_config(&dev, false, wanted, rate, req.buffer_frames)
                .or_else(|_| pick_config(&dev, false, 0, rate, req.buffer_frames))
                .map_err(|e| format!("output: {e}"))?;
            let name = dev
                .description()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|_| out_id.clone());
            out_parts = Some((dev, cfg, fmt, name));
        }

        // --- rings ---
        let (scope_tx, scope_rx) = rtrb::RingBuffer::<f32>::new(req.ring_frames.max(4096) * in_ch);
        let mut map = [-1i16; MAX_OUT_CHANNELS];
        let (out_tx, out_proc) = match &out_parts {
            Some((_, cfg, _, _)) => {
                let och = cfg.channels as usize;
                for (o, m) in map.iter_mut().enumerate().take(och.min(MAX_OUT_CHANNELS)) {
                    *m = req.passthrough_map.get(o).copied().unwrap_or(-1);
                }
                let target = req.passthrough_buffer_frames.max(16);
                let cap = (target * 4 + 8192) * och;
                let (tx, rx) = rtrb::RingBuffer::<f32>::new(cap);
                let proc_ = OutputProcessor {
                    rx,
                    ch: och,
                    target,
                    primed: false,
                    stats: self.stats.clone(),
                };
                (Some(tx), Some(proc_))
            }
            None => (None, None),
        };
        let out_ch = out_parts.as_ref().map(|p| p.1.channels).unwrap_or(0);
        let proc_ = InputProcessor {
            scope_tx,
            out_tx,
            in_ch,
            out_ch: out_ch as usize,
            map,
            stats: self.stats.clone(),
        };

        // --- output stream first, so it is ready when data arrives ---
        let mut out_stream = None;
        let mut out_format = None;
        let mut out_buffer = None;
        let mut out_name = None;
        if let (Some((dev, cfg, fmt, name)), Some(op)) = (out_parts, out_proc) {
            let s = build_output(&dev, cfg, fmt, op, self.stats.clone())?;
            s.play().map_err(|e| format!("output play: {e}"))?;
            out_buffer = s.buffer_size().ok();
            out_format = Some(fmt.to_string());
            out_name = Some(name);
            out_stream = Some(s);
        }

        let block = match req.buffer_frames {
            0 => 256,
            n => n as usize,
        };
        let (running, in_buffer) = if is_test {
            let t = TestStream::start(rate, in_ch, block, proc_);
            (
                Running::Test {
                    _input: t,
                    _output: out_stream,
                },
                Some(block as u32),
            )
        } else {
            let dev = in_dev.expect("input device");
            let cfg = in_cfg.expect("input config");
            let s = build_input(&dev, cfg, in_fmt, proc_, self.stats.clone())?;
            s.play().map_err(|e| format!("input play: {e}"))?;
            let b = s.buffer_size().ok();
            (
                Running::Cpal {
                    _input: s,
                    _output: out_stream,
                },
                b,
            )
        };

        let info = StreamInfo {
            input_name: in_name,
            output_name: out_name,
            sample_rate: in_cfg.map(|c| c.sample_rate).unwrap_or(rate),
            channels,
            out_channels: out_ch,
            in_format: in_fmt.to_string(),
            out_format,
            in_buffer,
            out_buffer,
            passthrough_buffer_frames: req.passthrough_buffer_frames,
        };
        Ok((running, info, scope_rx))
    }
}

fn find_device(id: &str) -> Result<cpal::Device, String> {
    let did = DeviceId::from_str(id).map_err(|e| format!("bad device id {id:?}: {e}"))?;
    let host = cpal::host_from_id(did.host()).map_err(|e| format!("{}: {e}", did.host().name()))?;
    if let Some(d) = host.device_by_id(&did) {
        return Ok(d);
    }
    // Fall back to a linear search (some hosts only resolve enumerated devices).
    host.devices()
        .map_err(|e| e.to_string())?
        .find(|d| d.id().ok().as_ref() == Some(&did))
        .ok_or_else(|| format!("device {id} not found (unplugged?)"))
}

fn format_rank(f: SampleFormat) -> u8 {
    match f {
        SampleFormat::F32 => 0,
        SampleFormat::I32 => 1,
        SampleFormat::I24 => 2,
        SampleFormat::I16 => 3,
        SampleFormat::F64 => 4,
        SampleFormat::U16 => 5,
        SampleFormat::U8 => 6,
        SampleFormat::I8 => 7,
        _ => 100,
    }
}

/// Chooses channels, format and buffer size supported by the device.
fn ranges(dev: &cpal::Device, input: bool) -> Vec<cpal::SupportedStreamConfigRange> {
    let r = if input {
        dev.supported_input_configs().map(|i| i.collect())
    } else {
        dev.supported_output_configs().map(|i| i.collect())
    };
    r.unwrap_or_default()
}

fn supports_rate(dev: &cpal::Device, input: bool, rate: u32) -> bool {
    ranges(dev, input).iter().any(|r| r.contains_rate(rate))
}

/// The device's preferred rate, or the first rate it supports.
fn default_rate(dev: &cpal::Device, input: bool) -> Option<u32> {
    let d = if input {
        dev.default_input_config()
    } else {
        dev.default_output_config()
    };
    d.ok()
        .map(|c| c.sample_rate())
        .or_else(|| ranges(dev, input).first().map(|r| r.max_sample_rate()))
}

fn pick_config(
    dev: &cpal::Device,
    input: bool,
    channels: u16,
    rate: u32,
    buffer: u32,
) -> Result<(StreamConfig, SampleFormat), String> {
    let ranges: Vec<_> = if input {
        dev.supported_input_configs().map_err(|e| e.to_string())?.collect()
    } else {
        dev.supported_output_configs().map_err(|e| e.to_string())?.collect()
    };
    let usable = |r: &&cpal::SupportedStreamConfigRange| r.contains_rate(rate) && format_rank(r.sample_format()) < 100;
    let candidates: Vec<_> = ranges.iter().filter(usable).collect();
    if candidates.is_empty() {
        let mut rates: Vec<String> = ranges
            .iter()
            .map(|r| format!("{}-{}", r.min_sample_rate(), r.max_sample_rate()))
            .collect();
        rates.dedup();
        return Err(format!(
            "{rate} Hz not supported (device supports: {})",
            rates.join(", ")
        ));
    }
    // "All channels" means the device's own default layout; plugin devices (plughw,
    // pulse, pipewire) advertise up to 32-64 channels that do not exist physically.
    let default_ch = if input {
        dev.default_input_config()
    } else {
        dev.default_output_config()
    }
    .ok()
    .map(|c| c.channels())
    .filter(|&c| candidates.iter().any(|r| r.channels() == c));
    let channels = if channels == 0 {
        default_ch.unwrap_or(0)
    } else {
        channels
    };
    let chosen = if channels == 0 {
        candidates
            .iter()
            .filter(|r| r.channels() <= MAX_IN_CHANNELS)
            .max_by_key(|r| (r.channels(), 100 - format_rank(r.sample_format())))
            .or(candidates.first())
    } else {
        candidates
            .iter()
            .filter(|r| r.channels() == channels)
            .min_by_key(|r| format_rank(r.sample_format()))
    }
    .ok_or_else(|| {
        let mut ch: Vec<u16> = candidates.iter().map(|r| r.channels()).collect();
        ch.sort();
        ch.dedup();
        format!("{channels} channels not supported (device offers {ch:?})")
    })?;
    let buffer_size = match (buffer, chosen.buffer_size()) {
        (0, _) => BufferSize::Default,
        (n, SupportedBufferSize::Range { min, max }) => BufferSize::Fixed(n.clamp(*min, *max)),
        (n, SupportedBufferSize::Unknown) => BufferSize::Fixed(n),
    };
    let cfg = StreamConfig {
        channels: chosen.channels(),
        sample_rate: rate,
        buffer_size,
    };
    Ok((cfg, chosen.sample_format()))
}

fn error_handler(stats: Arc<AudioStats>) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e: cpal::Error| match e.kind() {
        ErrorKind::Xrun => {
            stats.backend_xruns.fetch_add(1, Relaxed);
        }
        ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated | ErrorKind::DeviceChanged => {
            stats.device_lost.store(true, Relaxed);
        }
        _ => {
            stats.stream_errors.fetch_add(1, Relaxed);
        }
    }
}

macro_rules! dispatch_format {
    ($fmt:expr, $T:ident => $body:expr) => {
        match $fmt {
            SampleFormat::F32 => {
                type $T = f32;
                $body
            }
            SampleFormat::I32 => {
                type $T = i32;
                $body
            }
            SampleFormat::I24 => {
                type $T = cpal::I24;
                $body
            }
            SampleFormat::I16 => {
                type $T = i16;
                $body
            }
            SampleFormat::F64 => {
                type $T = f64;
                $body
            }
            SampleFormat::U16 => {
                type $T = u16;
                $body
            }
            SampleFormat::U8 => {
                type $T = u8;
                $body
            }
            SampleFormat::I8 => {
                type $T = i8;
                $body
            }
            other => Err(format!("unsupported sample format {other}")),
        }
    };
}

fn build_input(
    dev: &cpal::Device,
    cfg: StreamConfig,
    fmt: SampleFormat,
    mut proc_: InputProcessor,
    stats: Arc<AudioStats>,
) -> Result<cpal::Stream, String> {
    let timeout = Some(Duration::from_secs(3));
    dispatch_format!(fmt, T => {
        dev.build_input_stream::<T, _, _>(
            cfg,
            move |data: &[T], info| {
                proc_.note_timestamp(info);
                proc_.process(data);
            },
            error_handler(stats),
            timeout,
        )
        .map_err(|e| format!("input stream: {e}"))
    })
}

fn build_output(
    dev: &cpal::Device,
    cfg: StreamConfig,
    fmt: SampleFormat,
    mut proc_: OutputProcessor,
    stats: Arc<AudioStats>,
) -> Result<cpal::Stream, String> {
    let timeout = Some(Duration::from_secs(3));
    dispatch_format!(fmt, T => {
        dev.build_output_stream::<T, _, _>(
            cfg,
            move |data: &mut [T], info| proc_.process(data, info),
            error_handler(stats),
            timeout,
        )
        .map_err(|e| format!("output stream: {e}"))
    })
}
