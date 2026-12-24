//! Physical process information, frozen before any mod is loaded.
use horizon_mod_package::selection::{Argument, LaunchArguments};
use mod_api::{Dist, RuntimeEnvironment};
use std::sync::OnceLock;

static ENVIRONMENT: OnceLock<RuntimeEnvironment> = OnceLock::new();

/// Rust has no `current_exe` on Horizon. The homebrew loader passes the NRO path
/// as argv[0]; fall back to the working directory if that path was not supplied.
pub(crate) fn executable_dir() -> crate::Result<std::path::PathBuf> {
    #[cfg(target_os = "horizon")]
    let dir = horizon_nx::nro_dir()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    #[cfg(not(target_os = "horizon"))]
    let dir = std::env::current_exe()?
        .parent()
        .ok_or("missing executable directory")?
        .to_path_buf();
    Ok(dir)
}

#[cfg(any(test, target_os = "horizon"))]
fn frame_smoke(
    dir: &std::path::Path,
    cwd: &std::path::Path,
    (launch, loader_arg): (&LaunchArguments, Option<&std::ffi::OsStr>),
    smoke_root: &std::path::Path,
    frame: Option<&std::ffi::OsStr>,
    skip: Option<&std::ffi::OsStr>,
    bench: Option<&std::ffi::OsStr>,
) -> crate::Result<bool> {
    let one = Some(std::ffi::OsStr::new("1"));
    let root = matches!(dir.to_str(), Some("/" | "sdmc:" | "sdmc:/"));
    let Some(frame) = frame else {
        // A missing marker on the isolated SD must not start a legacy run.
        if root && skip == one && smoke_root.join("profile.hzb").try_exists()? {
            return Err("missing frame smoke marker".into());
        }
        return Ok(false);
    };
    if frame != "1"
        || skip != one
        || !root
        || !matches!(cwd.to_str(), Some("/" | "sdmc:" | "sdmc:/"))
        || bench != Some(std::ffi::OsStr::new("AtlasSpruce263"))
        || launch.context.game_dir != cwd.join("bench")
        || loader_arg.is_some()
        || launch.installation_side() != horizon_mod_package::manifest::Side::Client
    {
        return Err("invalid frame smoke launch".into());
    }
    let single = |name: &str, expected: &str| {
        let mut values = launch.rest.iter().filter_map(|arg| match arg {
            Argument::Value(key, value) if key == name => Some(value.as_str()),
            _ => None,
        });
        values.next() == Some(expected) && values.next().is_none()
    };
    if !single("--world", "AtlasSpruce263") || !single("--resources", "resources") {
        return Err("invalid frame smoke world or resources".into());
    }
    Ok(true)
}

#[test]
fn frame_session_smoke_arguments() {
    use std::{ffi::OsStr, path::Path};
    let root = Path::new("/");
    let args = LaunchArguments::parse(
        "--game-dir bench --resources resources --world AtlasSpruce263"
            .split_whitespace()
            .map(str::to_owned),
        root,
        root,
        None,
    )
    .unwrap();
    let one = Some(OsStr::new("1"));
    let store = tempfile::tempdir().unwrap();
    let bench = Some(OsStr::new("AtlasSpruce263"));
    let smoke = |dir: &Path, frame, skip, bench, extra| {
        frame_smoke(dir, root, (&args, extra), store.path(), frame, skip, bench)
    };
    assert!(!smoke(root, None, one, bench, None).unwrap());
    std::fs::write(store.path().join("profile.hzb"), []).unwrap();
    assert!(smoke(root, None, one, bench, None).is_err());
    assert!(smoke(root, one, None, bench, None).is_err());
    assert!(smoke(root, one, one, None, None).is_err());
    assert!(smoke(Path::new("/switch"), one, one, bench, None).is_err());
    assert!(smoke(Path::new("sdmc:"), one, one, bench, None).unwrap());
    assert!(smoke(root, one, one, bench, Some(OsStr::new("--headless"))).is_err());
}

