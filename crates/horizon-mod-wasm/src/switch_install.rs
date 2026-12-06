//! Discover packaged code independently of whether it is enabled.
use crate::{Refusal, WasmPackage, dependency_owners};
use horizon_mod_package::{
    Manifest, Package, dependencies, find,
    manifest::Side,
    mod_list::{DIR, NATIVE_DIR},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Installed {
    pub wasm: Vec<WasmPackage>,
    pub content: Vec<Manifest>,
    pub refused: Vec<(String, Refusal)>,
}

pub(super) fn read_installed(
    game_dir: &Path,
    enabled: &BTreeSet<String>,
    dev: &[PathBuf],
) -> Installed {
    let mut paths = find(&game_dir.join(DIR));
    paths.extend(find(&game_dir.join(NATIVE_DIR)));
    paths.retain(|path| !dev.contains(path));
    paths.extend(dev.iter().cloned());

    let mut installed = Installed::default();
    let candidates: Vec<_> = paths
        .into_iter()
        .filter_map(|path| match Package::read(&path) {
            Ok(package) => Some((path, package)),
            Err(error) => {
                let id = horizon_mod_package::selection::package_error_id(&path)
                    .unwrap_or_else(|| path.display().to_string());
                installed
                    .refused
                    .push((id, Refusal::Package(format!("{}: {error}", path.display()))));
                None
            }
        })
        .collect();
    let mut by_id = BTreeMap::<_, Vec<_>>::new();
    for (path, package) in &candidates {
        by_id
            .entry(package.manifest.id.clone())
            .or_default()
            .push(path.clone());
    }

    let mut duplicates = BTreeSet::new();
    for (path, package) in candidates {
        let id = &package.manifest.id;
        let selected = enabled.contains(id) || dev.contains(&path);
        if package.manifest.wasm.is_none() && !package.is_native() {
            if selected {
                installed.content.push(package.manifest);
            }
            continue;
        }
        let same_id = &by_id[id];
        if same_id.len() > 1 {
            if duplicates.insert(id.clone()) {
                let paths = same_id
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                installed.refused.push((
                    id.clone(),
                    Refusal::DependencyOrder {
                        reason: format!("duplicate mod ID {id}: {paths}"),
                    },
                ));
            }
        } else if package.is_native() {
            installed.refused.push((
                id.clone(),
                Refusal::Package(format!(
                    "{}: native code needs a desktop build",
                    path.display()
                )),
            ));
        } else if selected {
            match package.wasm(&path) {
                Ok(module) => installed.wasm.push(WasmPackage {
                    manifest: package.manifest,
                    module,
                }),
                Err(error) => installed.refused.push((
                    id.clone(),
                    Refusal::Package(format!("{}: {error}", path.display())),
                )),
            }
        }
    }
    installed
}

/// Keep unrelated installs usable when a mod's declared dependency rules fail.
pub(super) fn refuse_dependencies<'a>(
    manifests: impl Iterator<Item = &'a Manifest>,
    refused: &mut Vec<(String, Refusal)>,
    side: Side,
    overrides: &dependencies::Overrides,
) {
    let mut manifests: Vec<_> = manifests
        .filter(|manifest| !refused.iter().any(|(id, _)| id == &manifest.id))
        .collect();
    while let Err(error) = dependencies::resolve_manifests(&manifests, side, overrides) {
        let owners = dependency_owners(&error);
        let reason = error.to_string();
        let previous = manifests.len();
        manifests.retain(|manifest| {
            if owners.contains(&manifest.id.as_str()) {
                refused.push((
                    manifest.id.clone(),
                    Refusal::DependencyOrder {
                        reason: reason.clone(),
                    },
                ));
                false
            } else {
                true
            }
        });
        if manifests.len() == previous {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{read_installed, refuse_dependencies};
    use horizon_mod_package::{
        Package,
        dependencies::Overrides,
        manifest::{Side, sha512_of},
        selection::content_packages,
    };
    use std::{fs, path::Path};

    fn archive(directory: &Path, file: &str, id: &str, section: &str, module: &[u8]) {
        let manifest = format!(
            "id='{id}'\nname='{id}'\nversion='1.0.0'\napi='0.2'\ncapabilities=['registries']\n{section}"
        );
        let files = if module.is_empty() {
            Vec::new()
        } else {
            vec![("mod.wasm", module)]
        };
        fs::write(
            directory.join(file),
            Package::write_files(&manifest, &files).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn switch_discovery_keeps_an_enabled_neighbor_and_reports_unavailable_files() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(horizon_mod_package::mod_list::DIR);
        fs::create_dir(&directory).unwrap();
        let module = wat::parse_str(
            r#"(module (@custom "dylink.0" "\01\04\00\00\00\00")
                (func (export "horizon_layout"))
                (func (export "horizon_in"))
                (func (export "horizon_hook")))"#,
        )
        .unwrap();
        let wasm = format!(
            "[wasm]\nsha512='{}'\ntoolchain='test'\nbuilt_with='test'\n",
            sha512_of(&module)
        );
        archive(&directory, "working.hmod", "working", &wasm, &module);
        archive(&directory, "disabled.hmod", "disabled", &wasm, &module);
        archive(&directory, "one.hmod", "duplicate", &wasm, &module);
        archive(&directory, "two.hmod", "duplicate", &wasm, &module);
        archive(&directory, "content.hmod", "content", "", &[]);
        archive(
            &directory,
            "missing-dependency.hmod",
            "missing_dependency",
            &format!("[dependencies]\nabsent='*'\n{wasm}"),
            &module,
        );
        archive(
            &directory,
            "incompatible.hmod",
            "incompatible",
            &format!("[incompatible]\nworking='*'\n{wasm}"),
            &module,
        );
        fs::write(directory.join("broken.hmod"), b"broken zip").unwrap();

        let native_manifest = format!(
            "id='native_only'\nname='Native'\nversion='1'\napi='0.2'\ncapabilities=['registries']\n[native]\ngame='26.3'\nhorizon='{}'\nmixins='{}'\n",
            "a".repeat(40),
            "b".repeat(40),
        );
        fs::write(
            directory.join("native-only.hmod"),
            Package::write_files(
                &native_manifest,
                &[
                    ("Cargo.toml", b"[package]\nname='example'\nversion='1'\n"),
                    ("src/lib.rs", b"pub fn hooks() {}"),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        let changed = root.path().join("changed-hash");
        fs::create_dir(&changed).unwrap();
        fs::write(
            changed.join("horizon-mod.toml"),
            format!("id='changed_hash'\nname='Changed'\nversion='1'\napi='0.2'\ncapabilities=['registries']\n{}", wasm.replace(&sha512_of(&module), &"a".repeat(128))),
        ).unwrap();
        fs::write(changed.join("mod.wasm"), &module).unwrap();

        let enabled = [
            "working",
            "duplicate",
            "content",
            "missing_dependency",
            "incompatible",
        ]
        .map(str::to_owned)
        .into();
        let mut installed = read_installed(root.path(), &enabled, &[changed]);
        refuse_dependencies(
            installed
                .wasm
                .iter()
                .map(|package| &package.manifest)
                .chain(&installed.content),
            &mut installed.refused,
            Side::Client,
            &Overrides::default(),
        );
        let refused = installed.refused;
        assert_eq!(
            installed
                .wasm
                .iter()
                .map(|p| p.manifest.id.as_str())
                .filter(|id| !refused.iter().any(|(owner, _)| owner == id))
                .collect::<Vec<_>>(),
            ["working"]
        );
        assert_eq!(refused.len(), 6);
        assert!(refused.iter().any(|(id, reason)| {
            id == "duplicate"
                && reason.to_string().contains("one.hmod")
                && reason.to_string().contains("two.hmod")
        }));
        assert!(
            refused
                .iter()
                .any(|(_, reason)| reason.to_string().contains("broken.hmod"))
        );
        assert!(refused.iter().any(|(id, reason)| {
            id == "native_only" && reason.to_string().contains("desktop build")
        }));
        assert!(
            refused.iter().any(|(id, reason)| {
                id == "changed_hash" && reason.to_string().contains("sha512")
            })
        );
        assert!(refused.iter().any(|(id, reason)| {
            id == "missing_dependency" && reason.to_string().contains("absent")
        }));
        assert!(refused.iter().any(|(id, reason)| {
            id == "incompatible" && reason.to_string().contains("incompatible with working")
        }));
        assert!(
            content_packages(root.path(), &enabled, &[])
                .any(|source| source.package.manifest.id == "content")
        );
    }

    #[test]
    fn an_unavailable_import_refuses_its_owner_and_leaves_the_other_group_loaded() {
        crate::test_stack::on_guest_stack(|| {
            let root = tempfile::tempdir().unwrap();
            let directory = root.path().join(horizon_mod_package::mod_list::DIR);
            fs::create_dir(&directory).unwrap();
            let std =
                wat::parse_str(r#"(module (@custom "dylink.0" "\01\04\00\00\00\00"))"#).unwrap();
            for (id, import) in [
                ("working", ""),
                (
                    "unavailable",
                    r#"(import "horizon" "Fixture::absent_import#0123456789abcdef" (func))"#,
                ),
            ] {
                let module = wat::parse_str(format!(
                    r#"(module
                        (@custom "dylink.0" "\01\04\00\00\00\00")
                        (import "env" "memory" (memory 1))
                        {import}
                        (func (export "horizon_layout") (result i64) i64.const {})
                        (func (export "horizon_in") (param i32) (result i32) i32.const 512)
                        (func (export "horizon_hook") (param i32) (result i64) {}))"#,
                    *mod_api::wire::LAYOUT,
                    crate::calls::answering::<&str>(&[], "i64.const 4"),
                ))
                .unwrap();
                let manifest = format!(
                    "[wasm]\nsha512='{}'\ntoolchain='test'\nbuilt_with='test'\n",
                    sha512_of(&module),
                );
                archive(&directory, &format!("{id}.hmod"), id, &manifest, &module);
            }
            let enabled = ["working", "unavailable"].map(str::to_owned).into();
            let installed = read_installed(root.path(), &enabled, &[]);
            assert!(installed.refused.is_empty());
            let loaded = crate::load(&std, installed.wasm);
            assert_eq!(
                loaded
                    .manifests
                    .iter()
                    .map(|m| m.id.as_str())
                    .collect::<Vec<_>>(),
                ["working"]
            );
            assert!(matches!(
                &loaded.refused[..],
                [(id, crate::Refusal::Call { call, changed: false })]
                    if id == "unavailable" && call == "Fixture::absent_import"
            ));
        });
    }
}
