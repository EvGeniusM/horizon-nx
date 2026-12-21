//! The PC packer and the player must agree on every action, even when an
//! edited archive has internally consistent hashes.
use super::{Digest, Pack, Sha256, Value, check};
use serde::ser::{Serialize, SerializeMap, Serializer};
use std::io;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FrameMode {
    Performance,
    Frames,
    Diagnostics,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameDetail {
    pub cpu_epsilon_us: Option<u64>,
    pub gpu: String,
    pub diagnostics: Vec<String>,
    pub memory_period_us: Option<u64>,
}

pub(super) struct Validated {
    pub variant: char,
    pub probes: u32,
    pub mode: FrameMode,
    pub detail: Option<FrameDetail>,
    pub requirements: Option<FrameRequirements>,
}

pub struct FrameLaunch {
    #[cfg_attr(not(target_os = "horizon"), allow(dead_code))]
    pub mode: FrameMode,
    #[cfg_attr(not(target_os = "horizon"), allow(dead_code))]
    pub detail: Option<FrameDetail>,
    #[cfg_attr(not(target_os = "horizon"), allow(dead_code))]
    pub requirements: Option<super::FrameRequirements>,
    pub capture: String,
    pub variant: char,
    pub smoke: bool,
    pub probes: u32,
    pub manifest_sha256: [u8; 32],
    pub route_sha256: [u8; 32],
    pub result: PathBuf,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameRequirements {
    pub components: Vec<FrameComponent>,
    pub runtime_sha256: String,
    pub render_path: String,
    pub backend: String,
    pub auto: Option<bool>,
    pub radar_mask: Option<u32>,
    pub expected_blips: Option<u32>,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameComponent {
    pub id: String,
    pub version: String,
    pub execution: String,
    pub sha256: String,
    pub probes: bool,
}

fn detailed_build(build: &Value) -> bool {
    build["frame_modes"] == serde_json::json!(["performance", "frames", "diagnostics"])
}

fn detail(meta: &Value, mode: FrameMode) -> io::Result<Option<FrameDetail>> {
    if mode == FrameMode::Performance {
        check(
            meta.get("frame_detail").is_none(),
            "unexpected frame detail",
        )?;
        return Ok(None);
    }
    check(detailed_build(&meta["build"]), "unsupported frame mode")?;
    let raw = &meta["frame_detail"];
    let detail: FrameDetail = serde_json::from_value(raw.clone())?;
    check(
        serde_json::to_value(&detail)? == *raw
            && detail.gpu == "frame_total"
            && if mode == FrameMode::Diagnostics {
                detail.diagnostics == ["memory"] && detail.memory_period_us == Some(10_000_000)
            } else {
                detail.diagnostics.is_empty() && detail.memory_period_us.is_none()
            },
        "invalid frame detail",
    )?;
    Ok(Some(detail))
}

pub(super) fn check_capabilities(build: &Value) -> io::Result<()> {
    if build.get("frame_evidence").is_none() && build.get("frame_modes").is_none() {
        return Ok(());
    }
    check(
        build["frame_evidence"] == 1
            && (build["frame_modes"] == serde_json::json!(["performance"])
                || detailed_build(build))
            && build["frame_route_version"] == 3
            && build["capture_log"] == true
            && build["features"].as_array().is_some_and(|features| {
                features.iter().any(|f| f == "switch-mods")
                    && features.iter().any(|f| f == "deko3d")
            }),
        "invalid frame capabilities",
    )
}

fn requirements(
    meta: &Value,
    profile: &Pack,
    variant: char,
) -> io::Result<Option<FrameRequirements>> {
    if meta["build"].get("frame_evidence").is_none() {
        check(
            meta.get("frame_requirements").is_none(),
            "unexpected frame requirements",
        )?;
        return Ok(None);
    }
    let raw = &meta["frame_requirements"];
    let req: FrameRequirements = serde_json::from_value(raw.clone())?;
    let map = match variant {
        'A' => (None, None, None),
        'B' => (Some(true), Some(0), Some(0)),
        _ => (Some(true), Some(15), Some(1)),
    };
    let files = &profile.index.files;
    check(
        // Require explicit nulls for disabled map fields.
        serde_json::to_value(&req)? == *raw
            && req.render_path == "wgpu"
            && req.backend == "deko3d"
            && (req.auto, req.radar_mask, req.expected_blips) == map
            && files
                .get("bench/horizon-wasm-std.wasm")
                .is_some_and(|entry| entry.sha256 == req.runtime_sha256),
        "unexpected frame requirements",
    )?;
    let mut components = req.components.iter();
    for (id, name) in packages(variant) {
        check(
            components.next().is_some_and(|component| {
                component.id == id
                    && !component.version.trim().is_empty()
                    && component.execution == "wasm"
                    && component.probes == (id == "world_atlas")
                    && files
                        .get(&format!("bench/horizon-mods/{name}"))
                        .is_some_and(|entry| entry.size > 0 && entry.sha256 == component.sha256)
            }),
            "unexpected frame component",
        )?;
    }
    check(components.next().is_none(), "extra frame component")?;
    Ok(Some(req))
}

const PACKAGES: [(&str, &str); 3] = [
    ("appleskin_hzn", "appleskin_hzn-0.2.3.hmod"),
    ("world_atlas", "world_atlas-0.4.1.hmod"),
    ("zoom", "zoom-3.0.3.hmod"),
];

fn packages(variant: char) -> impl Iterator<Item = (&'static str, &'static str)> {
    PACKAGES
        .into_iter()
        .filter(move |(id, _)| variant != 'A' || *id != "world_atlas")
}

const SETUP: [&str; 6] = [
    "chat /gamemode spectator",
    "chat /tp @s 1456.5 205 1068.5 180 45",
    "chat /gamerule minecraft:max_entity_cramming 0",
    "chat /fill 1444 199 1056 1468 199 1080 minecraft:glass",
    "chat /fill 1455 200 1067 1457 201 1069 minecraft:glass",
    "chat /fill 1456 200 1068 1456 201 1068 minecraft:air",
];
const COW: &str = "chat /summon minecraft:cow 1456.5 200 1068.5 {NoAI:1b,PersistenceRequired:1b,Invulnerable:1b,Silent:1b}";
const COWS: usize = 100;
const LAST: usize = SETUP.len() + COWS;

#[derive(serde::Serialize)]
struct Route<'a> {
    name: &'static str,
    ticks: usize,
    steps: Steps<'a>,
}

struct Steps<'a>(&'a str);

impl Serialize for Steps<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Keep Python's insertion order ("2" precedes "10") and reject
        // duplicate JSON keys by comparing the complete canonical bytes.
        let mut steps = serializer.serialize_map(Some(LAST + 1))?;
        for (i, action) in SETUP
            .into_iter()
            .chain(std::iter::repeat_n(COW, COWS))
            .chain([self.0])
            .enumerate()
        {
            steps.serialize_entry(&i.to_string(), &[action])?;
        }
        steps.end()
    }
}