#[cfg(any(test, target_os = "horizon"))]
fn native_profile(
    dir: Option<&std::path::Path>,
    assets: impl Iterator<Item = &'static str>,
) -> crate::Result<&std::path::Path> {
    use std::path::Component;
    let root = dir.ok_or("native profile requires an NRO directory")?;
    if !(root.is_absolute() || root.starts_with("sdmc:/"))
        || matches!(root.to_str(), Some("/" | "sdmc:" | "sdmc:/"))
        || root.components().any(|c| matches!(c, Component::ParentDir))
        || std::fs::read_to_string(root.join(".native-profile"))
            .as_deref()
            .ok()
            != Some("horizon-nx-native-v1\n")
    {
        return Err("invalid or missing isolated native profile marker".into());
    }
    for path in assets {
        if path.is_empty()
            || path.contains([':', '\\'])
            || !std::path::Path::new(path)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
            || !root.join(path).is_dir()
        {
            return Err(format!("invalid native resource directory {path}").into());
        }
    }
    Ok(root)
}

const SHARED_RESOURCES: &str = "sdmc:/switch/Horizon/resources";

#[cfg(any(test, target_os = "horizon"))]
fn native_launch(root: &std::path::Path) -> crate::Result<LaunchArguments> {
    // Share only the prepared game resources. Never inherit a launcher home,
    // a game directory, a session file or any other arguments from the main install.
    let shared = ["--resources", SHARED_RESOURCES];
    let args = match std::fs::read_to_string(root.join("args.txt")) {
        Ok(text) if text.split_whitespace().eq(shared) => Some(shared),
        Ok(_) => return Err("unsupported native profile args.txt".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    Ok(LaunchArguments::parse(
        args.into_iter().flatten().map(str::to_owned),
        root,
        std::path::Path::new("."),
        None,
    )?)
}

/// A native profile can read an existing index but must never rebuild the main installation's.
pub(crate) fn prepared_cache_target(
    root: &std::path::Path,
    native: bool,
) -> Option<std::path::PathBuf> {
    (!native || root != std::path::Path::new(SHARED_RESOURCES)).then(|| root.to_owned())
}

#[cfg(target_os = "horizon")]
pub(super) fn switch_launch_arguments() -> crate::Result<LaunchArguments> {
    if let Some(registry) = horizon_hooks::native::installed() {
        let dir = horizon_nx::nro_dir();
        let root = native_profile(dir.as_deref(), registry.resources())?;
        return native_launch(root);
    }
    let dir = executable_dir()?;
    let mut file_args = Vec::new();
    if let Ok(text) = std::fs::read_to_string(dir.join("args.txt")) {
        for line in text.lines() {
            let args = line.split_once('#').map_or(line, |(args, _)| args);
            file_args.extend(args.split_whitespace().map(str::to_owned));
        }
    }
    if !file_args.is_empty() {
        // The game logger is initialized after validation. libnx redirects stderr
        // to the Switch log already, including for an invalid command line.
        eprintln!(
            "Horizon: args.txt next to the NRO supplied: {}",
            file_args.join(" ")
        );
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| dir.clone());
    let mut launch = LaunchArguments::parse(
        std::env::args().skip(1).chain(file_args),
        &cwd,
        // horizon_nx::init already entered the NRO's folder. A devoptab path
        // like sdmc:/foo is not absolute to Rust's Unix Path::join.
        std::path::Path::new("."),
        std::env::var_os("HORIZON_HOME").as_deref(),
    )?;
    let installed = dir == std::path::Path::new("sdmc:/switch/Horizon-036M-Atlas-Bench");
    let smoke_root = std::path::Path::new("/switch/Horizon-036M-Atlas-Bench-Smoke");
    let smoke = frame_smoke(
        &dir,
        &cwd,
        (&launch, std::env::args_os().nth(1).as_deref()),
        smoke_root,
        std::env::var_os("HORIZON_NX_FRAME_SMOKE").as_deref(),
        std::env::var_os("HORIZON_NX_SKIP_ROMFS").as_deref(),
        std::env::var_os("HORIZON_ATLAS_BENCH").as_deref(),
    )?;
    let session = if smoke {
        Some(crate::atlas_session::begin_smoke(
            smoke_root,
            std::path::Path::new("/"),
        )?)
    } else if installed {
        let root = std::path::Path::new("/switch/Horizon-036M-Atlas-Bench");
        if root.join("profile.hzb").try_exists()? {
            if std::env::var("HORIZON_ATLAS_BENCH").as_deref() != Ok("AtlasSpruce263")
                || launch.context.game_dir != cwd.join("bench")
                || !launch.rest.iter().any(|arg| {
                    matches!(arg, Argument::Value(key, value)
                    if key == "--world" && value == "AtlasSpruce263")
                })
            {
                return Err("invalid Atlas benchmark launch arguments".into());
            }
            let mut world = root.join("world.hzb");
            if !world.try_exists()? {
                world = "/switch/bench-reset/world.hzb".into();
            }
            Some(crate::atlas_session::begin(root, &world)?)
        } else if root.join("play/.atlas-play-v1").try_exists()? {
            return Err("missing Atlas profile.hzb".into());
        } else {
            None
        }
    } else {
        None
    };
    if let Some(session) = session {
        launch.context.game_dir = session.game.clone();
        launch.context.home = session.result.clone();
        for arg in &mut launch.rest {
            if let Argument::Value(key, value) = arg
                && key == "--smoke-report"
            {
                *value = session.result.join("report.json").display().to_string();
            }
        }
        eprintln!("Atlas benchmark results: {}", session.result.display());
    }
    // Use the same parsed argument as explicit --dedicated so installation and
    // hook dispatch see the server role before the game options are validated.
    if !dir.join("client.txt").exists()
        && !launch.is_information_request()
        && launch.installation_side() != horizon_mod_package::manifest::Side::Server
    {
        launch.rest.push(Argument::Dedicated(Vec::new()));
    }
    Ok(launch)
}

fn snapshot(launch: &LaunchArguments, enabled: Option<&str>) -> RuntimeEnvironment {
    let dedicated = launch
        .rest
        .iter()
        .any(|arg| matches!(arg, Argument::Dedicated(_)));
    let flag = launch.rest.iter().any(|arg| match arg {
        Argument::Switch(name) => name == "--game-tests",
        Argument::Dedicated(args) => super::dedicated_arguments::parse(args)
            .any(|arg| matches!(arg, Ok(("game-tests", None)))),
        _ => false,
    });
    RuntimeEnvironment::new(
        if dedicated {
            Dist::DedicatedServer
        } else {
            Dist::Client
        },
        horizon_core::VANILLA_VERSION.to_owned(),
        crate::crash::version(),
        flag || matches!(enabled, Some("1" | "true")),
    )
}

pub(crate) fn capture(launch: &LaunchArguments) {
    ENVIRONMENT
        .set(snapshot(
            launch,
            std::env::var("HORIZON_GAME_TESTS").ok().as_deref(),
        ))
        .expect("process runtime environment captured once");
}

pub(crate) fn get() -> &'static RuntimeEnvironment {
    ENVIRONMENT
        .get()
        .expect("process runtime environment captured before registration")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dedicated_tail_accepts_game_tests() {
        let args = ["--dedicated", "--game-tests"].map(str::to_owned);
        let launch = LaunchArguments::parse(
            args.into_iter(),
            std::path::Path::new("/"),
            std::path::Path::new("/"),
            None,
        )
        .unwrap();
        let info = snapshot(&launch, None);
        assert_eq!(info.dist(), Dist::DedicatedServer);
        assert!(info.game_tests_enabled());
    }

    #[test]
    fn physical_process_versions_and_test_opt_in() {
        for dedicated in [false, true] {
            for flag in [false, true] {
                let mut args = Vec::new();
                if flag {
                    args.push("--game-tests".to_owned());
                }
                if dedicated {
                    args.push("--dedicated".to_owned());
                }
                let launch = LaunchArguments::parse(
                    args.into_iter(),
                    std::path::Path::new("/"),
                    std::path::Path::new("/"),
                    None,
                )
                .unwrap();
                for env in [None, Some("0"), Some("false"), Some("1"), Some("true")] {
                    let info = snapshot(&launch, env);
                    assert_eq!(
                        info.dist(),
                        if dedicated {
                            Dist::DedicatedServer
                        } else {
                            Dist::Client
                        }
                    );
                    assert_eq!(info.game_version(), horizon_core::VANILLA_VERSION);
                    assert_eq!(info.horizon_version(), crate::crash::version());
                    assert_eq!(
                        info.game_tests_enabled(),
                        flag || matches!(env, Some("1" | "true"))
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod argument_tests {
    use super::*;

    #[test]
    fn game_test_flags_do_not_steal_option_operands() {
        for option in ["world", "universe", "port", "serverId", "pidFile"] {
            for before in [false, true] {
                for after in [false, true] {
                    let mut args = Vec::new();
                    if before {
                        args.push("--game-tests".to_owned());
                    }
                    args.extend([
                        "--dedicated".to_owned(),
                        format!("--{option}"),
                        "--game-tests".to_owned(),
                    ]);
                    if after {
                        args.push("--game-tests".to_owned());
                    }
                    let launch = LaunchArguments::parse(
                        args.into_iter(),
                        std::path::Path::new("/"),
                        std::path::Path::new("/"),
                        None,
                    )
                    .unwrap();
                    let info = snapshot(&launch, None);
                    assert_eq!(info.dist(), Dist::DedicatedServer);
                    assert_eq!(info.game_tests_enabled(), before || after, "{option}");
                }
            }
        }
        let launch = LaunchArguments::parse(
            ["--world", "--game-tests"].map(str::to_owned).into_iter(),
            std::path::Path::new("/"),
            std::path::Path::new("/"),
            None,
        )
        .unwrap();
        assert!(!snapshot(&launch, None).game_tests_enabled());
    }
}

#[test]
fn native_profile_requires_marker() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let marker = ".native-profile";
    std::fs::write(cwd.path().join(marker), "horizon-nx-native-v1\n").unwrap();
    assert!(native_profile(None, [].into_iter()).is_err());
    let root = Some(dir.path());
    assert!(native_profile(root, [].into_iter()).is_err());
    std::fs::write(dir.path().join(marker), "horizon-nx-native-v1\n").unwrap();
    assert!(native_profile(root, ["assets"].into_iter()).is_err());
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    assert_eq!(
        native_profile(root, ["assets"].into_iter()).unwrap(),
        dir.path()
    );
    assert!(native_profile(root, ["../"].into_iter()).is_err());
}

#[test]
fn native_profile_shares_only_resources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let args = root.join("args.txt");
    assert!(native_launch(root).unwrap().rest.is_empty());
    let resources = "sdmc:/switch/Horizon/resources";
    std::fs::write(&args, format!("--resources {resources}\n")).unwrap();
    let launch = native_launch(root).unwrap();
    assert_eq!(launch.context.game_dir, root);
    assert_eq!(launch.context.home, root);
    assert!(launch.context.dev_mods.is_empty());
    assert_eq!(
        launch.rest,
        [Argument::Value("--resources".into(), resources.into())]
    );
    let shared = std::path::Path::new(resources);
    assert_eq!(prepared_cache_target(shared, true), None);
    assert_eq!(
        prepared_cache_target(shared, false).as_deref(),
        Some(shared)
    );
    assert_eq!(prepared_cache_target(root, true).as_deref(), Some(root));
    for extra in ["--game-dir ../Horizon", "--home ..", "--session-file token"] {
        std::fs::write(&args, format!("--resources {resources} {extra}")).unwrap();
        assert!(native_launch(root).is_err());
    }
    std::fs::write(&args, "--resources ../Horizon/saves").unwrap();
    assert!(native_launch(root).is_err());
}
