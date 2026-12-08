//! rscope: real-time audio oscilloscope.
//!
//! * [`audio`]  – device enumeration, capture/pass-through streams, test signal.
//! * [`dsp`]    – history buffer, coupling, trigger, downsampling, per-scope acquisition.
//! * [`render`] – geometry for traces and grid (egui meshes, OpenGL ES 2.0 via egui_glow).
//! * [`ui`]     – the eframe application, settings panel, shortcuts.
//! * [`config`] – TOML settings and presets.

pub mod audio;
pub mod config;
pub mod dsp;
pub mod render;
pub mod ui;