fn hex(value: &Value, len: usize) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == len
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

// SHA-256 of tools/atlas_bench.py launch_files(smoke, True) and
// mod_settings(variant). The PC integration tests stage all six combinations.
fn check_launch(meta: &Value, smoke: bool, variant: char) -> io::Result<()> {
    let hashes = &meta["sha256"];
    let expected = [
        (
            "bench/options.txt",
            if smoke {
                "0d3bce81f32b74d3264603dc2760963db5a53c64b7e931ffd7e60d995d0f1b0f"
            } else {
                "c4e9fa6c0265548e5d6ee72102bc8ec8ae76cf0b096a301ea4c42291e8870e61"
            },
        ),
        (
            "args.txt",
            if smoke {
                "306b5f5bc85a6411f6413af542120962d2fe66413ae9552230f4ac9c56844059"
            } else {
                "04840922f385e3fb1c4637078e21ca46227ceb467b15343ac8a75e501056ed12"
            },
        ),
        (
            "client.txt",
            "01ba4719c80b6fe911b091a7c05124b64eeece964e09c058ef8f9805daca546b",
        ),
        (
            "env.txt",
            if smoke {
                "b50a44617254d51bf0eb94ebdee0674d113704a5635a7d94ce0769bc201d1db8"
            } else {
                "623d348e75880cffae31e635d95837bd1bf8cd4944d1586048b910497a2829e2"
            },
        ),
        (
            "bench/horizon-mods.txt",
            if variant != 'A' {
                "a9675f6a90b9f929f3f2ce33ec69708d55b6fde69c25defde6c5fb69cb287cfe"
            } else {
                "1f85eea2dee45cf98771029511baf6d1bee15649941af43ec62aff0536a10998"
            },
        ),
    ];
    check(
        expected
            .into_iter()
            .all(|(name, hash)| hashes[name] == hash),
        "unexpected frame launch settings",
    )
}

