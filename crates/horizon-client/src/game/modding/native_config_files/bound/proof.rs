//! Only the worker sees profile metadata. A grant names a host session and a
//! verified directory. Detaching the HUD does not redirect an outstanding job.
#[path = "proof/directory.rs"]
mod directory;
#[path = "proof/manifest.rs"]
mod manifest;

use super::{Binding, DataOp, DataReply, DataStage, MapSource, Request, Session, check_op};
use directory::Directory;
use horizon_hooks::native::map::Origin;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::atomic::Ordering};

#[derive(Default)]
pub(super) struct Grants {
    sessions: BTreeMap<Session, Access>,
    worlds: BTreeMap<String, World>,
}

struct Access {
    directory: String,
    dimension: String,
}

struct World {
    origin: Origin,
    manifest: [u8; 32],
    alternative: Option<String>,
    // Keeping each descriptor open prevents inode reuse. None records a
    // negative observation. Only our own exclusive creation may change it.
    directory: Option<Directory>,
    dimensions: BTreeMap<String, Option<Directory>>,
    reserved: std::collections::BTreeSet<String>,
    #[cfg(any(test, target_os = "horizon"))]
    observed: BTreeMap<String, Option<[u8; 32]>>,
}

fn walk(parent: &Directory, path: &str, create: bool) -> Result<Option<Directory>, DataStage> {
    let mut current = None;
    for name in path.split('/') {
        let here = current.as_ref().unwrap_or(parent);
        current = match here.child(name)? {
            Some(dir) => Some(dir),
            None if create => Some(here.create_child(name)?),
            None => return Ok(None),
        };
    }
    Ok(current)
}

fn unchanged(pin: &Option<Directory>, actual: &Option<Directory>) -> Result<(), DataStage> {
    match (pin, actual) {
        (None, None) => Ok(()),
        (Some(a), Some(b)) if a.same(b)? => Ok(()),
        _ => Err(DataStage::Binding),
    }
}

fn lookup(
    root: &Directory,
    owner: &str,
    path: &str,
    alternative: Option<&str>,
) -> Result<Option<Directory>, DataStage> {
    let Some(parent) = walk(root, &format!("horizon-mod-data/{owner}"), false)? else {
        return Ok(None);
    };
    if let Some(other) = alternative
        && walk(&parent, other, false)?.is_some()
    {
        return Err(DataStage::Binding);
    }
    walk(&parent, path, false)
}

impl Grants {
    pub(super) fn execute(
        &mut self,
        binding: &Binding,
        job: Request,
    ) -> Result<DataReply, DataStage> {
        // A release survives failure to reopen the profile or its marker.
        // Never allow a failed second verification to preserve an old grant.
        for &session in &job.release {
            self.remove(session);
        }
        if let DataOp::Verify { session, .. } = &job.op
            && self.sessions.contains_key(session)
        {
            self.remove(*session);
            return Err(DataStage::Binding);
        }
        if binding.revoked.load(Ordering::Acquire) {
            return Err(DataStage::Binding);
        }
        #[cfg(target_os = "horizon")]
        let _lock = super::super::switch_bulk::FILES
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = Directory::root(binding)?;
        self.run(&root, binding.writer.1, job)
    }

    fn run(&mut self, root: &Directory, owner: &str, job: Request) -> Result<DataReply, DataStage> {
        let session = job.session.ok_or(DataStage::Binding)?;
        if let DataOp::Verify {
            session: requested,
            candidates,
            dimension_dir,
        } = job.op
        {
            if requested != session {
                return Err(DataStage::Binding);
            }
            let source = job.source.ok_or(DataStage::Binding)?;
            return self.verify(root, owner, session, source, candidates, dimension_dir);
        }
        let access = self.sessions.get(&session).ok_or(DataStage::Binding)?;
        let world = self
            .worlds
            .get_mut(&access.directory)
            .ok_or(DataStage::Binding)?;
        world.perform(root, owner, access, job.op)
    }

    fn remove(&mut self, session: Session) {
        if let Some(old) = self.sessions.remove(&session)
            && !self
                .sessions
                .values()
                .any(|access| access.directory == old.directory)
        {
            self.worlds.remove(&old.directory);
        }
    }

