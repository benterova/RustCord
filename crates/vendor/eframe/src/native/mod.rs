mod app_icon;
mod epi_integration;
mod event_loop_context;
pub mod run;

/// File storage which can be used by native backends.
#[cfg(feature = "persistence")]
pub mod file_storage;

pub(crate) mod winit_integration;

#[cfg(feature = "glow")]
mod glow_integration;

#[cfg(all(target_os = "linux", feature = "glow", feature = "wayland"))]
mod wayland_frames;

#[cfg(all(target_os = "linux", feature = "glow", feature = "wayland"))]
pub use wayland_frames::hurry;

#[cfg(feature = "glow")]
pub use glow_integration::{show_video_frame, DISPLAY_HZ};

#[cfg(feature = "wgpu")]
mod wgpu_integration;
