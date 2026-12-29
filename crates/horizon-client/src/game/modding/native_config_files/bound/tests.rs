use super::*;
use horizon_hooks::native::{Factory, Owner, Registry};
use std::fs;

struct Provider(&'static str);

impl Factory for Provider {
    fn id(&self) -> &'static str {
        self.0
    }

    fn start(&self, _: u64) -> Box<dyn Owner> {
        panic!("selecting an owner must not start a client")
    }
}

fn claim(profile: &Path, provider: &'static Provider) -> Binding {
    let mut registry = Registry::default();
    registry.register(provider).unwrap();
    Binding::claim(profile, &registry, &[provider.id()], provider.id()).unwrap()
}

fn profile() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(".native-profile"),
        b"horizon-nx-native-v1\n",
    )
    .unwrap();
    root
}

fn read_op(name: &str) -> DataOp {
    DataOp::Read {
        path: name.into(),
        limit: 8,
    }
}

fn replace_op(name: &str, bytes: &[u8]) -> DataOp {
    DataOp::Replace {
        path: name.into(),
        bytes: bytes.to_vec(),
    }
}

fn probe(name: &str) -> DataOp {
    DataOp::Probe { path: name.into() }
}

#[test]
fn bound_paths_and_revoke() {
    let profile = profile();
    let root = profile.path();
    let mut registry = Registry::default();
    registry.register(&Provider("safe")).unwrap();
    registry.register(&Provider("other")).unwrap();
    let active = ["safe"];
    let bind = |owner| Binding::claim(root, &registry, &active, owner);
    assert!(bind("other").is_err());
    assert!(bind("unknown").is_err());
    assert!(Binding::claim(root, &registry, &["safe", "safe"], "safe").is_err());
    let binding = bind("safe").unwrap();
    assert!(bind("safe").is_err());
    assert_eq!(execute(&binding, probe("")), DataReply::Missing);
    assert!(!root.join("horizon-mod-data").exists());
    let run = |op| execute(&binding, op);
    assert_eq!(run(replace_op("folder/item", b"keep")), DataReply::Replaced);
    assert_eq!(run(probe("")), DataReply::Directory);
    assert_eq!(run(probe("folder")), DataReply::Directory);
    assert_eq!(run(probe("gone")), DataReply::Missing);
    assert_eq!(run(read_op("gone")), DataReply::Missing);
    let dir = root.join("horizon-mod-data/safe");
    let file = dir.join("folder/item");
    let outside = root.join("outside");
    fs::write(&outside, b"secret").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        std::os::unix::fs::symlink(root, dir.join("alias")).unwrap();
    }
    let unchanged = || {
        assert_eq!(fs::read(&file).unwrap(), b"keep");
        assert_eq!(fs::read(&outside).unwrap(), b"secret");
    };
    for name in [
        "",
        "../outside",
        "../../outside",
        "folder/../outside",
        "a//b",
        "sdmc:/outside",
        "temp.12-0.TMP",
        ".42-9.tmp/item",
        ".1-2.tmp",
        "item.bh-replaced",
        "dir.BH-RePlAcEd/item",
        outside.to_str().unwrap(),
        #[cfg(unix)]
        "link",
        #[cfg(unix)]
        "alias/outside",
    ] {
        for op in [read_op(name), replace_op(name, b"bad")] {
            assert!(matches!(run(op), DataReply::Failed(_)), "{name}");
            unchanged();
        }
    }
    assert!(matches!(run(probe("folder/item")), DataReply::Failed(_)));
    assert!(matches!(run(probe("FOLDER")), DataReply::Failed(_)));
    assert_eq!(
        run(DataOp::Read {
            path: "folder/item".into(),
            limit: 3
        }),
        DataReply::Failed(DataStage::Limit)
    );
    unchanged();
    fs::File::create(dir.join("huge"))
        .unwrap()
        .set_len(DATA_FILE_MAX + 1)
        .unwrap();
    assert_eq!(
        run(DataOp::Read {
            path: "huge".into(),
            limit: usize::MAX
        }),
        DataReply::Failed(DataStage::Limit)
    );
    unchanged();
    fs::remove_file(root.join(".native-profile")).unwrap();
    assert_eq!(
        run(replace_op("folder/item", b"bad")),
        DataReply::Failed(DataStage::Binding)
    );
    unchanged();
    fs::write(root.join(".native-profile"), b"horizon-nx-native-v1\n").unwrap();
    binding.revoke();
    let next = bind("safe").unwrap();
    assert_eq!(
        run(read_op("folder/item")),
        DataReply::Failed(DataStage::Binding)
    );
    assert_eq!(
        run(replace_op("folder/item", b"bad")),
        DataReply::Failed(DataStage::Binding)
    );
    unchanged();
    drop(binding);
    assert_eq!(
        execute(&next, read_op("folder/item")),
        DataReply::Read(b"keep".to_vec())
    );
}

