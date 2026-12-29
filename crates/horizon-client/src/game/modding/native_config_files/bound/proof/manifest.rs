//! Validate the host's complete binding list before granting a directory.
//! Only the session identity comes from the game. Candidates are untrusted.
use super::super::{backup_name, is_temp};
use horizon_core::identifier::Identifier;
use horizon_hooks::native::{
    data::DataStage,
    map::{MapSource, Origin},
};
use mod_api::ConfigPath;
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, Visitor},
};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest<'a> {
    version: u8,
    #[serde(borrow)]
    bindings: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    owner: String,
    kind: String,
    source: String,
    directory: String,
    candidates: [String; 2],
    #[serde(deserialize_with = "dimensions")]
    dimensions: BTreeMap<String, String>,
}

// Derived struct decoders also accept positional arrays. Require named fields
// and deserialize the original JSON directly so duplicate fields stay visible.
fn object<'a, T: Deserialize<'a>>(text: &'a str) -> Result<T, DataStage> {
    if !text.trim_start().starts_with('{') {
        return Err(DataStage::Binding);
    }
    serde_json::from_str(text).map_err(|_| DataStage::Binding)
}

fn safe_name(name: &str) -> bool {
    ConfigPath::is_valid_name(name) && !is_temp(name) && backup_name(name).is_none()
}

fn dimensions<'de, D: Deserializer<'de>>(input: D) -> Result<BTreeMap<String, String>, D::Error> {
    struct Dimensions;
    impl<'de> Visitor<'de> for Dimensions {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a mapping from dimension IDs to unique directory names")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut ids = BTreeMap::new();
            let mut names = BTreeSet::new();
            while let Some((id, name)) = map.next_entry::<String, String>()? {
                if Identifier::parse_namespaced(&id).is_none()
                    || !safe_name(&name)
                    || !names.insert(name.to_lowercase())
                    || ids.insert(id, name).is_some()
                {
                    return Err(M::Error::custom("invalid or ambiguous dimension"));
                }
            }
            if ids.is_empty() {
                return Err(M::Error::custom("missing dimensions"));
            }
            Ok(ids)
        }
    }
    input.deserialize_map(Dimensions)
}

fn root<'a>(owner: &'a str, directory: &'a str) -> Result<Vec<&'a str>, DataStage> {
    if !safe_name(owner) || !directory.split('/').all(safe_name) {
        return Err(DataStage::Binding);
    }
    Ok(std::iter::once(owner).chain(directory.split('/')).collect())
}

fn disjoint(mut roots: Vec<Vec<&str>>) -> Result<(), DataStage> {
    // Sorting by folded components groups each subtree, including aliases of
    // intermediate directories. Siblings may share an exactly spelled parent.
    roots.sort_by_cached_key(|path| path.iter().map(|s| s.to_lowercase()).collect::<Vec<_>>());
    for pair in roots.windows(2) {
        let first_difference = pair[0].iter().zip(&pair[1]).find(|(a, b)| a != b);
        match first_difference {
            Some((a, b)) if a.to_lowercase() != b.to_lowercase() => {}
            _ => return Err(DataStage::Binding),
        }
    }
    Ok(())
}

pub(super) struct Selection {
    pub(super) directory: String,
    /// All dimension directories, including those not visited this session.
    pub(super) reserved: BTreeSet<String>,
}