    fn verify(
        &mut self,
        root: &Directory,
        owner: &str,
        session: Session,
        source: MapSource,
        candidates: [String; 2],
        dimension: String,
    ) -> Result<DataReply, DataStage> {
        let bytes = root.manifest()?;
        let manifest::Selection {
            directory,
            reserved,
        } = manifest::select(&bytes, owner, &source, &candidates, &dimension)?;
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        let current = directory == candidates[1];
        let alternative = candidates.into_iter().find(|s| *s != directory);
        let actual = lookup(root, owner, &directory, alternative.as_deref())?;
        let existed = actual.is_some();
        if !current && !existed {
            return Err(DataStage::Binding);
        }
        let level = match &actual {
            Some(parent) => parent.child(&dimension)?,
            None => None,
        };
        if let Some(world) = self.worlds.get_mut(&directory) {
            if world.manifest != digest
                || world.origin != source.origin
                || world.alternative != alternative
            {
                return Err(DataStage::Binding);
            }
            unchanged(&world.directory, &actual)?;
            #[cfg(any(test, target_os = "horizon"))]
            if matches!(root, Directory::Sd(_)) {
                world.check_observed(None)?;
            }
            if let Some(pin) = world.dimensions.get(&dimension) {
                unchanged(pin, &level)?;
            }
            world.dimensions.insert(dimension.clone(), level);
        } else {
            self.worlds.insert(
                directory.clone(),
                World {
                    origin: source.origin,
                    manifest: digest,
                    alternative,
                    directory: actual,
                    dimensions: BTreeMap::from([(dimension.clone(), level)]),
                    reserved,
                    #[cfg(any(test, target_os = "horizon"))]
                    observed: BTreeMap::new(),
                },
            );
        }
        self.sessions.insert(
            session,
            Access {
                directory: directory.clone(),
                dimension,
            },
        );
        Ok(DataReply::Verified { directory, existed })
    }
}

impl World {
    fn perform(
        &mut self,
        root: &Directory,
        owner: &str,
        access: &Access,
        op: DataOp,
    ) -> Result<DataReply, DataStage> {
        let path = check_op(&op)?;
        let relative = path
            .as_str()
            .strip_prefix(&access.directory)
            .and_then(|tail| tail.strip_prefix('/'))
            .ok_or(DataStage::Binding)?;
        // Metadata lives directly in the verified world. Any subdirectory
        // belongs to the exact dimension certified for this particular job.
        let (level, file) = match relative.split_once('/') {
            Some((level, tail)) if level == access.dimension => (true, tail),
            Some(_) => return Err(DataStage::Binding),
            None if self.reserved.contains(&relative.to_lowercase()) => {
                return Err(DataStage::Binding);
            }
            None => (false, relative),
        };
        let create = matches!(op, DataOp::Replace { .. });
        let digest: [u8; 32] = Sha256::digest(root.manifest()?).into();
        if self.manifest != digest {
            return Err(DataStage::Binding);
        }
        let actual = lookup(root, owner, &access.directory, self.alternative.as_deref())?;
        unchanged(&self.directory, &actual)?;
        // A metadata write can affect every open dimension. Check their
        // identities before creating anything or installing shared data.
        if let Some(base) = &actual {
            for (name, pin) in &self.dimensions {
                if create || name == &access.dimension {
                    unchanged(pin, &base.child(name)?)?;
                }
            }
        }
        #[cfg(any(test, target_os = "horizon"))]
        let reading = matches!(op, DataOp::Read { .. });
        #[cfg(any(test, target_os = "horizon"))]
        if matches!(root, Directory::Sd(_)) {
            // The requested read is checked against its digest below. Do
            // not re-read it here, but still check every other witness.
            self.check_observed(reading.then_some(relative))?;
        }
        if self.directory.is_none() && create {
            let path = format!("horizon-mod-data/{owner}/{}", access.directory);
            let (parent, name) = path.rsplit_once('/').ok_or(DataStage::Path)?;
            let parent = walk(root, parent, true)?.ok_or(DataStage::Create)?;
            self.directory = Some(parent.create_child(name)?);
        }
        let mut parent = self.directory.as_ref();
        if level && let Some(base) = parent {
            let pin = self
                .dimensions
                .get_mut(&access.dimension)
                .ok_or(DataStage::Binding)?;
            if pin.is_none() && create {
                *pin = Some(base.create_child(&access.dimension)?);
            }
            parent = pin.as_ref();
        }
        #[cfg(any(test, target_os = "horizon"))]
        let written = match &op {
            DataOp::Replace { bytes, .. } if matches!(root, Directory::Sd(_)) => {
                Some(<[u8; 32]>::from(Sha256::digest(bytes)))
            }
            _ => None,
        };
        let reply = file_op(parent, file, op)?;
        #[cfg(any(test, target_os = "horizon"))]
        if matches!(root, Directory::Sd(_)) {
            // With no directory descriptors on SD, never let a second read
            // silently replace the first observation with unrelated bytes.
            let snapshot = match &reply {
                DataReply::Read(bytes) => Some(Sha256::digest(bytes).into()),
                DataReply::Missing if reading => None,
                DataReply::Replaced => written,
                _ => return Ok(reply),
            };
            if written.is_none()
                && self
                    .observed
                    .get(relative)
                    .is_some_and(|old| old != &snapshot)
            {
                return Err(DataStage::Binding);
            }
            self.observed.insert(relative.into(), snapshot);
        }
        Ok(reply)
    }

