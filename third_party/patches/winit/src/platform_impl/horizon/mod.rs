//! Nintendo Switch (Horizon OS, aarch64 + libnx) backend.
//!
//! Homebrew gets exactly one window: libnx creates the default `NWindow` on the default VI
//! display before `main`, so this backend wraps `nwindowGetDefault()`.
//! Phase 0 (headless cross-compile) only needs this to typecheck; pad/touch/hid input and the
//! vsync-blocked wait land with Phase 2 (docs: horizon-switch-port.md).

use std::fmt::{self, Display, Formatter};
use std::sync::atomic::{AtomicU64, Ordering};

use smol_str::SmolStr;

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::keyboard::Key;

pub(crate) use self::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy, OwnedDisplayHandle};
use self::event_loop::RedrawRequest;
mod event_loop;

mod nx;
pub(crate) use nx::NWindow;

mod input;

pub use self::window::Window;
mod window;

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PlatformSpecificEventLoopAttributes {}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WindowId {
    id: u64,
}

impl WindowId {
    pub const fn dummy() -> Self {
        WindowId { id: u64::MAX }
    }
}

impl From<WindowId> for u64 {
    fn from(id: WindowId) -> Self {
        id.id
    }
}

impl From<u64> for WindowId {
    fn from(id: u64) -> Self {
        Self { id }
    }
}

/// Homebrew has one window, so ids come from a counter, not from libnx.
pub(crate) fn next_window_id() -> WindowId {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    WindowId { id: NEXT.fetch_add(1, Ordering::Relaxed) }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DeviceId;

impl DeviceId {
    pub const fn dummy() -> Self {
        DeviceId
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PlatformSpecificWindowAttributes;

#[derive(Clone, Debug)]
pub struct OsError(String);


impl Display for OsError {
    fn fmt(&self, fmt: &mut Formatter<'_>) -> Result<(), fmt::Error> {
        self.0.fmt(fmt)
    }
}

pub(crate) use crate::cursor::{
    NoCustomCursor as PlatformCustomCursor, NoCustomCursor as PlatformCustomCursorSource,
};
pub(crate) use crate::icon::NoIcon as PlatformIcon;

/// The Switch's built-in display, as libnx's default `NWindow` sees it.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MonitorHandle;

impl MonitorHandle {
    fn dimensions(&self) -> (u32, u32) {
        NWindow::default_dimensions()
    }

    pub fn name(&self) -> Option<String> {
        Some("Nintendo Switch Display".to_owned())
    }

    pub fn size(&self) -> PhysicalSize<u32> {
        let (w, h) = self.dimensions();
        PhysicalSize::new(w, h)
    }

    pub fn position(&self) -> PhysicalPosition<i32> {
        (0, 0).into()
    }

    pub fn scale_factor(&self) -> f64 {
        // Handheld: 720p on a 6.2" panel, docked: 720p/1080p on the TV. libnx reports no DPI.
        1.0
    }

    pub fn refresh_rate_millihertz(&self) -> Option<u32> {
        // The VI compositor runs at 60 Hz.
        Some(60_000)
    }

    pub fn video_modes(&self) -> impl Iterator<Item = VideoModeHandle> {
        let size = self.size().into();
        std::iter::once(VideoModeHandle {
            size,
            bit_depth: 32,
            refresh_rate_millihertz: 60_000,
            monitor: self.clone(),
        })
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct VideoModeHandle {
    size: (u32, u32),
    bit_depth: u16,
    refresh_rate_millihertz: u32,
    monitor: MonitorHandle,
}

impl VideoModeHandle {
    pub fn size(&self) -> PhysicalSize<u32> {
        self.size.into()
    }

    pub fn bit_depth(&self) -> u16 {
        self.bit_depth
    }

    pub fn refresh_rate_millihertz(&self) -> u32 {
        self.refresh_rate_millihertz
    }

    pub fn monitor(&self) -> MonitorHandle {
        self.monitor.clone()
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct KeyEventExtra {
    pub key_without_modifiers: Key,
    pub text_with_all_modifiers: Option<SmolStr>,
}