pub(super) fn select(
    bytes: &[u8],
    owner: &str,
    source: &MapSource,
    candidates: &[String; 2],
    dimension_dir: &str,
) -> Result<Selection, DataStage> {
    let list: Manifest<'_> = object(std::str::from_utf8(bytes).map_err(|_| DataStage::Binding)?)?;
    if list.version != 1 {
        return Err(DataStage::Binding);
    }
    let entries = list
        .bindings
        .into_iter()
        .map(|raw| object::<Entry>(raw.get()))
        .collect::<Result<Vec<_>, _>>()?;
    let (kind, identity) = match &source.origin {
        Origin::Local(name) => ("local", name),
        Origin::Server(address) => ("server", address),
    };
    let mut identities = BTreeSet::new();
    let mut roots = Vec::new();
    let mut alternatives = BTreeSet::new();
    let mut selected = None;
    for entry in &entries {
        let valid_source = match entry.kind.as_str() {
            "local" => ConfigPath::is_valid_name(&entry.source),
            "server" => {
                !entry.source.is_empty()
                    && !entry
                        .source
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\'))
            }
            _ => false,
        };
        if !valid_source
            || !entry.candidates.contains(&entry.directory)
            || !identities.insert((&entry.owner, &entry.kind, entry.source.to_lowercase()))
        {
            return Err(DataStage::Binding);
        }
        roots.push(root(&entry.owner, &entry.directory)?);
        for candidate in &entry.candidates {
            if candidate != &entry.directory {
                alternatives.insert(root(&entry.owner, candidate)?);
            }
        }
        if entry.owner == owner && entry.kind == kind && &entry.source == identity {
            if &entry.candidates != candidates
                || entry.dimensions.get(&source.dimension).map(String::as_str)
                    != Some(dimension_dir)
            {
                return Err(DataStage::Binding);
            }
            selected = Some(entry);
        }
    }
    let selected = selected.ok_or(DataStage::Binding)?;
    // Two origins can share an absent alternative. Keep all chosen roots
    // separate so either direction of an alternative/owner conflict fails.
    roots.extend(alternatives);
    disjoint(roots)?;
    Ok(Selection {
        directory: selected.directory.clone(),
        reserved: selected
            .dimensions
            .values()
            .map(|name| name.to_lowercase())
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = r#"{"owner":"writer","kind":"local","source":"Тест","directory":"pool/one","candidates":["pool/other","pool/one"],"dimensions":{"demo:level":"first"}}"#;

    fn select_local(entries: &str, other: &str) -> Result<String, DataStage> {
        let json = format!(r#"{{"version":1,"bindings":[{entries}]}}"#);
        lookup(&json, other).map(|selection| selection.directory)
    }

    fn lookup(json: &str, other: &str) -> Result<Selection, DataStage> {
        select(
            json.as_bytes(),
            "writer",
            &MapSource {
                origin: Origin::Local("Тест".into()),
                dimension: "demo:level".into(),
            },
            &[other.into(), "pool/one".into()],
            "first",
        )
    }

    #[test]
    fn reserves_unvisited_dimensions_of_the_selected_world_only() {
        let local = ENTRY.replace(r#""first""#, r#""first","demo:other":"Second""#);
        let foreign = ENTRY.replace("writer", "reader").replace("first", "third");
        let json = format!(r#"{{"version":1,"bindings":[{local},{foreign}]}}"#);
        let selection = lookup(&json, "pool/other").unwrap();
        assert_eq!(
            selection.reserved,
            BTreeSet::from(["first".to_owned(), "second".to_owned()])
        );
    }

    #[test]
    fn exact_origin_and_dimension_are_scoped_to_owner_and_kind() {
        let server = ENTRY
            .replace("local", "server")
            .replace("pool/one", "pool/two");
        let independent = ENTRY.replace("writer", "reader");
        let entries = format!("{independent},{server},{ENTRY}");
        assert_eq!(select_local(&entries, "pool/other"), Ok("pool/one".into()));
        let same = ENTRY.replace("pool/other", "pool/one");
        assert_eq!(select_local(&same, "pool/one"), Ok("pool/one".into()));
        for mismatch in [
            ENTRY.replace("local", "server"),
            independent,
            ENTRY.replace("Тест", "тест"),
            ENTRY.replace("pool/one", "pool/One"),
            ENTRY.replace("demo:level", "demo:other"),
            ENTRY.replace("first", "First"),
        ] {
            assert_eq!(
                select_local(&mismatch, "pool/other"),
                Err(DataStage::Binding)
            );
        }
    }

    #[test]
    fn both_candidates_and_all_ancestors_must_be_unambiguous() {
        for other in [
            "pool/one",
            "pool/ONE",
            "pool/one/sub",
            "pool",
            "Pool/two",
            "pool/other",
            "pool/other/sub",
        ] {
            let second = ENTRY.replace("Тест", "another").replace("pool/one", other);
            assert_eq!(
                select_local(&format!("{ENTRY},{second}"), "pool/other"),
                Err(DataStage::Binding)
            );
        }
        for other in [
            "pool/ONE",
            "pool",
            "/root",
            "pool//two",
            "pool/../two",
            "a.3-1.TMP/b",
            "a/b.BH-replaced",
            "aux/data",
        ] {
            let invalid = ENTRY.replace("pool/other", other);
            assert_eq!(select_local(&invalid, other), Err(DataStage::Binding));
        }
        for source in ["Тест", "тест"] {
            let second = ENTRY
                .replace("Тест", source)
                .replace("pool/one", "pool/two");
            assert_eq!(
                select_local(&format!("{ENTRY},{second}"), "pool/other"),
                Err(DataStage::Binding)
            );
        }
    }

    #[test]
    fn another_origins_alternative_cannot_claim_the_selected_directory() {
        let second = ENTRY
            .replace("Тест", "another")
            .replace("pool/one", "pool/two");
        // Both point to the same unused alternative.
        assert_eq!(
            select_local(&format!("{ENTRY},{second}"), "pool/other"),
            Ok("pool/one".into())
        );
        for path in [
            "pool/one",
            "pool/ONE",
            "pool/one/child",
            "pool",
            "pool/../bad",
        ] {
            let conflict = second.replace("pool/other", path);
            assert_eq!(
                select_local(&format!("{ENTRY},{conflict}"), "pool/other"),
                Err(DataStage::Binding)
            );
        }
    }

    #[test]
    fn exact_ordered_candidates_are_required_for_every_entry() {
        assert_eq!(select_local(ENTRY, "pool/one"), Err(DataStage::Binding));
        let pair = r#""candidates":["pool/other","pool/one"],"#;
        let reversed = ENTRY.replace(pair, r#""candidates":["pool/one","pool/other"],"#);
        assert_eq!(
            select_local(&reversed, "pool/other"),
            Err(DataStage::Binding)
        );
        for replacement in [
            "",
            r#""candidates":["pool/one"],"#,
            r#""candidates":["pool/a","pool/b"],"#,
        ] {
            let other = ENTRY.replace(pair, replacement).replace("writer", "reader");
            assert_eq!(
                select_local(&format!("{ENTRY},{other}"), "pool/other"),
                Err(DataStage::Binding)
            );
        }
    }

    #[test]
    fn rejects_duplicate_keys_unknown_fields_and_dimension_aliases() {
        for extra in [
            r#""demo:level":"other""#,
            r#""demo:\u006cevel":"other""#,
            r#""demo:other":"FIRST""#,
            r#""demo:other":"first/sub""#,
            r#""demo:other":"a.bh-replaced""#,
            r#""unnamed":"second""#,
        ] {
            let invalid = ENTRY.replace(r#""demo:level""#, &format!(r#"{extra},"demo:level""#));
            assert_eq!(
                select_local(&invalid, "pool/other"),
                Err(DataStage::Binding)
            );
        }
        for header in [
            r#""version":2"#,
            r#""version":1,"version":1"#,
            r#""version":1,"extra":false"#,
        ] {
            let json = format!(r#"{{{header},"bindings":[{ENTRY}]}}"#);
            assert!(matches!(
                lookup(&json, "pool/other"),
                Err(DataStage::Binding)
            ));
        }
        for key in ["kind", "unexpected"] {
            let invalid = ENTRY.replacen('{', &format!(r#"{{"{key}":"local","#), 1);
            assert_eq!(
                select_local(&invalid, "pool/other"),
                Err(DataStage::Binding)
            );
        }
    }
}
