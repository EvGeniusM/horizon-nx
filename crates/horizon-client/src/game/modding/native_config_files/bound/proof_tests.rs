//! Exercise permissions through the same asynchronous host a native client receives.
use super::*;
use horizon_hooks::native::{
    Factory, Owner,
    map::{MapSource, Origin},
};
use serde_json::{Value, json};
use std::fs;

struct Writer;

impl Factory for Writer {
    fn id(&self) -> &'static str {
        "writer"
    }

    fn provides_map(&self) -> bool {
        true
    }

    fn capabilities(&self) -> &'static [&'static str] {
        &["native-data-v1", "map-host-v2"]
    }

    fn start(&self, _: u64) -> Box<dyn Owner> {
        panic!("binding a service must not start a client")
    }
}

const ONE: &str = "data/one";
const TWO: &str = "data/two";
const ITEM: &str = "data/one/item";
const MANIFEST: &str = ".native-bindings.json";

fn binding(source: &str, directory: &str) -> Value {
    json!({
        "owner": "writer", "kind": "local", "source": source, "directory": directory,
        "candidates": [directory, directory], "dimensions": {"namespace:level": "namespace_level"}
    })
}

fn paired_binding(directory: &str) -> Value {
    let mut entry = binding("река", directory);
    entry["candidates"] = json!([ONE, TWO]);
    entry
}

fn profile(bindings: &[Value]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join(".native-profile"),
        b"horizon-nx-native-v1\n",
    )
    .unwrap();
    let manifest = json!({"version": 1, "bindings": bindings});
    fs::write(dir.path().join(MANIFEST), manifest.to_string()).unwrap();
    dir
}

fn data(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("horizon-mod-data/writer")
}

fn source(origin: Origin) -> MapSource {
    MapSource {
        origin,
        dimension: "namespace:level".into(),
    }
}

fn start(dir: &tempfile::TempDir, origin: Origin) -> Service {
    let mut registry = Registry::default();
    registry.register(&Writer).unwrap();
    let mut service = Service::start(dir.path(), &registry, &["writer"], "writer").unwrap();
    service.attach(1, source(origin));
    service
}

fn verify(session: u64, old: &str, current: &str) -> DataOp {
    DataOp::Verify {
        session,
        candidates: [old.into(), current.into()],
        dimension_dir: "namespace_level".into(),
    }
}

fn verified(directory: &str, existed: bool) -> DataReply {
    DataReply::Verified {
        directory: directory.into(),
        existed,
    }
}

fn read(path: &str) -> DataOp {
    DataOp::Read {
        path: path.into(),
        limit: 32,
    }
}

fn write(path: &str) -> DataOp {
    DataOp::Replace {
        path: path.into(),
        bytes: b"saved".to_vec(),
    }
}

