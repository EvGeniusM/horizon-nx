"""One trusted, statically linked Switch port or an empty native registry."""
from dataclasses import dataclass
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib

from nx_build import archive, digest


@dataclass(frozen=True)
class Selection:
    game_rev: str | None
    owners: tuple[str, ...] = ()
    port_rev: str | None = None
    description: dict | None = None
    package: str | None = None
    source_hash: str | None = None
    resources: dict | None = None

    def verify(self, tree):
        if self.owners and digest(tree) != self.source_hash:
            raise ValueError(f"{self.owners[0]} source hash mismatch")


def port_root(port):
    root = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"],
                                        cwd=port.parent, text=True).strip()).resolve()
    return root, port.parent.resolve().relative_to(root) / port.name


def checked_path(tree, path, key):
    if (not isinstance(path, str) or not re.fullmatch(r"[a-zA-Z0-9_./-]+", path)
            or any(part in ("", ".", "..", ".git") for part in path.split("/"))):
        raise ValueError(f"{key}: unsafe path {path!r}")
    item = tree / path
    if not item.exists() or not item.resolve().is_relative_to(tree):
        raise ValueError(f"{key}: missing or external {path}")
    return item


def select(game_rev, tree, description, port_rev, base):
    source_hash = digest(tree)  # Reject symlinks before opening any descriptor or resource.
    document = tomllib.loads(checked_path(tree, description.as_posix(), "port").read_text())
    owner = document.get("id")
    if not isinstance(owner, str) or not re.fullmatch("[a-z][a-z0-9_]{0,63}", owner):
        raise ValueError(f"{description}: invalid id {owner!r}")

    def require(key, valid):
        if not valid:
            raise ValueError(f"{description}: {owner}: unsupported {key} {document.get(key)!r}")

    expected = dict(schema=1, target="switch", base=base, api="nx-native-v1",
                    register="register", dependencies=[])
    for key, value in expected.items():
        require(key, type(document.get(key)) is type(value) and document[key] == value)
    require("graphics", document.get("graphics", "deko3d") == "deko3d")
    requires = document.get("requires")
    known = {"map-host-v1", "map-host-v2", "native-data-v1"}
    require("requires", isinstance(requires, list)
            and all(isinstance(item, str) and item in known for item in requires)
            and len(set(requires)) == len(requires)
            and ("map-host-v1" not in requires or len(requires) == 1))
    conflicts = document.get("conflicts")
    require("conflicts", isinstance(conflicts, list) and all(isinstance(s, str) for s in conflicts)
            and owner not in conflicts)
    manifest = checked_path(tree, document.get("manifest"), "manifest")
    require("manifest", manifest.name == "Cargo.toml" and manifest.is_file())
    package = tomllib.loads(manifest.read_text()).get("package", {})
    name = package.get("name")
    require("manifest", isinstance(name, str) and re.fullmatch("[a-zA-Z0-9_-]+", name))
    version = document.get("version")
    require("version", isinstance(version, str) and re.fullmatch(r"\d+\.\d+\.\d+", version)
            and version == package.get("version"))
    require("resources", isinstance(document.get("resources"), list))
    resources = {}
    for path in document["resources"]:
        item = checked_path(tree, path, "resources")
        require("resources", item.is_dir() and not any(
            Path(path).is_relative_to(other) or Path(other).is_relative_to(path) for other in resources))
        resources[path] = digest(item)
    return Selection(game_rev, (owner,), port_rev, document, name, source_hash, resources)


def resolve(game_rev: str, port: Path | None, port_rev: str | None, *, destination=None) -> Selection:
    if not re.fullmatch("[0-9a-f]{40}", game_rev):
        raise ValueError("Expected full game revision")
    if port is None and port_rev is None:
        return Selection(game_rev)
    if port is None or not re.fullmatch("[0-9a-f]{40}", port_rev or ""):
        raise ValueError(f"{port}: expected --port and full --port-rev")
    root, description = port_root(port)
    try:
        resolved = subprocess.check_output(["git", "rev-parse", "--verify", port_rev + "^{commit}"],
                                           cwd=root, text=True, stderr=subprocess.PIPE).strip()
        if resolved != port_rev:
            raise ValueError("expected exact commit")
        cache = destination.parent if destination else tempfile.gettempdir()
        with archive(root, port_rev, cache) as tree:
            selection = select(game_rev, tree, description, port_rev, "0.3.8")
            if destination:
                tree.rename(destination)
            return selection
    except (ValueError, subprocess.CalledProcessError) as error:
        raise ValueError(f"{port} revision {port_rev}: {error}") from error