#[test]
fn missing_is_distinct_from_a_failed_read() {
    let profile = profile();
    let binding = claim(profile.path(), &Provider("recovery"));
    let dir = profile.path().join("horizon-mod-data/recovery");
    let backup = dir.join("file.bh-replaced");
    let file = dir.join("file");
    let read = || execute(&binding, read_op("file"));
    fs::create_dir_all(&backup).unwrap();
    assert!(matches!(read(), DataReply::Failed(_)));
    fs::remove_dir(&backup).unwrap();
    fs::write(&backup, b"old").unwrap();
    fs::write(dir.join(".1-2.tmp"), b"partial").unwrap();
    assert_eq!(read(), DataReply::Read(b"old".to_vec()));
    fs::write(&file, b"too large").unwrap();
    assert_eq!(read(), DataReply::Failed(DataStage::Limit));
    fs::write(&file, b"current").unwrap();
    assert_eq!(read(), DataReply::Read(b"current".to_vec()));
    assert_eq!(read_exact_file(&b"ab"[..], 3, 8), Err(DataStage::Read));
    assert_eq!(read_exact_file(&b"abcd"[..], 3, 3), Err(DataStage::Read));
    assert_eq!(fs::read(&backup).unwrap(), b"old");
    assert_eq!(fs::read(&file).unwrap(), b"current");

    // Remove each observed file between the two real filesystem calls.
    for path in [&file, &backup] {
        let entries = fs::read_dir(&dir).unwrap();
        let listed = check_spelling("file", entries.map(|e| e.map(|e| e.file_name()))).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(
            files::perform(Ok((dir.clone(), "file".into(), listed)), read_op("file")),
            Err(DataStage::Probe)
        );
    }
    assert_eq!(read(), DataReply::Missing);
}

#[test]
fn replace_receipt_requires_install() {
    let profile = profile();
    let binding = claim(profile.path(), &Provider("writer"));
    let dir = profile.path().join("horizon-mod-data/writer");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("file");
    let leftover = dir.join(".2-0.tmp");
    fs::write(&leftover, b"unrelated").unwrap();
    for stage in [
        DataStage::Create,
        DataStage::Write,
        DataStage::Sync,
        DataStage::Close,
        DataStage::Replace,
    ] {
        fs::write(&file, b"old").unwrap();
        let write = || replace_op("file", b"new");
        FAIL_AT.set(Some(stage));
        assert_eq!(execute(&binding, write()), DataReply::Failed(stage));
        FAIL_AT.set(None);
        assert_eq!(
            execute(&binding, read_op("file")),
            DataReply::Read(b"old".to_vec())
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(execute(&binding, write()), DataReply::Replaced);
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(fs::read(&leftover).unwrap(), b"unrelated");
    }
}

#[test]
fn bound_read_outlives_hook() {
    use super::super::{FileRoot, tests::as_mod, write};
    let profile = profile();
    let root = FileRoot {
        path: profile.path().to_owned(),
        bulk: true,
    };
    let path = ConfigPath::new("sample.bin").unwrap();
    for (id, value) in [("first", 7), ("second", 9)] {
        as_mod(id, || write(&root, &path, &[value]).unwrap());
    }
    let first = claim(profile.path(), &Provider("first"));
    let second = claim(profile.path(), &Provider("second"));
    let op = as_mod("first", || read_op("sample.bin"));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            #[cfg(not(target_os = "horizon"))]
            assert!(matches!(
                super::super::resolve(&root, &path, false),
                Err(ConfigFileError::NoCallingMod)
            ));
            assert_eq!(execute(&first, op), DataReply::Read(vec![7]));
            as_mod("second", || {
                assert_eq!(
                    execute(&first, read_op("sample.bin")),
                    DataReply::Read(vec![7])
                );
                assert_eq!(
                    execute(&second, read_op("sample.bin")),
                    DataReply::Read(vec![9])
                );
            });
        });
    });
}

