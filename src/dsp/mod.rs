//! Signal processing: history buffer, coupling, trigger, downsampling and the
//! per-scope acquisition logic. Nothing here depends on audio or graphics, so
//! it is unit-tested and benchmarked headless.

pub mod coupling;
pub mod downsample;
pub mod history;
pub mod scope;
pub mod trigger;

pub use coupling::Coupling;
pub use downsample::Interp;
pub use history::History;
pub use trigger::{Edge, TriggerMode};