def host_version(game, requires):
    hooks = tomllib.loads((game / "crates/horizon-hooks/Cargo.toml").read_text())
    metadata = hooks["package"].get("metadata", {}).get("horizon", {})
    version = metadata.get("native-host", 1)
    if type(version) is not int or version not in (1, 2):
        raise ValueError(f"Unsupported native-host version {version!r}")
    if version == 1 and requires not in ([], ["map-host-v1"]):
        raise ValueError(f"Unsupported requires for native-host v1: {requires!r}")
    return version


def registration(game, selection, *, probe=False):
    manifest = """[workspace]
resolver = "2"
[package]
name = "nx-entry"
version = "0.1.0"
edition = "2024"
[dependencies]
horizon-platform = { path = "../horizon/crates/horizon-platform" }
"""
    version = None
    register = ""
    if selection.owners:
        folder = Path(selection.description["manifest"]).parent
        manifest += f'port = {{ package = "{selection.package}", path = "../port/{folder}" }}\n'
        requires = selection.description["requires"]
        version = host_version(game, requires)
        register = 'port::register(&mut registry).expect("native registration");'
        if version == 1:
            register += f'\n        assert_eq!(registry.has_map(), {json.dumps(bool(requires))});'
        else:
            register += f"""
        registry.validate_capabilities("{selection.owners[0]}", &{json.dumps(requires)})
            .expect("native host capabilities");"""
    checks = f"""        #[allow(unused_mut)]
        let mut registry = horizon_platform::native::Registry::default();
        {register}
        let owners: &[&str] = &{json.dumps(selection.owners)};
        assert_eq!(registry.ids(), owners);
        let resources: &[&str] = &{json.dumps(list(selection.resources or {}))};
        assert_eq!(registry.resources().collect::<Vec<_>>(), resources);"""
    if probe and version == 2:
        checks += '\n        registry.selected_ids(owners).expect("native selection");'
    return manifest, checks


def check_registration(probe, game, selection, target):
    """Run the same registration as the Switch entry without activating owners."""
    if not selection.owners:
        return
    manifest, checks = registration(game, selection, probe=True)
    (probe / "src").mkdir(parents=True)
    (probe / "Cargo.toml").write_text(manifest)
    shutil.copyfile(game / "Cargo.lock", probe / "Cargo.lock")
    (probe / "src/main.rs").write_text(f"""#![forbid(unsafe_code)]
fn main() {{
{checks}
}}
""")
    # As in the Switch build, let Cargo prune the game lock, then enforce its pins before compiling.
    cargo = ["cargo", "+1.100.0"]
    subprocess.run([*cargo, "tree", "-e", "normal,build"], cwd=probe, stdout=subprocess.DEVNULL, check=True)
    subprocess.run(["sh", game / "packaging/switch/check-native-lock.sh", game / "Cargo.lock",
                    probe / "Cargo.lock"], check=True)
    subprocess.run([*cargo, "run", "--locked", "--quiet", "--target-dir", target], cwd=probe, check=True)


def generate(entry, game, selection, features):
    entry.mkdir()
    root = (game / "Cargo.toml").read_text()
    # Keep the game's patch tables and profiles, rebasing relative patch paths.
    settings = root[root.index("[patch.crates-io]"):].replace('path = "third_party/', 'path = "../horizon/third_party/')
    manifest, checks = registration(game, selection)
    manifest += """horizon-game = { path = "../horizon/crates/horizon-game", default-features = false }
horizon-mod-package = { path = "../horizon/crates/horizon-mod-package", default-features = false, features = ["index"] }
"""
    manifest += "[features]\n" + "".join(f'{f} = ["horizon-game/{f}"]\n' for f in features)
    (entry / "Cargo.toml").write_text(manifest + settings)
    (entry / "src").mkdir()
    marker = f"NX_NATIVE_V1:{','.join(selection.owners)}:END"
    (entry / "src/main.rs").write_text(f"""#![forbid(unsafe_code)]
static GAME_IDENTITY: [u8; horizon_mod_package::game_identity::MARK.len()] =
    horizon_mod_package::game_identity::MARK;
fn main() {{
    horizon_game::run_main(|| {{
        std::hint::black_box(&GAME_IDENTITY);
        std::hint::black_box(b"{marker}");
{checks}
        registry.install(owners).expect("native installation");
        horizon_game::main();
    }});
}}
""")
    return marker.encode()
