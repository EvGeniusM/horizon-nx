//! The game as the platform runs it, for an executable to start (docs/layers.md, "How a Horizon
//! crate plugs in"). The official executable (`horizon-official`, Horizon layer) registers its
//! hooks (`horizon_platform::hooks`) and then calls [`main`]; it never names an engine crate.
//!
//! An executable built on it:
//!
//! ```ignore
//! static GAME_IDENTITY: [u8; horizon_game::GAME_IDENTITY.len()] = horizon_game::GAME_IDENTITY;
//!
//! fn main() {
//!     horizon_game::run_main(|| {
//!         std::hint::black_box(&GAME_IDENTITY);
//!         my_crate::register();
//!         horizon_game::main();
//!     });
//! }
//! ```
//!
//! The platform's own parts register here, in [`main`], as they leave the engine (layer plan M6).
#![forbid(unsafe_code)]

/// Identifies an executable as the game for launcher imports, without an API version or build id.
pub const GAME_IDENTITY: [u8; horizon_mod_package::game_identity::MARK.len()] =
    horizon_mod_package::game_identity::MARK;

/// Runs the game with the hooks registered so far, and returns when it ends. Register hooks
/// (`horizon_platform::hooks::register`) before calling it.
pub fn main() {
    horizon_guest_stack::prepare_main();
    horizon_mod_host::exit_if_compile_child();
    let startup = horizon_client::entry::prepare();
    #[cfg(not(target_os = "horizon"))]
    std::hint::black_box(&horizon_mod_package::holder::CAPABILITY);
    #[cfg(all(target_os = "horizon", feature = "switch-mods"))]
    horizon_mod_host::main_with_embedded(
        vec![horizon_coords_hud::entry()],
        &[horizon_coords_hud::BUILT],
        &[horizon_mod_package::runtime::EmbeddedMod {
            manifest: horizon_coords_hud::MANIFEST,
            icon: horizon_coords_hud::ICON,
            assets: horizon_coords_hud::ASSETS,
        }],
        startup,
    );
    #[cfg(not(all(target_os = "horizon", feature = "switch-mods")))]
    horizon_mod_host::main_with(Vec::new(), &[], &[], startup);
}

/// Establish the executable main thread stack before initialization.
pub use horizon_guest_stack::prepare_main as prepare_main_stack;
/// Run an executable's whole `main` on a main thread stack the guest fits on.
#[cfg(not(target_os = "horizon"))]
pub use horizon_guest_stack::run_main;

/// Mount the Switch services and run the game on the port's main-thread stack.
#[cfg(target_os = "horizon")]
pub fn run_main(body: fn()) {
    horizon_nx::init();
    horizon_nx::run_on_main_stack(body);
}
