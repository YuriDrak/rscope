# rscope — real-time audio oscilloscope for Linux

Full-screen, multi-scope audio oscilloscope written in Rust. Primary target: **Raspberry Pi 3B**
(64-bit Raspberry Pi OS, USB audio interface). Also runs on x86_64 desktops.

* Up to **8 scopes** in configurable grids. Any scope can be maximized.
* **Y-T, XY (Lissajous) and Overlay** modes. Source per scope: one channel, a stereo pair or a mix.
* Time base, gain, offset, **AC/DC coupling** (in software).
* **Trigger**: Auto / Normal / Single, level, rising/falling edge, hysteresis, holdoff, position. Sub-sample trigger alignment.
* **Peak-preserving min/max downsampling**. Linear, step or sinc (Lanczos) interpolation. Lines or dots.
* Glow and phosphor persistence (both off by default on the Pi). Freeze.
* **Fade-out**: when the input goes silent (below an adjustable dBFS threshold), the last waveform fades away instead of freezing or cutting to a flat line.
* Input and **pass-through output** device selection, channel routing, sample rate and buffer size.
* Shows estimated latency and **xrun counters**. Adjustable or automatic **visual delay** to line the picture up with what you hear.
* Hot-plug: devices that disappear are reopened when they come back.
* **OpenGL ES 2.0** rendering (egui + egui_glow + glow). No Vulkan, no GLES 3, no wgpu.
* TOML settings and presets. Keyboard shortcuts. Hideable panel that works with a mouse or a touchscreen.

---

## 1. Architecture

```
 audio thread (cpal callback, RT)          control thread "rscope-audio"         UI/render thread (eframe)
 ───────────────────────────────          ──────────────────────────────        ────────────────────────────
 samples → f32 ──► rtrb SPSC ring ──────────────────────────────────────────►  drain ring → History (planar ring)
            │      (wait-free)                owns cpal Streams                  per scope: AC coupling → trigger
            └────► rtrb ring ─► output cb     open / close / enumerate             → window → min/max or interpolation
                   (pass-through)             watchdog: xrun/disconnect →          → egui Mesh → egui_glow (GLES 2.0)
 atomics: xruns, latency, fill ◄────────────  reconnect every 2 s              ◄── Events (Started + ring consumer)
```

| Module | Contents |
|---|---|
| `src/audio/` | `mod.rs`: control thread, device enumeration, stream setup, format selection, reconnect. `callback.rs`: real-time code (no locks, no allocation). `testsignal.rs`: built-in 8-channel generator. |
| `src/dsp/` | `history.rs` (planar circular buffer), `coupling.rs` (AC high-pass), `trigger.rs` (edge + hysteresis + sub-sample), `downsample.rs` (min/max, interpolation), `scope.rs` (per-scope acquisition: trigger modes, holdoff, measurements). Pure Rust, unit tested. |
| `src/render/` | Graticule and trace geometry: band meshes, polylines, dots, glow, persistence, labels. |
| `src/ui/` | eframe app, frame pacing, scope grid, shortcuts, settings panel, `--screenshot`. |
| `src/config.rs` | Settings and presets (serde + TOML). |
| `src/bin/bench.rs` | Headless CPU benchmark (1–8 scopes). |

### Library choices

* **cpal 0.18** for audio. Since 0.18, cpal has *native* backends for **PipeWire**, **PulseAudio**, **ALSA** and **JACK** behind one API, and it reports xruns (`ErrorKind::Xrun`) and disconnections (`DeviceNotAvailable`). One code path therefore covers internal cards, USB interfaces, PipeWire/Pulse monitor and loopback sources, JACK ports and `snd-aloop`. On the Pi, ALSA `hw:`/`plughw:` gives the lowest latency without running a sound server. Writing separate bindings for each backend would add a lot of code for little gain.
* **rtrb** — wait-free single-producer/single-consumer ring of `f32`. The callback writes only whole frames, using `write_chunk_uninit`. If the ring is full, it drops the block and counts an overrun instead of blocking. `tests/rt_no_alloc.rs` installs a counting allocator and checks that the callback path makes zero allocations.
* **eframe/egui 0.38 with the `glow` renderer only**: `default-features = false`, so wgpu is not even compiled. eframe first tries GL 3.3 core and then falls back to an **OpenGL ES 2.0** context; `egui_glow` then uses GLSL ES 1.00 shaders. That is what happens on the Pi 3B (VC4 has no GL 3.3). Traces are built on the CPU as plain triangle meshes: one quad strip per trace for the min/max band, with 2–4 vertices per pixel column whatever the time base. The GPU only draws flat-coloured triangles. Glow uses premultiplied colour with alpha 0 (additive blending), so it needs no FBOs and no extra passes.
* **serde + toml** for settings. **dirs** locates `~/.config/rscope`.

