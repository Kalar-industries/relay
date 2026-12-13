use std::fmt;

use serde_json::Value;

use super::files::{self, Paths};

const MASK: &str = "••••";
const SHOWN_CHARS: usize = 4;
const MIN_CHARS_FOR_SUFFIX: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Claude,
    OpenAiCompatible,
}

impl Kind {
    const ALL: [Kind; 2] = [Kind::Claude, Kind::OpenAiCompatible];

    fn section(self) -> &'static str {
        match self {
            Kind::Claude => "claude",
            Kind::OpenAiCompatible => "openai-compatibility",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Kind::Claude => "Claude",
            Kind::OpenAiCompatible => "OpenAI-compatible",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(redacted)")
    }
}

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn masked(&self) -> String {
        let chars: Vec<char> = self.0.chars().collect();
        if chars.len() < MIN_CHARS_FOR_SUFFIX {
            return MASK.into();
        }
        let suffix: String = chars[chars.len() - SHOWN_CHARS..].iter().collect();
        format!("{MASK}{suffix}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub kind: Kind,
    pub group: usize,
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredKey {
    pub slot: Slot,
    pub name: String,
    pub disabled: bool,
    pub secret: Secret,
}

pub fn load(paths: &Paths) -> Result<Vec<StoredKey>, String> {
    Ok(files::validated_config(paths)?
        .map(|doc| list(&doc))
        .unwrap_or_default())
}

fn is_true(entry: &Value, field: &str) -> bool {
    entry.get(field) == Some(&Value::Bool(true))
}

fn list(doc: &Value) -> Vec<StoredKey> {
    let mut found = Vec::new();
    for kind in Kind::ALL {
        let groups = doc
            .get("api-keys")
            .and_then(|section| section.get(kind.section()))
            .and_then(Value::as_array);
        for (group_index, group) in groups.into_iter().flatten().enumerate() {
            let keys = group
                .get("keys")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let group_name = group
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{} group {}", kind.title(), group_index + 1));
            for (index, key) in keys.iter().enumerate() {
                let Some(secret) = key
                    .get("api-key")
                    .and_then(Value::as_str)
                    .filter(|k| !k.is_empty())
                else {
                    continue;
                };
                found.push(StoredKey {
                    slot: Slot {
                        kind,
                        group: group_index,
                        index,
                    },
                    name: if keys.len() > 1 {
                        format!("{group_name} · key {}", index + 1)
                    } else {
                        group_name.clone()
                    },
                    disabled: is_true(group, "disabled") || is_true(key, "disabled"),
                    secret: Secret(secret.to_string()),
                });
            }
        }
    }
    found
}

fn random_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("random source: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rejected {
    Unknown,
    Stale,
}

#[derive(Default)]
pub struct Registry {
    entries: Vec<(String, StoredKey)>,
}

impl Registry {
    pub fn replace(&mut self, keys: Vec<StoredKey>) -> Result<(), String> {
        let mut entries = Vec::with_capacity(keys.len());
        for key in keys {
            let reused = self
                .entries
                .iter()
                .find(|(_, known)| known.slot == key.slot && known.secret == key.secret)
                .map(|(id, _)| id.clone());
            let id = match reused {
                Some(id) => id,
                None => random_id()?,
            };
            entries.push((id, key));
        }
        self.entries = entries;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &StoredKey)> {
        self.entries.iter().map(|(id, key)| (id.as_str(), key))
    }

    pub fn select<'a>(
        &self,
        id: &str,
        current: &'a [StoredKey],
    ) -> Result<&'a StoredKey, Rejected> {
        let (_, known) = self
            .entries
            .iter()
            .find(|(known_id, _)| known_id == id)
            .ok_or(Rejected::Unknown)?;
        current
            .iter()
            .find(|key| key.slot == known.slot && key.secret == known.secret)
            .ok_or(Rejected::Stale)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const CLAUDE_A: &str = "sk-ant-fixture-aaaa-1111";
    const CLAUDE_B: &str = "sk-ant-fixture-bbbb-2222";
    const OPENAI: &str = "sk-openai-fixture-cccc-3333";

    fn fixture() -> Value {
        json!({"api-keys": {
            "claude": [
                {"base-url": "http://127.0.0.1:9", "keys": [{"api-key": CLAUDE_A}, {"api-key": CLAUDE_B, "disabled": true}]},
                {},
                {"name": "  ", "keys": [{"api-key": ""}, {"prefix": "x"}, "bad", {"api-key": 7}]},
            ],
            "openai-compatibility": [
                {"name": "local", "disabled": true, "keys": [{"api-key": OPENAI}]},
            ],
        }})
    }

    fn summary(keys: &[StoredKey]) -> Vec<(Kind, usize, usize, &str, bool, String)> {
        keys.iter()
            .map(|k| {
                (
                    k.slot.kind,
                    k.slot.group,
                    k.slot.index,
                    k.name.as_str(),
                    k.disabled,
                    k.secret.masked(),
                )
            })
            .collect()
    }

    #[test]
    fn lists_both_providers_with_disabled_and_multiple_keys() {
        let keys = list(&fixture());
        assert_eq!(
            summary(&keys),
            [
                (
                    Kind::Claude,
                    0,
                    0,
                    "Claude group 1 · key 1",
                    false,
                    "••••1111".into()
                ),
                (
                    Kind::Claude,
                    0,
                    1,
                    "Claude group 1 · key 2",
                    true,
                    "••••2222".into()
                ),
                (
                    Kind::OpenAiCompatible,
                    0,
                    0,
                    "local",
                    true,
                    "••••3333".into()
                ),
            ]
        );
        assert_eq!(keys[2].secret.expose(), OPENAI);
        assert!(list(&json!({})).is_empty());
        assert!(list(&json!({"api-keys": {"claude": {}}})).is_empty());
    }

    #[test]
    fn masks_short_and_multibyte_keys_safely() {
        assert_eq!(Secret("short-key".into()).masked(), MASK);
        assert_eq!(Secret("ééééééééé-12éé".into()).masked(), "••••12éé");
        assert_eq!(Secret("abcdefghijkl".into()).masked(), "••••ijkl");
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let keys = list(&fixture());
        let mut registry = Registry::default();
        registry.replace(keys.clone()).unwrap();
        let shown = format!("{keys:?}");
        for secret in [CLAUDE_A, CLAUDE_B, OPENAI] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(shown.contains("Secret(redacted)"));
    }

    #[test]
    fn ids_are_opaque_and_stable_until_the_key_changes() {
        let mut registry = Registry::default();
        registry.replace(list(&fixture())).unwrap();
        let first: Vec<String> = registry.entries().map(|(id, _)| id.into()).collect();
        assert_eq!(first.len(), 3);
        for id in &first {
            assert_eq!(id.len(), 32);
            for secret in [CLAUDE_A, CLAUDE_B, OPENAI] {
                assert!(!secret.contains(id.as_str()));
            }
        }
        registry.replace(list(&fixture())).unwrap();
        let again: Vec<String> = registry.entries().map(|(id, _)| id.into()).collect();
        assert_eq!(first, again);

        let mut changed = fixture();
        changed["api-keys"]["claude"][0]["keys"][0]["api-key"] = json!("sk-ant-fixture-new-9999");
        registry.replace(list(&changed)).unwrap();
        let after: Vec<String> = registry.entries().map(|(id, _)| id.into()).collect();
        assert_ne!(after[0], first[0]);
        assert_eq!(after[1..], first[1..]);
    }

    #[test]
    fn select_picks_the_listed_key_and_rejects_unknown_or_stale() {
        let keys = list(&fixture());
        let mut registry = Registry::default();
        registry.replace(keys.clone()).unwrap();
        let ids: Vec<String> = registry.entries().map(|(id, _)| id.into()).collect();

        for (id, secret) in ids.iter().zip([CLAUDE_A, CLAUDE_B, OPENAI]) {
            assert_eq!(registry.select(id, &keys).unwrap().secret.expose(), secret);
        }
        assert_eq!(registry.select("nope", &keys), Err(Rejected::Unknown));
        assert_eq!(registry.select("", &keys), Err(Rejected::Unknown));

        let mut replaced = fixture();
        replaced["api-keys"]["claude"][0]["keys"][1]["api-key"] = json!(CLAUDE_A);
        let replaced = list(&replaced);
        assert_eq!(registry.select(&ids[1], &replaced), Err(Rejected::Stale));
        assert_eq!(
            registry.select(&ids[0], &replaced).unwrap().secret.expose(),
            CLAUDE_A
        );

        let mut reordered = fixture();
        reordered["api-keys"]["claude"][0]["keys"] =
            json!([{"api-key": CLAUDE_B}, {"api-key": CLAUDE_A}]);
        let reordered = list(&reordered);
        assert_eq!(registry.select(&ids[0], &reordered), Err(Rejected::Stale));
        assert_eq!(registry.select(&ids[1], &reordered), Err(Rejected::Stale));

        assert_eq!(registry.select(&ids[2], &[]), Err(Rejected::Stale));
        registry.clear();
        assert_eq!(registry.select(&ids[0], &keys), Err(Rejected::Unknown));
    }
}