#[test]
fn only_one_outstanding_request_per_owner() {
    let profile = profile();
    let mut registry = Registry::default();
    registry.register(&Provider("queue")).unwrap();
    let mut host = Service::start(profile.path(), &registry, &["queue"], "queue").unwrap();
    assert!(host.ready());
    assert!(host.receive().is_none());
    let first = host.submit(replace_op("file", b"stored")).unwrap();
    assert!(!host.ready());
    assert_eq!(host.submit(probe("")), Err(DataStage::Busy));
    let receive = |host: &mut Service| {
        let start = Instant::now();
        loop {
            if let Some(reply) = host.receive() {
                break reply;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::yield_now();
        }
    };
    assert_eq!(receive(&mut host), (first, DataReply::Replaced));
    let second = host.submit(read_op("file")).unwrap();
    assert_ne!(first, second);
    assert_eq!(
        receive(&mut host),
        (second, DataReply::Read(b"stored".to_vec()))
    );
    assert!(host.receive().is_none());
    assert!(host.ready());
    // Simulate a lost worker after admission and before it posts a reply.
    host.requests.take();
    host.pending = Some(RequestId(99));
    assert!(host.has_pending());
    assert_eq!(
        receive(&mut host),
        (RequestId(99), DataReply::Failed(DataStage::Worker))
    );
    assert!(!host.has_pending());
    assert!(!host.ready());
    drop(host);
    let _next = Service::start(profile.path(), &registry, &["queue"], "queue").unwrap();
}

#[test]
fn replacing_a_marked_profile_does_not_redirect_a_binding() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("profile");
    let other = parent.path().join("original");
    let create = || {
        fs::create_dir(&root).unwrap();
        fs::write(root.join(".native-profile"), b"horizon-nx-native-v1\n").unwrap();
    };
    create();
    let binding = claim(&root, &Provider("writer"));
    let write = || execute(&binding, replace_op("file", b"original"));
    assert_eq!(write(), DataReply::Replaced);
    fs::rename(&root, &other).unwrap();
    create();
    assert_eq!(write(), DataReply::Failed(DataStage::Binding));
    assert!(!root.join("horizon-mod-data").exists());
    assert_eq!(
        fs::read(other.join("horizon-mod-data/writer/file")).unwrap(),
        b"original"
    );
}

#[test]
fn sd_access_uses_the_bound_owner_and_rejects_case_aliases() {
    use super::super::switch_bulk::bound_op;
    let profile = profile();
    let root = FileRoot {
        path: profile.path().to_owned(),
        bulk: true,
    };
    let run = |op| bound_op(&root, "owner", &ConfigPath::new("folder/file").unwrap(), op);
    assert_eq!(run(read_op("folder/file")), Ok(DataReply::Missing));
    assert_eq!(
        run(replace_op("folder/file", b"stored")),
        Ok(DataReply::Replaced)
    );
    let dir = profile.path().join("horizon-mod-data/owner/folder");
    fs::rename(dir.join("file"), dir.join("file.bh-replaced")).unwrap();
    assert_eq!(
        run(read_op("folder/file")),
        Ok(DataReply::Read(b"stored".to_vec()))
    );
    assert_eq!(
        run(replace_op("folder/file", b"next")),
        Ok(DataReply::Replaced)
    );
    assert!(!dir.join("file.bh-replaced").exists());
    let alias = ConfigPath::new("FOLDER/file").unwrap();
    assert_eq!(
        bound_op(&root, "owner", &alias, replace_op("FOLDER/file", b"bad")),
        Err(DataStage::Path)
    );
    assert_eq!(fs::read(dir.join("file")).unwrap(), b"next");
}

#[test]
fn a_backup_with_another_spelling_is_not_a_missing_file() {
    let profile = profile();
    let binding = claim(profile.path(), &Provider("spelling"));
    let dir = profile.path().join("horizon-mod-data/spelling");
    fs::create_dir_all(&dir).unwrap();
    let other = dir.join("File.bh-replaced");
    fs::write(&other, b"other").unwrap();
    for op in [read_op("file"), replace_op("file", b"new")] {
        assert!(matches!(execute(&binding, op), DataReply::Failed(_)));
        assert_eq!(fs::read(&other).unwrap(), b"other");
        assert!(!dir.join("file").exists());
    }
}

#[test]
fn the_same_sd_profile_has_one_writer_key() {
    let root = sd_key(Path::new("sdmc:/switch/sample")).unwrap();
    assert_eq!(sd_key(Path::new("/switch/Sample")).unwrap(), root);
    for path in [
        "sdmc:",
        "sdmc://",
        "sdmc:/.",
        "/",
        "sdmc:foo",
        "sdmc:/switch/../other",
        "relative",
    ] {
        assert_eq!(sd_key(Path::new(path)), Err(DataStage::Binding));
    }
}