fn finish(host: &mut Service, request: Result<RequestId, DataStage>) -> DataReply {
    let id = match request {
        Ok(id) => id,
        Err(DataStage::Binding) => return DataReply::Failed(DataStage::Binding),
        Err(stage) => panic!("unexpected admission failure: {stage:?}"),
    };
    let start = Instant::now();
    loop {
        if let Some((actual, reply)) = host.receive() {
            assert_eq!(actual, id);
            assert!(host.ready());
            return reply;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        thread::yield_now();
    }
}

fn run(host: &mut Service, op: DataOp) -> DataReply {
    let request = host.submit(op);
    finish(host, request)
}

fn denied(host: &mut Service, op: DataOp) {
    let reply = run(host, op);
    assert!(matches!(reply, DataReply::Failed(_)), "{reply:?}");
}

#[test]
fn proof_is_required_after_restart() {
    let dir = profile(&[binding("exact", ONE)]);
    let root = data(&dir);
    let open = || start(&dir, Origin::Local("exact".into()));
    {
        let mut host = open();
        assert_eq!(run(&mut host, verify(1, ONE, ONE)), verified(ONE, false));
        assert_eq!(run(&mut host, read(ITEM)), DataReply::Missing);
        assert!(!root.exists());
        assert_eq!(run(&mut host, write(ITEM)), DataReply::Replaced);
        assert_eq!(
            run(&mut host, read(ITEM)),
            DataReply::Read(b"saved".to_vec())
        );
    }
    {
        let mut host = open();
        denied(&mut host, read(ITEM));
        denied(&mut host, write("data/one/extra"));
        assert!(!root.join("data/one/extra").exists());
        assert_eq!(run(&mut host, verify(1, ONE, ONE)), verified(ONE, true));
        assert_eq!(
            run(&mut host, read(ITEM)),
            DataReply::Read(b"saved".to_vec())
        );
    }
    fs::remove_file(dir.path().join(MANIFEST)).unwrap();
    let mut host = open();
    denied(&mut host, verify(1, ONE, ONE));
    denied(&mut host, read(ITEM));
    denied(&mut host, write("data/one/extra"));
    assert!(!root.join("data/one/extra").exists());
}

#[test]
fn only_the_proven_directory_can_open_or_be_created() {
    for (directory, existed) in [(ONE, true), (TWO, true), (TWO, false)] {
        let dir = profile(&[paired_binding(directory)]);
        let root = data(&dir);
        if existed {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let mut host = start(&dir, Origin::Local("река".into()));
        assert_eq!(
            run(&mut host, verify(1, ONE, TWO)),
            verified(directory, existed)
        );
        assert_eq!(root.join(directory).exists(), existed);
        let other = if directory == ONE { TWO } else { ONE };
        denied(&mut host, write(&format!("{other}/item")));
        denied(&mut host, write(&format!("{directory}/other/item")));
        let file = format!("{directory}/namespace_level/item");
        assert_eq!(run(&mut host, write(&file)), DataReply::Replaced);
        assert_eq!(fs::read(root.join(file)).unwrap(), b"saved");
        assert!(!root.join(other).exists());
    }
    let dir = profile(&[paired_binding(ONE)]);
    let mut host = start(&dir, Origin::Local("река".into()));
    denied(&mut host, verify(1, ONE, TWO));
    denied(&mut host, write(ITEM));
    assert!(!data(&dir).exists());
}

#[test]
fn a_request_cannot_omit_or_reverse_a_trusted_candidate() {
    let dir = profile(&[paired_binding(TWO)]);
    let root = data(&dir);
    fs::create_dir_all(root.join(TWO)).unwrap();
    let mut host = start(&dir, Origin::Local("река".into()));
    denied(&mut host, verify(1, TWO, TWO));
    denied(&mut host, verify(1, TWO, ONE));
    denied(&mut host, write("data/two/item"));
    assert!(!root.join("data/two/item").exists());
    assert_eq!(run(&mut host, verify(1, ONE, TWO)), verified(TWO, true));
}

#[test]
fn ambiguous_source_never_opens() {
    let prefix = "a".repeat(80);
    let mut dimensions = binding("exact", ONE);
    dimensions["dimensions"]["other:level"] = json!("namespace_level");
    let mut server = binding("exact", ONE);
    server["kind"] = json!("server");
    let local = || Origin::Local("exact".into());
    for (bindings, origin) in [
        (vec![binding("exact", ONE)], Origin::Server("exact".into())),
        (vec![binding("exact", ONE)], Origin::Local("Exact".into())),
        (vec![binding("exact", ONE), server], local()),
        (vec![binding("exact", ONE), binding("other", ONE)], local()),
        (
            vec![binding("exact", ONE), binding("other", "data/One")],
            local(),
        ),
        (
            vec![binding(&format!("{prefix}a"), ONE)],
            Origin::Local(format!("{prefix}b")),
        ),
        (vec![dimensions], local()),
    ] {
        let dir = profile(&bindings);
        let root = data(&dir);
        fs::create_dir_all(root.join(ONE)).unwrap();
        fs::write(root.join(ITEM), b"original").unwrap();
        let mut host = start(&dir, origin);
        denied(&mut host, verify(1, ONE, ONE));
        denied(&mut host, read(ITEM));
        denied(&mut host, write(ITEM));
        assert_eq!(
            fs::read(root.join(ITEM)).unwrap(),
            b"original",
            "{bindings:?}"
        );
    }
}

#[test]
fn neither_a_conflict_nor_a_probe_error_counts_as_absence() {
    for entry in [ONE, "data/One", "data/Two", "file", "unbound"] {
        let dir = profile(&[paired_binding(TWO)]);
        let root = data(&dir);
        fs::create_dir_all(root.join("data")).unwrap();
        if entry == ONE || entry == "file" {
            fs::create_dir(root.join(TWO)).unwrap();
        }
        if entry == "file" {
            fs::write(root.join(ONE), b"occupied").unwrap();
        } else if entry == "unbound" {
            fs::create_dir(root.join(ONE)).unwrap();
        } else {
            fs::create_dir(root.join(entry)).unwrap();
        }
        let mut host = start(&dir, Origin::Local("река".into()));
        denied(&mut host, verify(1, ONE, TWO));
        denied(&mut host, write("data/two/item"));
        assert!(!root.join("data/two/item").exists());
    }
}

#[test]
fn a_changed_manifest_or_ambiguous_marker_blocks_the_first_write() {
    for name in [MANIFEST, ".native-profile.bh-replaced"] {
        let dir = profile(&[binding("exact", ONE)]);
        let mut host = start(&dir, Origin::Local("exact".into()));
        assert_eq!(run(&mut host, verify(1, ONE, ONE)), verified(ONE, false));
        if name == MANIFEST {
            let manifest = json!({"version": 1, "bindings": [binding("other", ONE)]});
            fs::write(dir.path().join(name), manifest.to_string()).unwrap();
        } else {
            fs::copy(dir.path().join(".native-profile"), dir.path().join(name)).unwrap();
        }
        denied(&mut host, write(ITEM));
        assert!(!data(&dir).exists(), "{name}");
    }
}

#[test]
fn replacing_a_directory_after_read_does_not_redirect_a_write() {
    let dir = profile(&[binding("exact", ONE)]);
    let root = data(&dir);
    fs::create_dir_all(root.join(ONE)).unwrap();
    fs::write(root.join(ITEM), b"original").unwrap();
    let mut host = start(&dir, Origin::Local("exact".into()));
    assert_eq!(run(&mut host, verify(1, ONE, ONE)), verified(ONE, true));
    assert_eq!(
        run(&mut host, read(ITEM)),
        DataReply::Read(b"original".to_vec())
    );
    fs::rename(root.join(ONE), root.join("original")).unwrap();
    fs::create_dir(root.join(ONE)).unwrap();
    fs::write(root.join(ITEM), b"foreign").unwrap();
    denied(&mut host, write(ITEM));
    assert_eq!(fs::read(root.join(ITEM)).unwrap(), b"foreign");
    assert_eq!(fs::read(root.join("original/item")).unwrap(), b"original");
}

#[test]
fn pending_writes_keep_their_session_without_granting_the_next_one_access() {
    let dir = profile(&[binding("first", ONE), binding("next", TWO)]);
    let mut host = start(&dir, Origin::Local("first".into()));
    denied(&mut host, verify(2, ONE, ONE));
    assert_eq!(run(&mut host, verify(1, ONE, ONE)), verified(ONE, false));
    host.detach(1);
    host.attach(2, source(Origin::Local("next".into())));
    denied(&mut host, write(ITEM));
    denied(&mut host, write("data/two/item"));
    assert_eq!(run(&mut host, verify(2, TWO, TWO)), verified(TWO, false));
    let old = host.submit_for(1, write(ITEM));
    assert_eq!(finish(&mut host, old), DataReply::Replaced);
    denied(&mut host, read(ITEM));
    host.release_session(1);
    let expired = host.submit_for(1, write("data/one/extra"));
    assert!(matches!(finish(&mut host, expired), DataReply::Failed(_)));
    assert!(!data(&dir).join("data/one/extra").exists());
    assert_eq!(run(&mut host, write("data/two/item")), DataReply::Replaced);
    assert_eq!(fs::read(data(&dir).join(ITEM)).unwrap(), b"saved");
    assert_eq!(
        fs::read(data(&dir).join("data/two/item")).unwrap(),
        b"saved"
    );
}

#[test]
fn a_missing_marker_cannot_discard_a_session_release() {
    let dir = profile(&[binding("exact", ONE)]);
    let marker = dir.path().join(".native-profile");
    let held = dir.path().join("held");
    let mut host = start(&dir, Origin::Local("exact".into()));
    assert_eq!(run(&mut host, verify(1, ONE, ONE)), verified(ONE, false));
    host.detach(1);
    host.release_session(1);
    fs::rename(&marker, &held).unwrap();
    let request = host.submit_for(1, read(ITEM));
    assert!(matches!(finish(&mut host, request), DataReply::Failed(_)));
    fs::rename(&held, &marker).unwrap();
    let request = host.submit_for(1, write(ITEM));
    assert!(matches!(finish(&mut host, request), DataReply::Failed(_)));
    assert!(!data(&dir).join(ITEM).exists());
}

#[test]
fn replacing_a_read_dimension_blocks_writes_to_the_world_root() {
    let dir = profile(&[binding("exact", ONE)]);
    let world = data(&dir).join(ONE);
    let dimension = world.join("namespace_level");
    let original = world.join("original");
    fs::create_dir_all(&dimension).unwrap();
    fs::write(dimension.join("item"), b"original").unwrap();
    fs::write(world.join("item"), b"metadata").unwrap();
    let mut host = start(&dir, Origin::Local("exact".into()));
    assert_eq!(run(&mut host, verify(1, ONE, ONE)), verified(ONE, true));
    assert_eq!(
        run(&mut host, read("data/one/namespace_level/item")),
        DataReply::Read(b"original".to_vec())
    );
    fs::rename(&dimension, &original).unwrap();
    fs::create_dir(&dimension).unwrap();
    fs::write(dimension.join("item"), b"foreign").unwrap();
    denied(&mut host, write(ITEM));
    assert_eq!(fs::read(world.join("item")).unwrap(), b"metadata");
    assert_eq!(fs::read(original.join("item")).unwrap(), b"original");
    assert_eq!(fs::read(dimension.join("item")).unwrap(), b"foreign");
}
