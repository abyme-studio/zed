//! The GPU context on the Android emulator. A phone's is `WgpuRenderer`'s own choice: Vulkan, or GL
//! where there is none.

use std::sync::LazyLock;

use gpui_renderer_wgpu::{GpuContext, WgpuContext, WgpuSurfaceConfig, wgpu};
use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle as _};

use super::window::RawWindow;

/// Puts a GL context for `window` in `gpu_context` on an emulator, unless a live one is there. Its
/// Vulkan, passed through to the host (SwiftShader, or MoltenVK on a Mac), hangs building GPUI's
/// pipelines or cannot compile its shaders, and hangs while an adapter is chosen, before GL's turn.
pub(super) fn prepare(
    gpu_context: &GpuContext,
    window: &RawWindow,
    config: &WgpuSurfaceConfig,
) -> anyhow::Result<()> {
    static EMULATOR: LazyLock<bool> = LazyLock::new(is_emulator);
    let live = gpu_context
        .borrow()
        .as_ref()
        .is_some_and(|context| !context.device_lost());
    if live || !*EMULATOR {
        return Ok(());
    }
    log::info!("An emulator: drawing with GL, as its Vulkan hangs or fails");
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::GL,
        flags: wgpu::InstanceFlags::default(),
        backend_options: wgpu::BackendOptions::default(),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        display: Some(Box::new(window.clone())),
    });
    let target = wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(window.display_handle()?.as_raw()),
        raw_window_handle: window.window_handle()?.as_raw(),
    };
    // SAFETY: `window` keeps its native window alive, and the surface is dropped before this returns.
    let surface = unsafe { instance.create_surface_unsafe(target) }?;
    let context = WgpuContext::new(instance, &surface, config, None)?;
    // The renderer makes its own surface on the same native window, which takes one at a time.
    drop(surface);
    gpu_context.replace(Some(context));
    Ok(())
}

fn is_emulator() -> bool {
    [c"ro.boot.qemu", c"ro.kernel.qemu"].iter().any(|name| {
        let mut value = [0 as std::ffi::c_char; libc::PROP_VALUE_MAX as usize];
        // SAFETY: `name` is a C string, and `value` is PROP_VALUE_MAX bytes, as the call requires.
        let len = unsafe { libc::__system_property_get(name.as_ptr(), value.as_mut_ptr()) };
        len == 1 && value[0] == b'1' as std::ffi::c_char
    })
}
