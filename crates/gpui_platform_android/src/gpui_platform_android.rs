#![cfg(any(target_os = "android", test))]
//! Native Android platform support for GPUI.
//!
//! This crate connects GPUI to an app's own Android `Activity`. Each window is a `SurfaceView` of
//! the app's, drawn by `gpui_renderer_wgpu` on Vulkan, or on GL where Vulkan is missing. GPUI runs
//! on a thread of its own, which [`start`] makes; the app hands the activity's lifecycle and each
//! view's surface, input and keyboard to it through [`windows`]. Text is shaped by
//! `gpui_renderer_wgpu`'s Cosmic Text system over the fonts in `/system/fonts`.
//!
//! Two modules need no Android and are tested on any host: `motion`, a `MotionEvent`'s samples as
//! GPUI's touches, and `typed_text`, the text that the soft keyboard and GPUI both edit.

#[cfg(target_os = "android")]
pub mod android;

// The backend uses all of both; the tests alone do not.
#[cfg_attr(not(target_os = "android"), allow(unreachable_pub))]
mod motion;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod typed_text;

#[cfg(target_os = "android")]
pub use android::{
    AndroidPlatform, a11y, activity, assets, current_platform, files_dir, start, vm, windows,
};
