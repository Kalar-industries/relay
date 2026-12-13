use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::net::IpAddr;

use reqwest::Url;
use serde_json::{Value, json};

use super::priority::Provider;

const MASK: &str = "••••";
const SHOWN_CHARS: usize = 4;
const MIN_CHARS_FOR_SUFFIX: usize = 12;
pub const API_KEYS: &str = "api-keys";
pub const PARKED: &str = "relay-disabled-providers";
const ANTHROPIC: &str = "https://api.anthropic.com";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Claude,
    OpenAiCompatible,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Claude, Kind::OpenAiCompatible];

    pub fn section(self) -> &'static str {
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

    fn parse(section: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.section() == section)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Active,
    Parked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GroupSlot {
    pub kind: Kind,
    pub place: Place,
    pub index: usize,
}

impl GroupSlot {
    pub fn root(self) -> &'static str {
        match self.place {
            Place::Active => API_KEYS,
            Place::Parked => PARKED,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeySlot {
    pub group: GroupSlot,
    pub index: usize,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(redacted)")
    }
}

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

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
pub enum EndpointError {
    Missing,
    Unparsable,
    Scheme,
    RemoteHttp,
    Credentials,
    Query,
    Fragment,
}

impl fmt::Display for EndpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EndpointError::Missing => "Enter the provider base URL",
            EndpointError::Unparsable => "Base URL is not a valid URL",
            EndpointError::Scheme => "Base URL must start with https://",
            EndpointError::RemoteHttp => {
                "Plain http:// is allowed only for 127.0.0.1, ::1 or localhost"
            }
            EndpointError::Credentials => "Remove the user name and password from the base URL",
            EndpointError::Query => "Remove the ?query from the base URL",
            EndpointError::Fragment => "Remove the #fragment from the base URL",
        })
    }
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

pub fn parse_endpoint(text: &str) -> Result<Url, EndpointError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(EndpointError::Missing);
    }
    let url = Url::parse(text).map_err(|_| EndpointError::Unparsable)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(EndpointError::Credentials);
    }
    if url.query().is_some() {
        return Err(EndpointError::Query);
    }
    if url.fragment().is_some() {
        return Err(EndpointError::Fragment);
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(EndpointError::Unparsable);
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback(&url) => Ok(url),
        "http" => Err(EndpointError::RemoteHttp),
        _ => Err(EndpointError::Scheme),
    }
}

pub type Origin = (String, String, Option<u16>);

pub fn origin(url: &Url) -> Origin {
    (
        url.scheme().to_string(),
        url.host_str().unwrap_or_default().to_ascii_lowercase(),
        url.port_or_known_default(),
    )
}

fn shown(url: &Url) -> String {
    let mut text = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    if let Some(port) = url.port() {
        text.push_str(&format!(":{port}"));
    }
    text.push_str(url.path().trim_end_matches('/'));
    text
}

#[derive(Clone, Debug, PartialEq)]
pub enum Endpoint {
    Default,
    Url(String),
    Unsafe(Option<String>, EndpointError),
}

fn base_url(group: &Value) -> Option<&Value> {
    group
        .get("base-url")
        .filter(|v| !v.is_null() && v.as_str() != Some(""))
}

pub fn endpoint_of(kind: Kind, group: &Value) -> Endpoint {
    let Some(value) = base_url(group) else {
        return match kind {
            Kind::Claude => Endpoint::Default,
            Kind::OpenAiCompatible => Endpoint::Unsafe(None, EndpointError::Missing),
        };
    };
    let Some(text) = value.as_str() else {
        return Endpoint::Unsafe(None, EndpointError::Unparsable);
    };
    match parse_endpoint(text) {
        Ok(url) => Endpoint::Url(shown(&url)),
        Err(error) => Endpoint::Unsafe(
            Url::parse(text.trim())
                .ok()
                .filter(|url| url.host_str().is_some())
                .map(|url| shown(&url)),
            error,
        ),
    }
}

pub fn current_origin(kind: Kind, group: &Value) -> Option<Origin> {
    match base_url(group) {
        None if kind == Kind::Claude => Url::parse(ANTHROPIC).ok().map(|u| origin(&u)),
        None => None,
        Some(value) => parse_endpoint(value.as_str()?).ok().map(|u| origin(&u)),
    }
}

