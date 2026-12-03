//! Installed native and wasm code loading.
use mod_api::__private::game::Fields;
/// Load installed native and wasm code, register its dependency-ordered entries,
/// and start the engine. Keep the validated startup lease alive for the whole run.
pub fn main_with(
    mods: Vec<mod_api::ModEntry>,
    slots: &[crate::SlotListener],
    built: &'static [mod_api::__private::native::BuiltMod],
    startup: horizon_client::entry::Startup,
) {
    start(mods, slots, built, None, startup);
}

pub fn main_with_embedded(
    mods: Vec<mod_api::ModEntry>,
    built: &'static [mod_api::__private::native::BuiltMod],
    packages: &[horizon_mod_package::runtime::EmbeddedMod],
    startup: horizon_client::entry::Startup,
) {
    let runtime = horizon_mod_package::runtime::Runtime::embedded(built, packages)
        .expect("built-in mod packages must match their compiled inventory");
    start(mods, &[], built, Some(runtime), startup);
}

fn start(
    mods: Vec<mod_api::ModEntry>,
    slots: &[crate::SlotListener],
    built: &'static [mod_api::__private::native::BuiltMod],
    embedded: Option<horizon_mod_package::runtime::Runtime>,
    startup: horizon_client::entry::Startup,
) {
    horizon_engine_slots::install_seal(mod_points::__private::seal)
        .expect("engine seal provider must be installed once before startup");
    // Platform instrumentation must precede registration and the first mod guard.
    if let Err(error) = mod_api::__private::initialize() {
        eprintln!("Horizon: refusing startup because mod instrumentation is unavailable: {error}");
        std::process::exit(1);
    }
    if let Err(error) = horizon_engine_slots::install_platform(horizon_engine_slots::Platform {
        install_packages: mod_api::__private::install_packages,
        install_registration_data: mod_api::__private::install_registration_data,
        install_parts: mod_api::__private::install_parts,
        profiler_is_enabled: mod_api::__private::profiler::is_enabled,
        profiler_start: mod_api::__private::profiler::start,
        profiler_stop: mod_api::__private::profiler::stop,
        profiler_summary: mod_api::__private::profiler::summary,
        profiler_firefox_profile: mod_api::__private::profiler::firefox_profile,
    }) {
        eprintln!("Horizon: {error}");
        std::process::exit(1);
    }
    let native = embedded.unwrap_or_else(|| load_adjacent(built));
    mod_render::render::install();
    horizon_client::entry::start(
        native,
        |native, launch| {
            #[cfg(not(target_os = "horizon"))]
            let mut wasm =
                horizon_mod_wasm::load_installed(launch, &horizon_client::logging::player_dir());
            // The Switch loads no wasm code (docs/switch-next.md): nothing to add.
            #[cfg(target_os = "horizon")]
            let wasm = NoWasm::default();
            #[cfg_attr(target_os = "horizon", allow(unused_mut))]
            let mut mods = mods;
            #[cfg(not(target_os = "horizon"))]
            mods.extend(std::mem::take(&mut wasm.mods));
            // One installed dispatch order for both targets; ties retain bundle order.
            let code_manifests: Vec<_> = native
                .packages()
                .iter()
                .map(|p| &p.manifest)
                .chain(wasm.manifests.iter())
                .filter(|m| mods.iter().any(|entry| entry.fields().id == m.id))
                .collect();
            assert_eq!(
                code_manifests.len(),
                mods.len(),
                "loaded code has checked manifests"
            );
            let side = launch.installation_side();
            let declared: Vec<_> = code_manifests
                .iter()
                .map(|m| horizon_mod_package::dependencies::from_manifest(&m.dependencies, side))
                .collect();
            let inputs: Vec<_> = code_manifests
                .iter()
                .zip(&declared)
                .map(|(m, dependencies)| horizon_mod_package::dependencies::Mod {
                    id: &m.id,
                    version: &m.version,
                    has_api: true,
                    code: true,
                    dependencies,
                })
                .collect();
            let code_ids: std::collections::HashSet<_> =
                mods.iter().map(|entry| entry.fields().id).collect();
            let settings = horizon_mod_package::mod_list::ModList::load(&launch.context.game_dir);
            let content: Vec<_> = native
                .content_packages(
                    &launch.context.game_dir,
                    &settings.enabled,
                    &launch.context.dev_mods,
                )
                .collect();
            let manifests: Vec<_> = code_manifests
                .iter()
                .copied()
                .chain(
                    content
                        .iter()
                        .filter(|source| {
                            let manifest = &source.package.manifest;
                            let code = manifest.native.is_some() || manifest.wasm.is_some();
                            !code || !code_ids.contains(manifest.id.as_str())
                        })
                        .map(|source| &source.package.manifest),
                )
                .collect();
            let order = horizon_mod_package::dependencies::Overrides::read(
                &launch
                    .context
                    .game_dir
                    .join(horizon_mod_package::mod_list::DIR),
            )
            .and_then(|overrides| {
                let resolution = horizon_mod_package::dependencies::resolve_manifests(
                    &manifests, side, &overrides,
                )
                .map_err(|error| error.to_string())?;
                horizon_mod_package::dependencies::resolve_links(&inputs)
                    .map_err(|error| format!("code link requirements refused: {error}"))?;
                Ok(resolution)
            })
            .unwrap_or_else(|error| {
                eprintln!("Horizon: mod load refused: {error}");
                horizon_client::logging::flush();
                std::process::exit(1);
            });
            for warning in &order.warnings {
                log::warn!("Horizon: {warning}");
            }
            // What every level.dat this game saves records (`fml.LoadingModList`).
            let installed_code = order
                .order
                .iter()
                .map(|&i| manifests[i])
                .filter(|m| code_ids.contains(m.id.as_str()));
            horizon_client::save::level_mods::set_loaded(Some(world_code_records(
                native,
                installed_code,
            )));
            let mut entries: std::collections::BTreeMap<_, _> = mods
                .into_iter()
                .map(|entry| (entry.fields().id, entry))
                .collect();
            let mods: Vec<_> = order
                .order
                .into_iter()
                .filter(|&i| code_ids.contains(manifests[i].id.as_str()))
                .map(|i| entries.remove(manifests[i].id.as_str()).unwrap())
                .collect();
            let ids: Vec<_> = mods.iter().map(|entry| entry.fields().id).collect();
            mod_api::__private::install(mods.into());
            for &id in &ids {
                for slot in slots.iter().filter(|slot| slot.id() == id) {
                    if let Err(error) = mod_points::register(slot) {
                        log::error!("Horizon: {id}: {error}");
                        horizon_client::logging::flush();
                        std::process::exit(1);
                    }
                }
            }
            (ids, wasm)
        },
        code_runtime(),
        startup,
    );
}