### Real-time rules
* Audio callback: sample conversion, ring writes and atomic counters only. No locks, no allocation, no logging.
* Render thread: every buffer (history, per-scope windows, scratch, geometry) only grows. Once the time base is set, a frame does not allocate in our code (tested in `dsp::scope::tests::no_allocation_after_warmup`). egui itself allocates its per-frame shape lists.
* Device enumeration, opening and reconnecting happen on the control thread, so they never stall rendering.

---

## Install (Debian / Ubuntu / Raspberry Pi OS)

Download the `.deb` for your architecture from the [Releases](https://github.com/YuriDrak/rscope/releases) page, then:

```bash
sudo apt install ./rscope_0.1.0_amd64.deb
```

It needs glibc ≥ 2.35 (Debian 12+, Ubuntu 22.04+, Raspberry Pi OS bookworm/trixie). To build a package yourself, run `scripts/build-deb.sh` (native). For the Pi, run `scripts/cross-build-aarch64.sh && scripts/build-deb.sh aarch64-unknown-linux-gnu`. The packages are written to `dist/`.

## 2. Building

Requires Rust ≥ 1.88 (edition 2024). Install with [rustup](https://rustup.rs).

### System packages

| | Debian / Ubuntu / Raspberry Pi OS | Fedora |
|---|---|---|
| always | `build-essential pkg-config libasound2-dev` | `gcc pkgconf alsa-lib-devel` |
| `pipewire` feature (default) | `libpipewire-0.3-dev clang libclang-dev` | `pipewire-devel clang-devel` |
| `jack` feature (optional) | `libjack-jackd2-dev` (or `pipewire-jack`) | `jack-audio-connection-kit-devel` |
| runtime (GL) | `libegl1 libgles2` or `libgl1` (Mesa), `libwayland-client0` and/or `libx11-6 libxkbcommon0` | Mesa |

`pulseaudio` (default) is a pure-Rust client and needs no packages.

### Native build (x86_64 or on the Pi)

```bash
cargo build --release                                   # ALSA + PipeWire + PulseAudio
cargo build --release --no-default-features             # ALSA only: smallest, no clang needed
cargo build --release --features jack                   # add JACK
cargo test --release                                    # signal-processing and real-time tests
```

Building on a 1 GB Pi 3B works but is slow (expect 20–40 min, with swap). Cross-compiling is recommended.

### Cross-compiling x86_64 → aarch64

**With Docker or Podman (recommended, all features):**

```bash
scripts/cross-build-aarch64.sh
scp target/aarch64-unknown-linux-gnu/release/rscope pi@raspberrypi:
```

The image (`packaging/Dockerfile.cross-aarch64`) is based on Debian **bookworm**, which has glibc 2.36. The binary therefore runs on both Raspberry Pi OS bookworm and trixie. Building on a newer host links against a newer glibc, and the binary will not start on an older Pi OS.

**Without containers, on a Debian/Ubuntu host (multiarch):**

```bash
sudo dpkg --add-architecture arm64 && sudo apt update
sudo apt install gcc-aarch64-linux-gnu libasound2-dev:arm64     # + libpipewire-0.3-dev:arm64 for PipeWire
rustup target add aarch64-unknown-linux-gnu
export PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_LIBDIR=/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig
cargo build --release --target aarch64-unknown-linux-gnu --no-default-features --features pulseaudio
```

`.cargo/config.toml` already sets the linker (`aarch64-linux-gnu-gcc`) and `-C target-cpu=cortex-a53`. The `--no-default-features --features pulseaudio` combination (ALSA + PulseAudio) needs only `libasound2-dev:arm64`. The native PipeWire backend also needs the arm64 PipeWire headers for bindgen.

---

## 3. Running

```bash
rscope                       # full screen, last saved settings
rscope --windowed --panel    # in a window, with the settings panel open
rscope --test-signal         # built-in 8-channel generator, no hardware needed
rscope --list-devices        # print hosts and device ids (for the config file)
rscope --stats --scopes 8    # print fps / CPU time per frame every second
```

Settings live in `~/.config/rscope/config.toml` (Ctrl+S or *Save*). Presets (layout, look, every scope) live in `~/.config/rscope/presets/*.toml`. See `packaging/config-pi-usb.toml` for an annotated example.

### Keyboard, mouse and touch

| Key | Action | Key | Action |
|---|---|---|---|
| Tab / H / F1 | show/hide panel | ← → | time/div |
| F / F11 | full screen | ↑ ↓ | units/div (gain) |
| Space | freeze / run | PgUp / PgDn | vertical offset |
| 1…8 | select scope | [ ] | trigger level |
| Enter / Z | maximize / restore | E | trigger edge |
| Esc | restore grid, hide panel | T | trigger Auto→Normal→Single |
| S | single shot, all scopes | R | re-arm selected |
| C | AC / DC | M | Y-T → XY → Overlay |
| L | layouts 1/2/4/6/8 | G / O / P | grid / glow / persistence |
| D | fade-out on/off | | |
| Ctrl+S | save settings | Ctrl+Q | quit |

Mouse/touch: tap a scope to select it and double-tap to maximize it. The wheel changes the time base, Ctrl+wheel the gain and Shift+wheel the offset. The ≡ button at the top centre opens the panel. *Display → Touchscreen mode* enlarges every control.

---

## 4. Raspberry Pi 3B setup

1. **OS**: Raspberry Pi OS **Lite 64-bit** (no desktop saves about 150 MB of RAM and a lot of CPU). Keep the default `dtoverlay=vc4-kms-v3d` in `/boot/firmware/config.txt`. It provides the Mesa VC4 driver, with OpenGL ES 2.0 and desktop GL 2.1.
2. **Minimal graphical session**: use [cage](https://github.com/cage-kiosk/cage), a single-application Wayland kiosk:
   ```bash
   sudo apt install cage
   sudo cp rscope /usr/local/bin/
   sudo cp packaging/rscope-kiosk.service /etc/systemd/system/
   sudo systemctl disable --now getty@tty1 && sudo systemctl enable --now rscope-kiosk
   ```
   For a quick test from the console, run `cage -- rscope`. To use bare X11 instead: `startx packaging/xinitrc -- -nocursor`.
3. **Resolution**: the VC4 has limited fill rate. On a 1080p monitor, 720p lets you reach 60 fps: add `video=HDMI-A-1:1280x720@60` to `/boot/firmware/cmdline.txt`.
4. **Defaults**: rscope detects a Pi 3/4 from `/proc/device-tree/model` and starts at 30 fps with no anti-aliasing, glow or persistence. Override with `--high-power` or `--low-power`, or change it in the Display tab.

### USB audio interface

* Plug it in and run `rscope --list-devices`. With the **ALSA** host, pick `alsa:hw:CARD=<name>,DEV=0` or `alsa:plughw:...`. Use `plughw` if the interface only supports 24-bit packed samples (common with USB): it converts formats. `hw` is bit-exact.
* The Pi 3B shares a single USB 2.0 bus with Ethernet. If you get xruns, raise the buffer to 256 or 512 frames, avoid heavy network traffic, and use a powered hub for bus-powered interfaces.
* No sound server is needed with ALSA. On a desktop image PipeWire holds the device, so select it through the **PipeWire** host instead (or stop PipeWire for exclusive access).
* Pass-through: enable *Play input to an output device* and choose the output (it can be the same USB interface) and the channel map. Input and output must run at the same sample rate (no resampling). If they are two different devices, their clocks drift: the *ring target* absorbs this and *drift trims* counts the corrections.

### Virtual cables

| Want to scope… | How |
|---|---|
| what an app plays (desktop, PipeWire) | **PipeWire** host: select the *sink* node (e.g. `pipewire:alsa_output…`); PipeWire captures its monitor. **PulseAudio** host: select `…​.monitor`. |
| a dedicated virtual cable | `pactl load-module module-null-sink sink_name=scope` → send the app to the `scope` sink, capture `pipewire:scope` / `pulseaudio:scope.monitor`. Or `pw-loopback`. Route with `qpwgraph`/`pavucontrol`. |
| ALSA loopback (no sound server, works on Pi Lite) | `sudo modprobe snd-aloop` (persist with `echo snd-aloop \| sudo tee /etc/modules-load.d/aloop.conf`). Apps play to `hw:Loopback,0,0`; rscope captures `alsa:hw:CARD=Loopback,DEV=1`. |
| JACK ports | build with `--features jack`, select host **JACK**; connect ports with `jack_connect`/qjackctl. With PipeWire's JACK: `pw-jack rscope`. |
| choosing a Pulse source without the UI | `PULSE_SOURCE=<name>.monitor rscope` with input `alsa:pulse`. |

---

## 5. Latency

*Audio → Latency & xruns* shows:
* **capture → app**: buffer duration plus the input latency reported by the backend timestamps.
* **capture → screen** (estimate): the above plus about 1.5 frame periods (waiting for the next frame, then rendering and swap).
* **capture → output** (pass-through): the above plus ring fill, output buffer and output device latency.
* **xruns**: scope-ring overruns (rendering fell behind), output underruns, output-ring overruns, backend xruns and drift trims.

When the sound is delayed more than the picture (pass-through with buffering), *Auto visual delay* shows older samples so that picture and sound line up. You can also set the delay by hand. Sample rate and buffer size are in the same tab. *Apply / restart* reopens the devices.

---

## 6. Performance

Measured on the development machine (Ryzen with Radeon iGPU, Mesa 25), `--test-signal`:

| | fps | CPU in rscope code per frame | egui `ui()` CPU per frame | vertices |
|---|---|---|---|---|
| 4 scopes, Pi defaults (30 fps target) | 30.0 | 0.02 ms | 0.16 ms | 7.7 k |
| 8 scopes, desktop (AA + glow) | 60.0 | 0.03 ms | 0.45 ms | 31 k |
| 8 scopes, AA + glow + persistence, mixed modes | 60.0 | 0.11 ms | 0.8 ms | 87 k |
| same, forced **OpenGL ES 2.0 / GLSL ES 1.00** context (Mesa overrides) | 60.0 | 0.12 ms | 0.77 ms | 88 k |

Headless benchmark (`rscope-bench 1920 1080`; acquisition + geometry + egui tessellation, no GPU):

| scopes | Pi defaults | AA + glow | AA + glow + persistence ×8 |
|---|---|---|---|
| 1 | 0.014 ms | 0.029 ms | 0.077 ms |
| 4 | 0.06–0.11 ms | 0.12–0.22 ms | 0.33–0.58 ms |
| 8 | 0.13–0.17 ms | 0.25–0.32 ms | 0.66–0.84 ms |

Going from 4 to 8 scopes roughly doubles the CPU cost, because it scales with the number of traces and pixel columns, not with sample rate or time base. A Cortex-A53 at 1.2 GHz is very roughly 10–20× slower per core than the development CPU, so the extrapolated CPU cost for 8 scopes is in the low milliseconds per frame. **These numbers must be confirmed on the Pi**; run there:

```bash
./rscope-bench 1280 720
rscope --test-signal --scopes 4 --stats --run-for 30
rscope --test-signal --scopes 8 --stats --run-for 30
```

Memory: the history takes `channels × 2^ceil(log2(history_seconds × rate)) × 4 B` (8 ch, 4 s at 48 kHz = 8 MB). Everything else is small. On the desktop, most of the about 120 MB RSS is the Mesa driver.

---

## 7. What has been tested

Tested on x86_64 (Debian 13, KDE Wayland, Mesa radeonsi):
* `cargo test`: 36 tests, covering trigger (edges, levels, hysteresis, sub-sample position, holdoff, Auto/Normal/Single), min/max downsampling (spike preservation, full coverage, continuity, no reallocation), interpolation, AC coupling, history wrap-around and mixing, config/presets TOML, grid layouts, and **zero allocations in the audio callback path**.
* GUI with the test signal: 1–8 scopes, Y-T, XY, Overlay, lines/dots, linear/sinc, AC/DC, Normal trigger, glow, persistence, label fitting. Checked with `--screenshot` PNGs rendered by the real GL pipeline.
* **GLES 2.0 path**: with `MESA_GL_VERSION_OVERRIDE=2.1 MESA_GLES_VERSION_OVERRIDE=2.0`, eframe falls back to an OpenGL ES 2.0 context with GLSL ES 1.00 shaders and no sRGB framebuffer (the same situation as VC4). Rendering and colours are correct at 60 fps.
* Real devices through the native **PipeWire**, native **PulseAudio** and **ALSA** (`alsa:pipewire`) hosts: enumeration of USB interfaces and monitor sources, capture, and pass-through to a PipeWire null sink (0 xruns, about 21 ms capture→output).
* **Hot-unplug**: removing the captured PipeWire node, waiting, then recreating it. The stall is detected, the app keeps running and reconnects about 1 s after the device returns.
* `cargo check --target aarch64-unknown-linux-gnu` (ALSA only, and ALSA + PulseAudio): type-checks cleanly.

**Still to verify on a real Raspberry Pi 3B:**
* That the cross-compiled binary links and runs (`scripts/cross-build-aarch64.sh` was not run here: no Docker on the build machine).
* VC4 GLES 2.0 context creation under cage and under X11; actual fps and GPU load for 4 and 8 scopes at 720p and 1080p; the cost of glow and persistence on the VC4.
* CPU usage on the Cortex-A53 (`rscope-bench`, `--stats`) and whether 30 fps with 4 scopes holds with margin.
* ALSA `hw:`/`plughw:` capture and pass-through with a USB interface (formats, the smallest xrun-free buffer size, USB/Ethernet bus sharing), unplugging the USB interface under ALSA, and `snd-aloop`.
* JACK backend (`--features jack`): not built here (no JACK headers installed).
* Touchscreen use (e.g. the official 7" display).
