#[cfg(all(unix, not(any(target_os = "macos", target_os = "android", target_os = "emscripten", target_os = "horizon"))))]
mod linux;
#[cfg(all(
	unix,
	not(any(target_os = "macos", target_os = "android", target_os = "emscripten", target_os = "horizon"))
))]
pub use linux::*;

// Horizon: Nintendo Switch homebrew has no clipboard service; report unsupported.
#[cfg(target_os = "horizon")]
mod horizon;
#[cfg(target_os = "horizon")]
pub use horizon::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(target_os = "macos")]
mod osx;
#[cfg(target_os = "macos")]
pub use osx::*;