pub fn default_origin(kind: Kind) -> Option<Origin> {
    current_origin(kind, &json!({}))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupIssue {
    NotAnObject,
    Endpoint(EndpointError),
    MissingName,
    NoKeys,
    EmptyKey,
    DisabledFlag,
}

impl fmt::Display for GroupIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GroupIssue::NotAnObject => f.write_str("Provider entry is not readable"),
            GroupIssue::Endpoint(error) => error.fmt(f),
            GroupIssue::MissingName => f.write_str("Enter a provider name"),
            GroupIssue::NoKeys => f.write_str("Add at least one API key"),
            GroupIssue::EmptyKey => f.write_str("An API key is empty"),
            GroupIssue::DisabledFlag => {
                f.write_str("Claude groups cannot carry a disabled flag; Relay moves them instead")
            }
        }
    }
}

pub fn custom_name(group: &Value) -> &str {
    group
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

pub fn check_group(kind: Kind, group: &Value) -> Result<(), GroupIssue> {
    if !group.is_object() {
        return Err(GroupIssue::NotAnObject);
    }
    if kind == Kind::Claude && group.get("disabled").is_some() {
        return Err(GroupIssue::DisabledFlag);
    }
    if kind == Kind::OpenAiCompatible && custom_name(group).is_empty() {
        return Err(GroupIssue::MissingName);
    }
    if let Endpoint::Unsafe(_, error) = endpoint_of(kind, group) {
        return Err(GroupIssue::Endpoint(error));
    }
    let keys = group
        .get("keys")
        .and_then(Value::as_array)
        .filter(|keys| !keys.is_empty())
        .ok_or(GroupIssue::NoKeys)?;
    if keys.iter().any(|key| {
        key.get("api-key")
            .and_then(Value::as_str)
            .is_none_or(|k| k.trim().is_empty())
    }) {
        return Err(GroupIssue::EmptyKey);
    }
    Ok(())
}

pub fn group_list<'a>(doc: &'a Value, root: &str, kind: Kind) -> &'a [Value] {
    doc.get(root)
        .and_then(|section| section.get(kind.section()))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub fn slots(doc: &Value) -> Vec<(GroupSlot, &Value)> {
    let places = [
        (Kind::Claude, Place::Active),
        (Kind::Claude, Place::Parked),
        (Kind::OpenAiCompatible, Place::Active),
    ];
    let mut found = Vec::new();
    for (kind, place) in places {
        let probe = GroupSlot {
            kind,
            place,
            index: 0,
        };
        for (index, group) in group_list(doc, probe.root(), kind).iter().enumerate() {
            found.push((GroupSlot { index, ..probe }, group));
        }
    }
    found
}

pub fn group_at(doc: &Value, slot: GroupSlot) -> Option<&Value> {
    group_list(doc, slot.root(), slot.kind).get(slot.index)
}