    #[cfg(any(test, target_os = "horizon"))]
    fn check_observed(&self, reading: Option<&str>) -> Result<(), DataStage> {
        for (path, expected) in &self.observed {
            if Some(path.as_str()) == reading {
                continue;
            }
            let op = DataOp::Read {
                path: path.clone(),
                limit: super::DATA_FILE_MAX as usize,
            };
            match (file_op(self.directory.as_ref(), path, op)?, expected) {
                (DataReply::Missing, None) => {}
                (DataReply::Read(bytes), Some(saved))
                    if Sha256::digest(&bytes)[..] == saved[..] => {}
                _ => return Err(DataStage::Binding),
            }
        }
        Ok(())
    }
}

fn file_op(parent: Option<&Directory>, path: &str, op: DataOp) -> Result<DataReply, DataStage> {
    let Some(parent) = parent else {
        return Ok(DataReply::Missing);
    };
    if let Some((subdir, name)) = path.rsplit_once('/') {
        let Some(dir) = walk(parent, subdir, matches!(op, DataOp::Replace { .. }))? else {
            return Ok(DataReply::Missing);
        };
        dir.perform(name, op)
    } else {
        parent.perform(path, op)
    }
}

#[test]
fn sd_rechecks_each_observed_file_even_after_a_sibling_write() {
    use std::fs;
    let profile = tempfile::tempdir().unwrap();
    let data = profile.path().join("horizon-mod-data/writer/pool/one");
    fs::create_dir_all(data.join("first")).unwrap();
    fs::write(data.join("first/area"), b"original").unwrap();
    fs::write(
        profile.path().join(".native-bindings.json"),
        br#"{
        "version":1,"bindings":[{
          "owner":"writer","kind":"local","source":"demo",
          "directory":"pool/one","candidates":["pool/one","pool/one"],
          "dimensions":{"demo:one":"first","demo:two":"second"}
        }]}
    "#,
    )
    .unwrap();
    let root = Directory::sd(profile.path().into());
    let mut grants = Grants::default();
    let mut run = |op| {
        let source = matches!(op, DataOp::Verify { .. }).then(|| MapSource {
            origin: Origin::Local("demo".into()),
            dimension: "demo:one".into(),
        });
        grants.run(
            &root,
            "writer",
            Request {
                #[cfg(all(feature = "test-native-data", not(target_os = "horizon")))]
                failure: None,
                session: Some(1),
                source,
                op,
                release: Vec::new(),
            },
        )
    };
    let read = || DataOp::Read {
        path: "pool/one/first/area".into(),
        limit: 64,
    };
    let write = |path: &str| DataOp::Replace {
        path: format!("pool/one/{path}"),
        bytes: b"new".to_vec(),
    };
    assert!(matches!(
        run(DataOp::Verify {
            session: 1,
            candidates: ["pool/one".into(), "pool/one".into()],
            dimension_dir: "first".into()
        }),
        Ok(DataReply::Verified { existed: true, .. })
    ));
    for reserved in ["FIRST", "second", "SeCoNd"] {
        assert_eq!(run(write(reserved)), Err(DataStage::Binding));
    }
    assert_eq!(run(read()), Ok(DataReply::Read(b"original".to_vec())));
    assert_eq!(
        run(DataOp::Probe {
            path: "pool/one/first/sub".into()
        }),
        Ok(DataReply::Missing)
    );
    assert_eq!(run(write("first/sub/item")), Ok(DataReply::Replaced));
    assert_eq!(run(write("shared")), Ok(DataReply::Replaced));
    fs::rename(data.join("first"), data.join("prior")).unwrap();
    fs::create_dir(data.join("first")).unwrap();
    fs::write(data.join("first/area"), b"replaced").unwrap();
    // Keep the other observed bytes identical, replacing only the area.
    fs::create_dir(data.join("first/sub")).unwrap();
    fs::write(data.join("first/sub/item"), b"new").unwrap();
    fs::write(data.join("first/other"), b"unknown").unwrap();
    assert_eq!(run(read()), Err(DataStage::Binding));
    assert_eq!(
        run(DataOp::Read {
            path: "pool/one/first/other".into(),
            limit: 64
        }),
        Err(DataStage::Binding)
    );
    assert_eq!(run(write("first/area")), Err(DataStage::Binding));
    assert_eq!(fs::read(data.join("first/area")).unwrap(), b"replaced");
    assert_eq!(fs::read(data.join("prior/area")).unwrap(), b"original");
    assert_eq!(
        grants.verify(
            &root,
            "writer",
            2,
            MapSource {
                origin: Origin::Local("demo".into()),
                dimension: "demo:one".into()
            },
            ["pool/one".into(), "pool/one".into()],
            "first".into()
        ),
        Err(DataStage::Binding)
    );
}
