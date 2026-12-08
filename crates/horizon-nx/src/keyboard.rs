//! The Switch's software keyboard: libnx's `swkbd`, the system's keyboard applet. It takes over
//! the screen until the player confirms or cancels, then hands back the whole text.

use std::ffi::{CString, c_char};

/// libnx's `SwkbdConfig` (`switch/applets/swkbd.h`: 1264 bytes, 8-aligned in the libnx this was
/// built with). libnx reads and writes its fields (`swkbdCreate` clears and fills them), so it is
/// an opaque buffer with room to spare for a newer libnx, except for the keyboard type: the
/// header's `swkbdConfigSetType` is `static inline`, so it is written here, at the offset that
/// function writes (`arg.arg.arg.type`, each `arg` its struct's first member).
#[repr(C, align(16))]
struct SwkbdConfig([u8; 4096]);

/// `SwkbdType_Normal`: every keyboard the console's languages have. The default preset's
/// `SwkbdType_QWERTY` offers only Latin layouts (horizon-nx#14).
const SWKBD_TYPE_NORMAL: u32 = 0;
/// Where `SwkbdArgCommon::type` (a C enum, 4 bytes) sits in `SwkbdConfig`.
const SWKBD_TYPE_OFFSET: usize = 0;

unsafe extern "C" {
    fn swkbdCreate(c: *mut SwkbdConfig, max_dictwords: i32) -> u32;
    fn swkbdClose(c: *mut SwkbdConfig);
    fn swkbdConfigMakePresetDefault(c: *mut SwkbdConfig);
    fn swkbdShow(c: *mut SwkbdConfig, out: *mut c_char, out_size: usize) -> u32;
    fn swkbdConfigSetInitialText(c: *mut SwkbdConfig, text: *const c_char);
}

/// The text the keyboard can hand back: 1 KiB of UTF-8, the NUL included.
const TEXT_BYTES: usize = 1024;

/// Shows the system keyboard holding `initial`, the cursor at its end (the default preset's), with
/// every language the console has (`SwkbdType_Normal`), and blocks the calling thread until the
/// player is done. The whole text they confirmed (maybe empty), or `None` when they cancelled or
/// the keyboard couldn't start.
pub fn software_keyboard(initial: &str) -> Option<String> {
    // swkbdShow blocks the applet pump. Restore optional clocks before handing over focus;
    // the next outer pump, not the keyboard return, decides when to reapply them.
    if !crate::clocks::pause() {
        log::warn!("Switch keyboard: could not restore clocks before opening the applet");
        return None;
    }
    let initial = CString::new(initial.replace('\0', "")).unwrap_or_default();
    let mut config = Box::new(SwkbdConfig([0; 4096]));
    let config: *mut SwkbdConfig = &mut *config;
    let mut text = [0u8; TEXT_BYTES];
    // SAFETY: `config` is zeroed, aligned and larger than libnx's struct; swkbdCreate initializes
    // it and swkbdClose frees what swkbdCreate allocated. The type is written where
    // swkbdConfigSetType writes it, inside the buffer. swkbdConfigSetInitialText copies the text
    // into the keyboard's work buffer. swkbdShow writes at most `text.len()` bytes, the NUL
    // included.
    let rc = unsafe {
        let rc = swkbdCreate(config, 0);
        if rc != 0 {
            log::warn!("Switch keyboard: swkbdCreate failed with {rc:#x}");
            return None;
        }
        swkbdConfigMakePresetDefault(config);
        config.cast::<u8>().add(SWKBD_TYPE_OFFSET).cast::<u32>().write(SWKBD_TYPE_NORMAL);
        swkbdConfigSetInitialText(config, initial.as_ptr());
        let rc = swkbdShow(config, text.as_mut_ptr().cast(), text.len());
        swkbdClose(config);
        rc
    };
    if rc != 0 {
        log::debug!("Switch keyboard: swkbdShow returned {rc:#x}");
        return None;
    }
    let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    Some(String::from_utf8_lossy(&text[..end]).into_owned())
}