pub fn display_name(slot: GroupSlot, group: &Value) -> String {
    match custom_name(group) {
        "" if slot.place == Place::Parked => {
            format!("Disabled {} group {}", slot.kind.title(), slot.index + 1)
        }
        "" => format!("{} group {}", slot.kind.title(), slot.index + 1),
        name => name.to_string(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisabledReason {
    Parked,
    Flag,
    AllExcluded { can_enable: bool },
}

pub fn wildcard(value: &Value) -> bool {
    value.as_str().is_some_and(|p| p.trim() == "*")
}

fn has_wildcard(list: &Value) -> bool {
    list.as_array()
        .is_some_and(|patterns| patterns.iter().any(wildcard))
}

fn all_excluded(group: &Value, key: &Value) -> bool {
    // The SDK inherits a missing or null list. An empty list overrides the group.
    key.get("excluded-models")
        .filter(|v| !v.is_null())
        .or_else(|| group.get("excluded-models"))
        .is_some_and(has_wildcard)
}

pub fn disabled_reason(slot: GroupSlot, group: &Value) -> Option<DisabledReason> {
    if slot.place == Place::Parked {
        return Some(DisabledReason::Parked);
    }
    if group["disabled"] == true {
        return Some(DisabledReason::Flag);
    }
    if slot.kind != Kind::Claude {
        return None;
    }
    let keys = group["keys"].as_array()?;
    if keys.is_empty() || !keys.iter().all(|k| all_excluded(group, k)) {
        return None;
    }
    let can_enable = keys.len() == 1
        && !has_wildcard(&group["excluded-models"])
        && [group, &keys[0]].iter().all(|v| {
            v.get("relay-model-exclusion-base").is_none()
                && v.get("relay-disabled-models").is_none()
        });
    Some(DisabledReason::AllExcluded { can_enable })
}

pub fn keys_of(doc: &Value) -> Vec<(KeySlot, Secret, bool)> {
    let mut found = Vec::new();
    for (group_slot, group) in slots(doc) {
        let keys = group
            .get("keys")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for (index, key) in keys.iter().enumerate() {
            let Some(secret) = key
                .get("api-key")
                .and_then(Value::as_str)
                .filter(|k| !k.is_empty())
            else {
                continue;
            };
            found.push((
                KeySlot {
                    group: group_slot,
                    index,
                },
                Secret(secret.to_string()),
                key.get("disabled") == Some(&Value::Bool(true)),
            ));
        }
    }
    found
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alias {
    pub name: String,
    pub alias: String,
}

pub fn aliases_in(list: Option<&Value>) -> Vec<Alias> {
    let text = |entry: &Value, field: &str| {
        entry
            .get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| Alias {
            name: text(entry, "name"),
            alias: text(entry, "alias"),
        })
        .filter(|a| !a.name.is_empty())
        .collect()
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct ModelAccess {
    pub id: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyModels {
    pub configured: Vec<Alias>,
    pub disabled: Vec<String>,
    pub exclusions: Vec<String>,
}

fn inherited<'a>(group: &'a Value, key: &'a Value, field: &str) -> &'a Value {
    key.get(field)
        .filter(|v| !v.is_null())
        .unwrap_or(&group[field])
}

impl KeyModels {
    pub fn read(group: &Value, key: &Value) -> Self {
        Self {
            configured: aliases_in(Some(inherited(group, key, "models"))),
            disabled: disabled_names(key.get("relay-disabled-models")),
            exclusions: inherited(group, key, "excluded-models")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        }
    }

    pub fn choices(&self, discovered: &[String]) -> Vec<ModelAccess> {
        let mut models = if self.configured.is_empty() {
            discovered
                .iter()
                .filter(|m| !excluded(&self.exclusions, m))
                .cloned()
                .collect()
        } else {
            self.configured
                .iter()
                .filter(|m| !excluded(&self.exclusions, m.route()))
                .map(|m| m.name.clone())
                .collect::<Vec<_>>()
        };
        models.extend(self.disabled.iter().cloned());
        models.sort();
        models.dedup();
        models
            .into_iter()
            .map(|id| ModelAccess {
                enabled: !self.disabled.contains(&id),
                id,
            })
            .collect()
    }
}

impl Alias {
    pub fn route(&self) -> &str {
        if self.alias.is_empty() {
            &self.name
        } else {
            &self.alias
        }
    }
}

pub fn excluded(patterns: &[String], model: &str) -> bool {
    let id = model.to_lowercase();
    patterns.iter().any(|pattern| {
        let pattern = pattern.trim().to_lowercase();
        let Some((head, tail)) = pattern.split_once('*') else {
            return pattern == id;
        };
        let Some(mut rest) = id.strip_prefix(head) else {
            return false;
        };
        let (middle, end) = tail.rsplit_once('*').unwrap_or(("", tail));
        let Some(body) = rest.strip_suffix(end) else {
            return false;
        };
        rest = body;
        for part in middle.split('*').filter(|p| !p.is_empty()) {
            let Some((_, next)) = rest.split_once(part) else {
                return false;
            };
            rest = next;
        }
        true
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyView {
    pub id: String,
    pub masked: String,
    pub ignored_flag: bool,
    pub all_excluded: bool,
    pub access: KeyModels,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderGroup {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub custom_name: String,
    pub endpoint: Endpoint,
    pub disabled: Option<DisabledReason>,
    pub keys: Vec<KeyView>,
    pub models: Vec<Alias>,
    pub disabled_models: Vec<String>,
    pub excluded_models: Vec<String>,
    pub headers: usize,
    pub issue: Option<GroupIssue>,
}

impl ProviderGroup {
    pub fn enabled(&self) -> bool {
        self.disabled.is_none()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OAuthModels {
    pub disabled_models: Vec<String>,
    pub provider: Provider,
    pub aliases: Vec<Alias>,
    pub excluded: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum KeyDraft {
    Keep(String),
    Replace(String, Secret),
    New(Secret),
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupDraft {
    pub kind: Kind,
    pub name: String,
    pub base_url: String,
    pub keys: Vec<KeyDraft>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    ToggleModel {
        key: Option<String>,
        group: Option<String>,
        provider: Provider,
        model: String,
        enabled: bool,
    },
    SaveGroup {
        group: Option<String>,
        draft: GroupDraft,
    },
    EnableExcluded {
        group: String,
    },
    SetEnabled {
        group: String,
        enabled: bool,
    },
    Delete {
        group: String,
        confirm: String,
    },
    GroupModels {
        group: String,
        models: Vec<Alias>,
    },
    OAuthModels {
        provider: Provider,
        aliases: Vec<Alias>,
        excluded: Vec<String>,
    },
}

pub fn check_sections(doc: &Value) -> Result<(), String> {
    if let Some(section) = doc.get(API_KEYS) {
        let providers = section
            .as_object()
            .filter(|p| !p.is_empty())
            .ok_or("api-keys must list Claude or OpenAI-compatible groups")?;
        for (section, groups) in providers {
            let kind = Kind::parse(section)
                .ok_or_else(|| format!("api-keys.{section} is not supported by Relay"))?;
            let groups = groups
                .as_array()
                .ok_or_else(|| format!("api-keys.{section} must be a list"))?;
            for (index, group) in groups.iter().enumerate() {
                let slot = GroupSlot {
                    kind,
                    place: Place::Active,
                    index,
                };
                let checked = match (kind, group.get("disabled")) {
                    (Kind::Claude, _) if !group.is_object() => Err(GroupIssue::NotAnObject),
                    (Kind::Claude, Some(_)) => Err(GroupIssue::DisabledFlag),
                    (Kind::Claude, None) => Ok(()),
                    (Kind::OpenAiCompatible, Some(Value::Bool(true))) => Ok(()),
                    (Kind::OpenAiCompatible, None | Some(Value::Bool(false))) => {
                        check_group(kind, group)
                    }
                    (Kind::OpenAiCompatible, Some(_)) => Err(GroupIssue::NotAnObject),
                };
                checked.map_err(|issue| {
                    format!(
                        "{} provider {}: {issue}",
                        kind.title(),
                        display_name(slot, group)
                    )
                })?;
            }
        }
    }
    if let Some(parked) = doc.get(PARKED) {
        let valid = parked.as_object().is_some_and(|sections| {
            !sections.is_empty()
                && sections.iter().all(|(name, groups)| {
                    name == Kind::Claude.section()
                        && groups
                            .as_array()
                            .is_some_and(|g| g.iter().all(Value::is_object))
                })
        });
        if !valid {
            return Err(format!("{PARKED} must hold only Claude groups"));
        }
    }
    Ok(())
}

pub fn sections(doc: &Value) -> Value {
    let get = |pointer: &str| doc.pointer(pointer).cloned().unwrap_or(Value::Null);
    json!({
        API_KEYS: get("/api-keys"),
        PARKED: get(&format!("/{PARKED}")),
        "model-alias": get("/oauth/model-alias"),
        "excluded-models": get("/oauth/excluded-models"),
        "disabled-models": get("/oauth/relay-disabled-models"),
        "model-exclusion-base":get("/oauth/relay-model-exclusion-base"),
    })
}

fn random_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("random source: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

struct Ids<T> {
    entries: Vec<(String, T)>,
}

impl<T> Default for Ids<T> {
    fn default() -> Self {
        Ids {
            entries: Vec::new(),
        }
    }
}

impl<T: PartialEq> Ids<T> {
    fn assign(&mut self, items: Vec<T>) -> Result<(), String> {
        let mut old = std::mem::take(&mut self.entries);
        for item in items {
            let id = match old.iter().position(|(_, known)| *known == item) {
                Some(found) => old.swap_remove(found).0,
                None => random_id()?,
            };
            self.entries.push((id, item));
        }
        Ok(())
    }

    fn get(&self, id: &str) -> Option<&T> {
        self.entries
            .iter()
            .find(|(known, _)| known == id)
            .map(|(_, item)| item)
    }

    fn id_of(&self, item: &T) -> &str {
        self.entries
            .iter()
            .find(|(_, known)| known == item)
            .map(|(id, _)| id.as_str())
            .unwrap_or_default()
    }
}

fn fingerprint(group: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    group.to_string().hash(&mut hasher);
    hasher.finish()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rejected {
    Unknown,
    Stale,
}

#[derive(Default)]
pub struct Catalog {
    sections: Value,
    revision: u64,
    groups: Ids<(GroupSlot, u64)>,
    keys: Ids<(KeySlot, Secret)>,
}

impl Catalog {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn load(&mut self, doc: &Value) -> Result<(), String> {
        let next = sections(doc);
        if next != self.sections || self.revision == 0 {
            self.revision += 1;
        }
        self.groups.assign(
            slots(&next)
                .into_iter()
                .map(|(slot, group)| (slot, fingerprint(group)))
                .collect(),
        )?;
        self.keys.assign(
            keys_of(&next)
                .into_iter()
                .map(|(slot, secret, _)| (slot, secret))
                .collect(),
        )?;
        self.sections = next;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.revision += 1;
        self.sections = Value::Null;
        self.groups = Ids::default();
        self.keys = Ids::default();
    }

    pub fn is_current(&self, doc: &Value, revision: u64) -> bool {
        revision == self.revision && sections(doc) == self.sections
    }

    pub fn group(&self, id: &str) -> Result<GroupSlot, String> {
        self.groups
            .get(id)
            .map(|(slot, _)| *slot)
            .ok_or_else(|| "Unknown provider; refresh and try again".into())
    }

    pub fn key(&self, id: &str) -> Option<&(KeySlot, Secret)> {
        self.keys.get(id)
    }

    pub fn select_key(&self, id: &str, doc: &Value) -> Result<Secret, Rejected> {
        let (slot, secret) = self.keys.get(id).ok_or(Rejected::Unknown)?;
        keys_of(&sections(doc))
            .into_iter()
            .find(|(s, k, _)| s == slot && k == secret)
            .map(|(_, secret, _)| secret)
            .ok_or(Rejected::Stale)
    }

    pub fn providers(&self) -> Vec<ProviderGroup> {
        let keys = keys_of(&self.sections);
        slots(&self.sections)
            .into_iter()
            .map(|(slot, group)| ProviderGroup {
                id: self.groups.id_of(&(slot, fingerprint(group))).to_string(),
                kind: slot.kind,
                name: display_name(slot, group),
                custom_name: custom_name(group).to_string(),
                endpoint: endpoint_of(slot.kind, group),
                disabled: disabled_reason(slot, group),
                keys: keys
                    .iter()
                    .filter(|(key, _, _)| key.group == slot)
                    .map(|(key, secret, flagged)| KeyView {
                        id: self.keys.id_of(&(*key, secret.clone())).to_string(),
                        masked: secret.masked(),
                        access: KeyModels::read(group, &group["keys"][key.index]),
                        ignored_flag: *flagged && slot.kind == Kind::Claude,
                        all_excluded: slot.kind == Kind::Claude
                            && all_excluded(group, &group["keys"][key.index]),
                    })
                    .collect(),
                models: aliases_in(group.get("models")),
                disabled_models: disabled_names(group.get("relay-disabled-models")),
                excluded_models: group
                    .get("excluded-models")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                headers: group
                    .get("headers")
                    .and_then(Value::as_object)
                    .map_or(0, |h| h.len()),
                issue: check_group(slot.kind, group).err(),
            })
            .collect()
    }

    pub fn oauth_models(&self) -> Vec<OAuthModels> {
        Provider::ALL
            .into_iter()
            .map(|provider| OAuthModels {
                disabled_models: disabled_names(
                    self.sections["disabled-models"].get(provider.name()),
                ),
                provider,
                aliases: aliases_in(self.sections["model-alias"].get(provider.name())),
                excluded: self.sections["excluded-models"]
                    .get(provider.name())
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            })
            .collect()
    }
}

fn disabled_names(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const CLAUDE_A: &str = "sk-ant-fixture-aaaa-1111";
    pub const CLAUDE_B: &str = "sk-ant-fixture-bbbb-2222";
    pub const OPENAI: &str = "sk-openai-fixture-cccc-3333";

    pub fn fixture() -> Value {
        json!({
            "oauth": {"model-alias": {"claude": [{"name": "claude-opus-4-5", "alias": "opus", "fork": true}]}},
            "api-keys": {
                "claude": [
                    {"base-url": "http://127.0.0.1:9", "keys": [{"api-key": CLAUDE_A}, {"api-key": CLAUDE_B, "disabled": true}]},
                    {},
                    {"name": "  ", "keys": [{"api-key": ""}, {"prefix": "x"}, "bad", {"api-key": 7}]},
                ],
                "openai-compatibility": [
                    {"name": "local", "disabled": true, "base-url": "https://user:pw@gw.example.com/v1?key=1", "keys": [{"api-key": OPENAI}]},
                ],
            },
            "relay-disabled-providers": {"claude": [{"name": "Parked", "keys": [{"api-key": "sk-ant-parked-zzzz-9999"}]}]},
        })
    }

    #[test]
    fn endpoints_allow_only_https_or_loopback_http_without_secrets() {
        for good in [
            "https://api.example.com/v1",
            " https://api.example.com ",
            "http://127.0.0.1:11434/v1",
            "http://localhost:8080",
            "http://[::1]:9/v1",
            "http://127.8.0.1",
        ] {
            assert!(parse_endpoint(good).is_ok(), "{good}");
        }
        for (bad, error) in [
            ("", EndpointError::Missing),
            ("api.example.com", EndpointError::Unparsable),
            ("http://api.example.com", EndpointError::RemoteHttp),
            ("http://127.0.0.1.example.com", EndpointError::RemoteHttp),
            ("ftp://api.example.com", EndpointError::Scheme),
            (
                "https://user:pw@api.example.com",
                EndpointError::Credentials,
            ),
            ("https://user@api.example.com", EndpointError::Credentials),
            ("https://api.example.com/v1?key=1", EndpointError::Query),
            ("https://api.example.com/v1?", EndpointError::Query),
            ("https://api.example.com/#x", EndpointError::Fragment),
            ("file:///etc/passwd", EndpointError::Unparsable),
        ] {
            assert_eq!(parse_endpoint(bad).err(), Some(error), "{bad}");
        }
    }

    #[test]
    fn unsafe_endpoints_show_no_credentials_or_query() {
        let group = &fixture()["api-keys"]["openai-compatibility"][0];
        assert_eq!(
            endpoint_of(Kind::OpenAiCompatible, group),
            Endpoint::Unsafe(
                Some("https://gw.example.com/v1".into()),
                EndpointError::Credentials
            )
        );
        assert_eq!(endpoint_of(Kind::Claude, &json!({})), Endpoint::Default);
        assert_eq!(
            endpoint_of(Kind::OpenAiCompatible, &json!({})),
            Endpoint::Unsafe(None, EndpointError::Missing)
        );
    }

    #[test]
    fn explicit_wildcard_disables_claude_even_without_a_disabled_flag() {
        let mut catalog = Catalog::default();
        catalog
            .load(&json!({"api-keys":{"claude":[
                {"keys":[{"api-key":CLAUDE_A,"excluded-models":["*", "old-model"]}]},
                {"keys":[{"api-key":CLAUDE_B}]}
            ]}}))
            .unwrap();
        let groups = catalog.providers();
        assert!(!groups[0].enabled());
        assert!(groups[1].enabled());
    }

    #[test]
    fn catalog_lists_groups_keys_and_parked_claude() {
        let mut catalog = Catalog::default();
        catalog.load(&fixture()).unwrap();
        let groups = catalog.providers();
        let summary: Vec<(&str, Kind, bool, usize, Option<GroupIssue>)> = groups
            .iter()
            .map(|g| (g.name.as_str(), g.kind, g.enabled(), g.keys.len(), g.issue))
            .collect();
        assert_eq!(
            summary,
            [
                ("Claude group 1", Kind::Claude, true, 2, None),
                (
                    "Claude group 2",
                    Kind::Claude,
                    true,
                    0,
                    Some(GroupIssue::NoKeys)
                ),
                (
                    "Claude group 3",
                    Kind::Claude,
                    true,
                    0,
                    Some(GroupIssue::EmptyKey)
                ),
                ("Parked", Kind::Claude, false, 1, None),
                (
                    "local",
                    Kind::OpenAiCompatible,
                    false,
                    1,
                    Some(GroupIssue::Endpoint(EndpointError::Credentials))
                ),
            ]
        );
        let masked: Vec<(&str, bool)> = groups[0]
            .keys
            .iter()
            .map(|k| (k.masked.as_str(), k.ignored_flag))
            .collect();
        assert_eq!(masked, [("••••1111", false), ("••••2222", true)]);
        let shown = format!("{groups:?}");
        for secret in [CLAUDE_A, CLAUDE_B, OPENAI, "pw@"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert_eq!(
            catalog.oauth_models()[0].aliases,
            [Alias {
                name: "claude-opus-4-5".into(),
                alias: "opus".into()
            }]
        );
    }

    #[test]
    fn ids_are_opaque_and_stable_until_content_changes() {
        let mut catalog = Catalog::default();
        catalog.load(&fixture()).unwrap();
        let first = catalog.providers();
        let revision = catalog.revision();
        for group in &first {
            assert_eq!(group.id.len(), 32);
        }
        catalog.load(&fixture()).unwrap();
        assert_eq!(catalog.providers(), first);
        assert_eq!(catalog.revision(), revision);

        let mut changed = fixture();
        changed["api-keys"]["claude"][0]["keys"][0]["api-key"] = json!("sk-ant-fixture-new-9999");
        catalog.load(&changed).unwrap();
        let after = catalog.providers();
        assert_ne!(catalog.revision(), revision);
        assert_ne!(after[0].id, first[0].id);
        assert_ne!(after[0].keys[0].id, first[0].keys[0].id);
        assert_eq!(after[0].keys[1].id, first[0].keys[1].id);
        assert_eq!(after[3].id, first[3].id);
    }

    #[test]
    fn select_key_rejects_unknown_and_stale() {
        let mut catalog = Catalog::default();
        let doc = fixture();
        catalog.load(&doc).unwrap();
        let ids: Vec<String> = catalog.providers()[0]
            .keys
            .iter()
            .map(|k| k.id.clone())
            .collect();
        assert_eq!(
            catalog.select_key(&ids[0], &doc).unwrap().expose(),
            CLAUDE_A
        );
        assert_eq!(catalog.select_key("nope", &doc), Err(Rejected::Unknown));
        let mut swapped = fixture();
        swapped["api-keys"]["claude"][0]["keys"] =
            json!([{"api-key": CLAUDE_B}, {"api-key": CLAUDE_A}]);
        assert_eq!(catalog.select_key(&ids[0], &swapped), Err(Rejected::Stale));
    }

    #[test]
    fn sections_accept_parked_claude_and_validated_openai_only() {
        let ok = |doc: Value| check_sections(&doc).is_ok();
        let valid = json!({"name": "local", "base-url": "http://127.0.0.1:9/v1", "keys": [{"api-key": OPENAI}]});
        assert!(ok(json!({"api-keys": {"openai-compatibility": [valid]}})));
        assert!(ok(
            json!({"api-keys": {"openai-compatibility": [{"name": "x", "disabled": true}]}})
        ));
        assert!(ok(fixture()));
        let mut remote = valid.clone();
        remote["base-url"] = json!("http://gw.example.com");
        assert!(!ok(json!({"api-keys": {"openai-compatibility": [remote]}})));
        let mut keyless = valid.clone();
        keyless["keys"] = json!([]);
        assert!(!ok(
            json!({"api-keys": {"openai-compatibility": [keyless]}})
        ));
        assert!(!ok(
            json!({"api-keys": {"claude": [{"disabled": true, "keys": []}]}})
        ));
        assert!(!ok(json!({"api-keys": {"claude": ["x"]}})));
        assert!(!ok(json!({"relay-disabled-providers": {}})));
        assert!(!ok(
            json!({"relay-disabled-providers": {"openai-compatibility": []}})
        ));
        assert!(!ok(json!({"relay-disabled-providers": {"claude": ["x"]}})));
    }

    #[test]
    fn masks_short_and_multibyte_keys_safely() {
        assert_eq!(Secret::new("short-key").masked(), MASK);
        assert_eq!(Secret::new("ééééééééé-12éé").masked(), "••••12éé");
        assert_eq!(format!("{:?}", Secret::new(CLAUDE_A)), "Secret(redacted)");
    }
}