pub(super) fn validate(
    meta: &Value,
    profile: &Pack,
    smoke: bool,
    marker: &str,
    route: &str,
) -> io::Result<Validated> {
    let (variant, probes) = match meta["variant"].as_str() {
        Some("A") => ('A', 0),
        Some("B") => ('B', 1),
        Some("C") => ('C', 1),
        _ => return Err(io::Error::other("unknown frame variant")),
    };
    let build = &meta["build"];
    check(
        meta["farm"] == "dense"
            && meta["scenario"] == "farm-idle-v1"
            && meta["smoke"] == smoke
            && meta["probes"] == probes
            && build["frame_route_version"] == 3
            && build["capture_log"] == true
            && hex(&meta["original"], 64)
            && hex(&build["revision"], 40)
            && build["inputs"].as_object().is_some_and(|inputs| {
                !inputs.is_empty() && inputs.values().all(|hash| hex(hash, 64))
            })
            && build["features"].as_array().is_some_and(|features| {
                features.iter().all(Value::is_string) && features.iter().any(|f| f == "switch-mods")
            })
            && build["sha256"] == meta["original"]
            && build["revision"] == meta["release"]["revision"]
            && meta["release"]["version"] == "0.3.6M",
        "incompatible frame profile",
    )?;
    check_launch(meta, smoke, variant)?;
    let files = &profile.index.files;
    let mods = "bench/horizon-mods/";
    let atlas = "bench/horizon-mods/.horizon-mod-data/world_atlas/";
    let radar = if variant == 'C' { "true" } else { "false" };
    let settings = [
        ("layer", "0"),
        ("minimap_size", "72"),
        ("show_waypoints", "true"),
        ("arrow", "true"),
        ("radar_hostile", radar),
        ("radar_passive", radar),
        ("radar_items", radar),
        ("radar_players", radar),
    ];
    let count = packages(variant).count() + if variant == 'A' { 0 } else { settings.len() };
    check(
        packages(variant).all(|(id, name)| {
            files
                .get(&format!("{mods}{name}"))
                .is_some_and(|entry| id != "world_atlas" || entry.size > 0)
        }) && files.keys().filter(|name| name.starts_with(mods)).count() == count,
        "unexpected frame packages",
    )?;
    if variant != 'A' {
        for (key, value) in settings {
            let hash = format!("{:x}", Sha256::digest(value.as_bytes()));
            check(
                files
                    .get(&format!("{atlas}{key}"))
                    .is_some_and(|entry| entry.sha256 == hash),
                "unexpected frame setting",
            )?;
        }
    }
    let expected = Route {
        name: if smoke {
            "atlas-farm-dense-v3-smoke"
        } else {
            "atlas-farm-dense-v3"
        },
        ticks: LAST,
        steps: Steps(marker),
    };
    check(
        serde_json::to_string_pretty(&expected)? == route,
        "unexpected frame route",
    )?;
    let mode = match meta["mode"].as_str() {
        Some("performance") => FrameMode::Performance,
        Some("frames") => FrameMode::Frames,
        Some("diagnostics") => FrameMode::Diagnostics,
        _ => return Err(io::Error::other("unknown frame mode")),
    };
    Ok(Validated {
        variant,
        probes,
        mode,
        detail: detail(meta, mode)?,
        requirements: requirements(meta, profile, variant)?,
    })
}
