use cfg_aliases::cfg_aliases;

fn main() {
    // The script doesn't depend on our code.
    println!("cargo:rerun-if-changed=build.rs");

    // Setup cfg aliases.
    cfg_aliases! {
        // Systems.
        android_platform: { target_os = "android" },
        web_platform: { all(target_family = "wasm", target_os = "unknown") },
        macos_platform: { target_os = "macos" },
        ios_platform: { target_os = "ios" },
        windows_platform: { target_os = "windows" },
        apple: { any(target_os = "ios", target_os = "macos") },
        free_unix: { all(unix, not(apple), not(android_platform), not(target_os = "emscripten")) },
        redox: { target_os = "redox" },
        // Nintendo Switch homebrew.
        horizon_platform: { target_os = "horizon" },

        // Native displays. Horizon is in the unix target-family, so the desktop backends must be
        // gated off there explicitly; the horizon backend replaces them.
        x11_platform: { all(feature = "x11", free_unix, not(redox), not(horizon_platform)) },
        wayland_platform: { all(feature = "wayland", free_unix, not(redox), not(horizon_platform)) },
        orbital_platform: { redox },
    }

    // The Horizon backend calls libnx (nwindowGetDefault, nwindowGetDimensions), so a game that
    // builds winit links libnx with no build script of its own — same pattern as the cpal patch.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("horizon") {
        println!("cargo:rustc-link-search=native=/opt/devkitpro/libnx/lib");
        println!("cargo:rustc-link-lib=nx");
    }

    // Winit defined cfgs.
    println!("cargo:rustc-check-cfg=cfg(unreleased_changelogs)");
}