/// Built-in client widgets do not define saved world data. Keep those mods out
/// of the world's code dependencies so the standard NRO can open that save.
fn world_code_records<'a>(
    native: &horizon_mod_package::runtime::Runtime,
    installed_code: impl Iterator<Item = &'a horizon_mod_package::Manifest>,
) -> Vec<horizon_client::save::level_mods::ModRecord> {
    installed_code
        .filter(|mod_| mod_.side != mod_api::Side::Client || !native.is_embedded(&mod_.id))
        .map(|mod_| horizon_client::save::level_mods::ModRecord {
            id: mod_.id.clone(),
            version: mod_.version.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_mod_package::{
        Manifest,
        runtime::{EmbeddedMod, Runtime},
    };
    use mod_api::{__private::native::BuiltMod, Side};

    #[test]
    fn embedded_client_hud_is_not_a_saved_world_dependency() {
        let runtime = Runtime::embedded(
            &[BuiltMod {
                id: "coords_hud",
                version: "3.0.0",
                side: Side::Client,
            }],
            &[EmbeddedMod {
                manifest: include_str!("../../horizon-coords-hud/horizon-mod.toml"),
                icon: include_bytes!("../../horizon-coords-hud/icon.png"),
                assets: &[],
            }],
        )
        .unwrap();
        let other = Manifest::parse(
            "id='other'\nname='Other'\nversion='1.0.0'\napi='0.2'\ncapabilities=['registries']\n",
        )
        .unwrap();
        let records = world_code_records(
            &runtime,
            [&runtime.packages()[0].manifest, &other].into_iter(),
        );
        assert_eq!(records.len(), 1);
        assert_eq!((&*records[0].id, &*records[0].version), ("other", "1.0.0"));
    }
}

#[cfg(not(target_os = "horizon"))]
fn load_adjacent(
    built: &'static [mod_api::__private::native::BuiltMod],
) -> horizon_mod_package::runtime::Runtime {
    let result = std::env::current_exe()
        .map_err(|error| error.to_string())
        .and_then(|exe| {
            horizon_mod_package::runtime::Runtime::load(&exe, built)
                .map_err(|error| error.to_string())
        });
    result.unwrap_or_else(|error| {
        eprintln!("Horizon: {error}");
        std::process::exit(1);
    })
}

#[cfg(target_os = "horizon")]
fn load_adjacent(
    _: &'static [mod_api::__private::native::BuiltMod],
) -> horizon_mod_package::runtime::Runtime {
    // libnx cannot resolve current_exe().
    horizon_mod_package::runtime::Runtime::default()
}

/// The Switch's stand-in for the wasm runtime's load result: no manifests.
#[cfg(target_os = "horizon")]
#[derive(Default)]
struct NoWasm {
    manifests: Vec<horizon_mod_package::Manifest>,
}

#[cfg(target_os = "horizon")]
fn code_runtime() -> horizon_client::entry::CodeRuntime {
    horizon_client::entry::CodeRuntime {
        initialize: |_| {},
        refusal: |_| None,
        startup_refused: |_| false,
    }
}

#[cfg(not(target_os = "horizon"))]
fn code_runtime() -> horizon_client::entry::CodeRuntime {
        horizon_client::entry::CodeRuntime {
            initialize: horizon_mod_wasm::initialize,
            refusal: |id| {
                horizon_mod_wasm::refusal(id).map(|reason| {
                use horizon_client::text::Text;
                match reason {
                    horizon_mod_wasm::Refusal::CompileTimeout { member, budget } => {
                        let source = match budget.threads {
                            Some(threads) => Text::translate_with_fallback("horizon.wasm.compile_default", "default for %s threads", &[Text::literal(threads.to_string())]),
                            None => Text::translate_with_fallback("horizon.wasm.compile_setting", "setting %s", &[Text::literal(horizon_mod_wasm::compile_budget::SETTING)]),
                        };
                        Text::translate_with_fallback("horizon.wasm.compile_timeout", "%s: compilation exceeded %s seconds (%s). Increase %s to allow more compile time.", &[
                            Text::literal(member),
                            Text::literal(budget.limit.as_secs_f64().to_string()),
                            source,
                            Text::literal(horizon_mod_wasm::compile_budget::SETTING),
                        ]).plain()
                    }
                    horizon_mod_wasm::Refusal::CompileSetting(error) => {
                        use horizon_mod_wasm::compile_budget::{SETTING, SettingError};
                        match error {
                            SettingError::InvalidValue(value) => Text::translate_with_fallback(
                                "horizon.wasm.compile_setting_invalid",
                                "Invalid %s=%s: expected positive finite seconds.",
                                &[Text::literal(SETTING), Text::literal(format!("{value:?}"))],
                            ).plain(),
                            SettingError::File { path, why } => Text::translate_with_fallback(
                                "horizon.wasm.compile_setting_file",
                                "Cannot read %s from %s: %s",
                                &[Text::literal(SETTING), Text::literal(path.display().to_string()), Text::literal(why)],
                            ).plain(),
                        }
                    }
                    horizon_mod_wasm::Refusal::CompileUnavailable { member, budget, why } => {
                        Text::translate_with_fallback(
                            "horizon.wasm.compile_unavailable",
                            "%s: cannot enforce the %s second compilation budget: %s. Restore a private writable .horizon-cache/wasm directory and a working compiler executable.",
                            &[Text::literal(member), Text::literal(budget.limit.as_secs_f64().to_string()), Text::literal(why)],
                        ).plain()
                    }
                    other => other.to_string(),
                }
            })
            },
            startup_refused: |id| {
                horizon_mod_wasm::refused()
                    .iter()
                    .any(|(owner, _)| owner == id)
            },
        }
}
