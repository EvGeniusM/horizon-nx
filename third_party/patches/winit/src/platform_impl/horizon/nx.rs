//! Minimal libnx FFI for the default `NWindow`.
//!
//! The cpal Horizon patch's build.rs pattern applies here too: link libnx so `nwindowGetDefault`
//! resolves. winit's own build.rs adds the link flags for `target_os = "horizon"`.

use std::ffi::c_void;
use std::ptr::NonNull;

#[repr(C)]
pub struct NWindowInner {
    _opaque: [u8; 0],
}

/// Handle to libnx's default `NWindow` (the app's window on the default VI display).
///
/// libnx creates it before `main` and destroys it at exit, so this is a borrowed pointer: `Copy`,
/// never freed here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NWindow(pub(crate) NonNull<NWindowInner>);

impl NWindow {
    /// libnx's `nwindowGetDefault()`. Safe to call after startup; libnx initializes VI at boot and
    /// aborts the process if the default window could not be created.
    pub(crate) fn get_default() -> Self {
        extern "C" {
            fn nwindowGetDefault() -> *mut NWindowInner;
        }
        // SAFETY: libnx guarantees the default NWindow exists for the process lifetime; if it
        // could not be created at startup, libnx already aborted.
        let ptr = unsafe { nwindowGetDefault() };
        Self(NonNull::new(ptr).expect("nwindowGetDefault returned null"))
    }

    /// `nwindowGetDimensions`: the window's current size in pixels.
    pub(crate) fn dimensions(&self) -> (u32, u32) {
        extern "C" {
            fn nwindowGetDimensions(
                nw: *mut NWindowInner,
                out_width: *mut u32,
                out_height: *mut u32,
            ) -> i32;
        }
        let (mut w, mut h) = (0u32, 0u32);
        // SAFETY: self.0 is the live default NWindow; the two locals are valid out-params.
        let _result =
            unsafe { nwindowGetDimensions(self.0.as_ptr(), &mut w, &mut h) };
        (w, h)
    }

    /// The size the default NWindow was created with (1280x720 handheld, 1920x1080 docked), read
    /// without a Result check; falls back to handheld resolution if libnx reports nothing.
    pub(crate) fn default_dimensions() -> (u32, u32) {
        let (w, h) = Self::get_default().dimensions();
        if w == 0 || h == 0 {
            (1280, 720)
        } else {
            (w, h)
        }
    }

    /// The raw pointer for `raw-window-handle`: `VkViSurfaceCreateInfoNN::window` takes exactly
    /// this `NWindow*`.
    pub(crate) fn as_raw(&self) -> NonNull<c_void> {
        self.0.cast()
    }
}
