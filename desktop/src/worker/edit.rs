use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::priority::Provider;
use super::providers::{
    self, API_KEYS, Alias, Catalog, DisabledReason, Edit, GroupDraft, GroupSlot, KeyDraft, Kind,
    PARKED, Place, Secret,
};

const MAX_NAME: usize = 64;
const MAX_MODEL: usize = 256;
const MAX_SECRET: usize = 4096;
const INVALID: &str = "Relay configuration has an unexpected shape";
pub const REENTER_KEYS: &str =
    "The endpoint domain changed. Enter each API key again or remove it before saving";

pub fn apply(catalog: &Catalog, doc: &Value, edit: &Edit) -> Result<(Value, String), String> {
    let mut next = doc.clone();
    if !next.is_object() {
        return Err(INVALID.into());
    }
    let summary = match edit {
        Edit::ToggleModel {
            key,
            group,
            provider,
            model,
            enabled,
        } => {
            let model = plain_text(model, MAX_MODEL, "Model")?;
            if model.is_empty() || model.contains(char::is_whitespace) || model.contains('*') {
                return Err("Use one exact model name".into());
            }
            if let (Some(group), Some(key)) = (group, key) {
                let slot = catalog.group(group)?;
                let (selected, _) = catalog
                    .key(key)
                    .filter(|(k, _)| k.group == slot && slot.kind == Kind::Claude)
                    .ok_or(INVALID)?;
                let current = providers::group_at(doc, slot).ok_or(INVALID)?;
                if providers::disabled_reason(slot, current).is_some()
                    || current["relay-disabled-models"]
                        .as_object()
                        .is_some_and(|m| !m.is_empty())
                {
                    return Err("This group has a provider rule. Review the configuration.".into());
                }
                let key = &current["keys"][selected.index];
                let access = providers::KeyModels::read(current, key);
                if access.exclusions.iter().any(|p| p.trim() == "*")
                    || (!access.configured.is_empty()
                        && !access
                            .choices(&[])
                            .iter()
                            .any(|m| m.id == model && m.enabled != *enabled))
                {
                    return Err("Model unavailable for this key".into());
                }
                let routes = access
                    .configured
                    .iter()
                    .filter(|m| m.name == model)
                    .map(|m| Value::String(m.route().to_owned()))
                    .collect::<Vec<_>>();
                if access.configured.iter().any(|m| {
                    m.name != model
                        && (m.route().eq_ignore_ascii_case(&model)
                            || routes.iter().any(|id| {
                                id.as_str()
                                    .is_some_and(|id| id.eq_ignore_ascii_case(m.route()))
                            }))
                }) {
                    return Err("Another model uses the same alias.".into());
                }
                let inherited = current["excluded-models"]
                    .as_array()
                    .map_or(&[][..], Vec::as_slice);
                let fields = group_mut(&mut next, slot)?["keys"][selected.index]
                    .as_object_mut()
                    .ok_or(INVALID)?;
                toggle_model(
                    fields,
                    "models",
                    &model,
                    *enabled,
                    false,
                    Some((inherited, &routes)),
                )?;
            } else if let Some(group) = group {
                let slot = catalog.group(group)?;
                let group = group_mut(&mut next, slot)?;
                toggle_model(
                    group,
                    "models",
                    &model,
                    *enabled,
                    slot.kind == Kind::OpenAiCompatible,
                    None,
                )?;
                let inherited_base = group
                    .get("relay-model-exclusion-base")
                    .and_then(|v| v.get("values"))
                    .or_else(|| group.get("excluded-models"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let inherited_patterns = group
                    .get("relay-disabled-models")
                    .and_then(|v| v.get(&model))
                    .and_then(|v| v.get("excluded"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if slot.kind == Kind::Claude
                    && let Some(keys) = group.get_mut("keys").and_then(Value::as_array_mut)
                {
                    for key in keys {
                        if let Some(fields) = key.as_object_mut() {
                            if *enabled
                                && fields
                                    .get("relay-disabled-models")
                                    .and_then(|v| v.get(&model))
                                    .is_none()
                            {
                                continue;
                            }
                            toggle_model(
                                fields,
                                "models",
                                &model,
                                *enabled,
                                false,
                                Some((&inherited_base, &inherited_patterns)),
                            )?;
                        }
                    }
                }
            } else {
                let channel = provider.name();
                let oauth = next
                    .as_object_mut()
                    .ok_or(INVALID)?
                    .entry("oauth")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or(INVALID)?;
                let mut fields = Map::new();
                for field in [
                    "model-alias",
                    "excluded-models",
                    "relay-disabled-models",
                    "relay-model-exclusion-base",
                ] {
                    if let Some(v) = oauth.get(field).and_then(|v| v.get(channel)) {
                        fields.insert(field.into(), v.clone());
                    }
                }
                toggle_model(&mut fields, "model-alias", &model, *enabled, true, None)?;
                for field in [
                    "model-alias",
                    "excluded-models",
                    "relay-disabled-models",
                    "relay-model-exclusion-base",
                ] {
                    if !fields.contains_key(field)
                        && let Some(section) = oauth.get_mut(field).and_then(Value::as_object_mut)
                    {
                        section.remove(channel);
                    }
                }
                for (field, value) in fields {
                    oauth
                        .entry(field)
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                        .ok_or(INVALID)?
                        .insert(channel.into(), value);
                }
            }
            format!(
                "Model {model} {}. Use the switch again to undo.",
                if *enabled { "enabled" } else { "disabled" }
            )
        }
        Edit::SaveGroup { group: None, draft } => add_group(&mut next, draft)?,
        Edit::SaveGroup {
            group: Some(id),
            draft,
        } => edit_group(&mut next, catalog, catalog.group(id)?, draft)?,
        Edit::EnableExcluded { group } => enable_excluded(&mut next, catalog.group(group)?)?,
        Edit::SetEnabled { group, enabled } => {
            set_enabled(&mut next, catalog.group(group)?, *enabled)?
        }
        Edit::Delete { group, confirm } => delete_group(&mut next, catalog.group(group)?, confirm)?,
        Edit::GroupModels { group, models } => {
            group_models(&mut next, catalog.group(group)?, models)?
        }
        Edit::OAuthModels {
            provider,
            aliases,
            excluded,
        } => oauth_models(&mut next, *provider, aliases, excluded)?,
    };
    if !matches!(
        edit,
        Edit::EnableExcluded { .. } | Edit::ToggleModel { group: Some(_), .. }
    ) {
        prune(&mut next);
    }
    providers::check_sections(&next)?;
    Ok((next, summary))
}

fn list_mut<'a>(doc: &'a mut Value, root: &str, kind: Kind) -> Result<&'a mut Vec<Value>, String> {
    doc.as_object_mut()
        .ok_or(INVALID)?
        .entry(root)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or(INVALID)?
        .entry(kind.section())
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| INVALID.into())
}

fn slot_list(doc: &mut Value, slot: GroupSlot) -> Result<&mut Vec<Value>, String> {
    list_mut(doc, slot.root(), slot.kind)
}

fn take_group(doc: &mut Value, slot: GroupSlot) -> Result<Value, String> {
    let list = slot_list(doc, slot)?;
    if slot.index >= list.len() {
        return Err("Unknown provider; refresh and try again".into());
    }
    Ok(list.remove(slot.index))
}

fn group_mut(doc: &mut Value, slot: GroupSlot) -> Result<&mut Map<String, Value>, String> {
    slot_list(doc, slot)?
        .get_mut(slot.index)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "Unknown provider; refresh and try again".into())
}

fn plain_text(value: &str, max: usize, what: &str) -> Result<String, String> {
    let value = value.trim();
    if value.chars().count() > max {
        return Err(format!("{what} is longer than {max} characters"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{what} contains a control character"));
    }
    Ok(value.to_string())
}

fn check_name(
    doc: &Value,
    kind: Kind,
    name: &str,
    except: Option<GroupSlot>,
) -> Result<(), String> {
    if name.is_empty() {
        return match kind {
            Kind::OpenAiCompatible => Err("Enter a provider name".into()),
            Kind::Claude => Ok(()),
        };
    }
    let taken = providers::slots(doc).into_iter().any(|(slot, group)| {
        Some(slot) != except
            && slot.kind == kind
            && providers::custom_name(group).eq_ignore_ascii_case(name)
    });
    if taken {
        return Err(format!("Another {} provider is named {name}", kind.title()));
    }
    Ok(())
}

fn check_secret(secret: &Secret) -> Result<(), String> {
    let value = secret.expose();
    if value.is_empty() {
        return Err("An API key is empty".into());
    }
    if value.len() > MAX_SECRET || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("An API key contains spaces or is too long".into());
    }
    Ok(())
}

fn endpoint(kind: Kind, text: &str) -> Result<Option<String>, String> {
    match (kind, text.trim()) {
        (Kind::Claude, "") => Ok(None),
        (_, text) => providers::parse_endpoint(text)
            .map(|url| Some(url.as_str().trim_end_matches('/').to_string()))
            .map_err(|e| e.to_string()),
    }
}

fn set_or_remove(group: &mut Map<String, Value>, field: &str, value: Option<String>) {
    match value {
        Some(value) if !value.is_empty() => {
            group.insert(field.into(), Value::String(value));
        }
        _ => {
            group.remove(field);
        }
    }
}

fn finish_keys(keys: Vec<Value>) -> Result<Vec<Value>, String> {
    if keys.is_empty() {
        return Err("Add at least one API key".into());
    }
    let mut seen = HashSet::new();
    for key in &keys {
        let secret = key
            .get("api-key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !seen.insert(secret.to_string()) {
            return Err("The same API key is listed twice".into());
        }
    }
    Ok(keys)
}

fn add_group(doc: &mut Value, draft: &GroupDraft) -> Result<String, String> {
    let name = plain_text(&draft.name, MAX_NAME, "Name")?;
    check_name(doc, draft.kind, &name, None)?;
    let base_url = endpoint(draft.kind, &draft.base_url)?;
    let mut keys = Vec::new();
    for key in &draft.keys {
        let KeyDraft::New(secret) = key else {
            return Err("Unknown API key; refresh and try again".into());
        };
        check_secret(secret)?;
        keys.push(json!({"api-key": secret.expose()}));
    }
    let mut group = Map::new();
    set_or_remove(&mut group, "name", Some(name));
    set_or_remove(&mut group, "base-url", base_url);
    group.insert("keys".into(), Value::Array(finish_keys(keys)?));
    let group = Value::Object(group);
    let slot = GroupSlot {
        kind: draft.kind,
        place: Place::Active,
        index: 0,
    };
    let list = list_mut(doc, API_KEYS, draft.kind)?;
    list.push(group);
    let index = list.len() - 1;
    let added = providers::display_name(GroupSlot { index, ..slot }, &list[index]);
    Ok(format!("Added {} provider {added}", draft.kind.title()))
}

fn edit_group(
    doc: &mut Value,
    catalog: &Catalog,
    slot: GroupSlot,
    draft: &GroupDraft,
) -> Result<String, String> {
    if draft.kind != slot.kind {
        return Err("Provider type cannot change; add a new provider instead".into());
    }
    let old = providers::group_at(doc, slot)
        .cloned()
        .ok_or("Unknown provider; refresh and try again")?;
    let name = plain_text(&draft.name, MAX_NAME, "Name")?;
    check_name(doc, slot.kind, &name, Some(slot))?;
    let base_url = endpoint(slot.kind, &draft.base_url)?;
    let next_origin = match &base_url {
        Some(url) => providers::parse_endpoint(url)
            .ok()
            .map(|u| providers::origin(&u)),
        None => providers::default_origin(slot.kind),
    };
    let moved = providers::current_origin(slot.kind, &old).is_none_or(|o| Some(o) != next_origin);
    let old_keys = old
        .get("keys")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut used = HashSet::new();
    let mut existing = |id: &str| -> Result<Value, String> {
        let (key, secret) = catalog
            .key(id)
            .filter(|(key, _)| key.group == slot && used.insert(key.index))
            .ok_or("Unknown API key; refresh and try again")?;
        old_keys
            .get(key.index)
            .filter(|entry| entry.get("api-key").and_then(Value::as_str) == Some(secret.expose()))
            .cloned()
            .ok_or_else(|| "API keys changed; refresh and try again".into())
    };
    let mut keys = Vec::new();
    for key in &draft.keys {
        let mut entry = match key {
            KeyDraft::Keep(_) if moved => return Err(REENTER_KEYS.into()),
            KeyDraft::Keep(id) => existing(id)?,
            KeyDraft::Replace(id, secret) => {
                check_secret(secret)?;
                let mut entry = existing(id)?;
                entry["api-key"] = Value::String(secret.expose().into());
                entry
            }
            KeyDraft::New(secret) => {
                check_secret(secret)?;
                json!({"api-key": secret.expose()})
            }
        };
        if moved && let Some(entry) = entry.as_object_mut() {
            entry.remove("headers");
        }
        keys.push(entry);
    }
    let keys = finish_keys(keys)?;
    let group = group_mut(doc, slot)?;
    let had_headers = moved
        && (group.contains_key("headers") || old_keys.iter().any(|k| k.get("headers").is_some()));
    if moved {
        group.remove("headers");
    }
    set_or_remove(group, "name", Some(name));
    set_or_remove(group, "base-url", base_url);
    group.insert("keys".into(), Value::Array(keys));
    let updated = Value::Object(group.clone());
    if matches!(
        providers::disabled_reason(slot, &old),
        Some(DisabledReason::AllExcluded { .. })
    ) && providers::disabled_reason(slot, &updated).is_none()
    {
        return Err("Enable this provider before adding an unrestricted key".into());
    }
    let shown = providers::display_name(slot, &updated);
    Ok(if had_headers {
        format!("Saved {shown}. Custom headers were removed because the endpoint domain changed")
    } else {
        format!("Saved {shown}")
    })
}

fn enable_excluded(doc: &mut Value, slot: GroupSlot) -> Result<String, String> {
    let group = providers::group_at(doc, slot).ok_or(INVALID)?;
    if providers::disabled_reason(slot, group)
        != Some(DisabledReason::AllExcluded { can_enable: true })
    {
        return Err("Review the model exclusions in the configuration before enabling".into());
    }
    let name = providers::display_name(slot, group);
    providers::check_group(slot.kind, group)
        .map_err(|issue| format!("Fix {name} before enabling it: {issue}"))?;
    group_mut(doc, slot)?["keys"][0]["excluded-models"]
        .as_array_mut()
        .ok_or(INVALID)?
        .retain(|p| !providers::wildcard(p));
    Ok(format!(
        "Enabled {name}. Removed * from the key’s model exclusions"
    ))
}

fn set_enabled(doc: &mut Value, slot: GroupSlot, enabled: bool) -> Result<String, String> {
    let group = providers::group_at(doc, slot)
        .cloned()
        .ok_or("Unknown provider; refresh and try again")?;
    let name = providers::display_name(slot, &group);
    let disabled = providers::disabled_reason(slot, &group);
    if disabled.is_none() == enabled {
        return Err(format!(
            "{name} is already {}",
            if enabled { "enabled" } else { "disabled" }
        ));
    }
    if matches!(disabled, Some(DisabledReason::AllExcluded { .. })) {
        return Err("This provider excludes all models".into());
    }
    let mut candidate = group.clone();
    if let Some(fields) = candidate.as_object_mut() {
        fields.remove("disabled");
    }
    if enabled && let Err(issue) = providers::check_group(slot.kind, &candidate) {
        return Err(format!("Fix {name} before enabling it: {issue}"));
    }
    match (slot.kind, enabled) {
        (Kind::Claude, true) => {
            take_group(doc, slot)?;
            list_mut(doc, API_KEYS, Kind::Claude)?.push(candidate);
        }
        (Kind::Claude, false) => {
            take_group(doc, slot)?;
            list_mut(doc, PARKED, Kind::Claude)?.push(candidate);
        }
        (Kind::OpenAiCompatible, true) => {
            group_mut(doc, slot)?.remove("disabled");
        }
        (Kind::OpenAiCompatible, false) => {
            group_mut(doc, slot)?.insert("disabled".into(), Value::Bool(true));
        }
    }
    Ok(format!(
        "{} {name}",
        if enabled { "Enabled" } else { "Disabled" }
    ))
}

fn delete_group(doc: &mut Value, slot: GroupSlot, confirm: &str) -> Result<String, String> {
    let group = providers::group_at(doc, slot).ok_or("Unknown provider; refresh and try again")?;
    let name = providers::display_name(slot, group);
    if confirm.trim() != name {
        return Err(format!("Type {name} exactly to delete it"));
    }
    take_group(doc, slot)?;
    Ok(format!("Deleted {name}"))
}

fn models_list(
    old: Option<&Value>,
    models: &[Alias],
    alias_required: bool,
) -> Result<Vec<Value>, String> {
    let old = old.and_then(Value::as_array).cloned().unwrap_or_default();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for model in models {
        let name = plain_text(&model.name, MAX_MODEL, "Model name")?;
        let alias = plain_text(&model.alias, MAX_MODEL, "Alias")?;
        if name.is_empty() {
            return Err("Enter a model name for every alias".into());
        }
        if alias_required && name == alias {
            return Err("Use an alias different from the model name".into());
        }
        if alias_required && alias.is_empty() {
            return Err(format!("Enter an alias for {name}"));
        }
        let exposed = if alias.is_empty() { &name } else { &alias };
        if !seen.insert(exposed.to_lowercase()) {
            return Err(format!("Alias {exposed} is used twice"));
        }
        let mut entry = old
            .iter()
            .find(|entry| {
                let field = |f: &str| entry.get(f).and_then(Value::as_str).map(str::trim);
                field("name") == Some(name.as_str())
                    && field("alias").unwrap_or_default() == alias.as_str()
            })
            .cloned()
            .unwrap_or_else(|| {
                if alias_required {
                    json!({"fork": true})
                } else {
                    json!({})
                }
            });
        entry["name"] = Value::String(name);
        if alias.is_empty() {
            if let Some(entry) = entry.as_object_mut() {
                entry.remove("alias");
            }
        } else {
            entry["alias"] = Value::String(alias);
        }
        out.push(entry);
    }
    Ok(out)
}

fn group_models(doc: &mut Value, slot: GroupSlot, models: &[Alias]) -> Result<String, String> {
    let group = group_mut(doc, slot)?;
    if group
        .get("relay-disabled-models")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty())
    {
        return Err("Turn on switched-off models before editing aliases".into());
    }
    let list = models_list(group.get("models"), models, false)?;
    if list.is_empty() {
        group.remove("models");
    } else {
        group.insert("models".into(), Value::Array(list));
    }
    let name = providers::display_name(slot, &Value::Object(group.clone()));
    Ok(format!("Saved models for {name}"))
}

fn oauth_models(
    doc: &mut Value,
    provider: Provider,
    aliases: &[Alias],
    excluded: &[String],
) -> Result<String, String> {
    let channel = provider.name();
    let oauth = doc
        .get_mut("oauth")
        .and_then(Value::as_object_mut)
        .ok_or(INVALID)?;
    if oauth
        .get("relay-disabled-models")
        .and_then(|v| v.get(channel))
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty())
    {
        return Err("Turn on switched-off models before editing aliases or exclusions".into());
    }
    let list = models_list(
        oauth.get("model-alias").and_then(|m| m.get(channel)),
        aliases,
        true,
    )?;
    let mut seen = HashSet::new();
    let mut patterns = Vec::new();
    for pattern in excluded {
        let pattern = plain_text(pattern, MAX_MODEL, "Excluded model")?;
        if pattern.is_empty() || pattern.contains(char::is_whitespace) {
            return Err("Excluded models need a name without spaces".into());
        }
        if !seen.insert(pattern.to_lowercase()) {
            return Err(format!("{pattern} is excluded twice"));
        }
        patterns.push(Value::String(pattern));
    }
    for (section, values) in [("model-alias", list), ("excluded-models", patterns)] {
        let section = oauth
            .entry(section)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or(INVALID)?;
        section.insert(channel.into(), Value::Array(values));
    }
    Ok(format!("Saved {channel} OAuth models"))
}

fn prune(doc: &mut Value) {
    let Some(root) = doc.as_object_mut() else {
        return;
    };
    for name in [API_KEYS, PARKED] {
        if let Some(section) = root.get_mut(name).and_then(Value::as_object_mut) {
            section.retain(|_, groups| groups.as_array().is_none_or(|g| !g.is_empty()));
            if section.is_empty() {
                root.remove(name);
            }
        }
    }
    if let Some(oauth) = root.get_mut("oauth").and_then(Value::as_object_mut) {
        for name in ["model-alias", "excluded-models"] {
            if let Some(section) = oauth.get_mut(name).and_then(Value::as_object_mut) {
                section.retain(|_, list| list.as_array().is_none_or(|l| !l.is_empty()));
                if section.is_empty() {
                    oauth.remove(name);
                }
            }
        }
    }
}

fn merged_exclusions(base: &[Value], parked: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let mut result = base.to_vec();
    for record in parked.values() {
        for pattern in record["excluded"].as_array().ok_or(INVALID)? {
            if !result.contains(pattern) {
                result.push(pattern.clone());
            }
        }
    }
    Ok(result)
}

fn toggle_model(
    fields: &mut Map<String, Value>,
    list_key: &str,
    model: &str,
    enabled: bool,
    remove: bool,
    inherited: Option<(&[Value], &[Value])>,
) -> Result<(), String> {
    let had_models = fields.contains_key(list_key);
    let mut parked = fields
        .get("relay-disabled-models")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let base = if parked.is_empty() {
        let original = fields.get("excluded-models");
        let values = original
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| {
                Value::Array(inherited.map_or_else(Vec::new, |(base, _)| base.to_vec()))
            });
        let mut base = json!({"present":original.is_some(),"null":original==Some(&Value::Null),"values":values});
        if remove && list_key == "models" {
            base["models"] = fields.get(list_key).cloned().unwrap_or_default();
        }
        base
    } else {
        fields
            .get("relay-model-exclusion-base")
            .cloned()
            .ok_or(INVALID)?
    };
    let mut excluded = base["values"].as_array().cloned().ok_or(INVALID)?;
    if !parked.is_empty()
        && fields.get("excluded-models")
            != Some(&Value::Array(merged_exclusions(&excluded, &parked)?))
    {
        return Err("Model exclusions changed. Review the configuration.".into());
    }
    let mut models = fields
        .get(list_key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if enabled {
        let record = parked
            .remove(model)
            .ok_or("Model is not disabled by this switch")?;
        if list_key == "model-alias"
            && excluded.iter().filter_map(Value::as_str).any(|p| {
                p.strip_suffix('*')
                    .map_or(p == model, |prefix| model.starts_with(prefix))
            })
        {
            return Err(
                "An existing exclusion still hides this model. Remove that exclusion first.".into(),
            );
        }
        let saved = record["models"].as_array().ok_or(INVALID)?;
        for entry in saved {
            let route = entry.get("alias").or_else(|| entry.get("name"));
            if models
                .iter()
                .any(|m| m.get("alias").or_else(|| m.get("name")) == route)
            {
                return Err("An alias now uses this name. Resolve it before enabling.".into());
            }
        }
        models.extend(saved.clone());
    } else {
        if parked.contains_key(model) {
            return Err("Model already disabled".into());
        }
        let mut removed = Vec::new();
        models.retain(|m| {
            if m["name"].as_str().map(str::trim) == Some(model) {
                removed.push(m.clone());
                !remove
            } else {
                true
            }
        });
        let mut names = vec![Value::String(model.into())];
        if let Some((_, extra)) = inherited {
            names.extend(extra.iter().cloned());
        }
        for m in &removed {
            for key in ["name", "alias"] {
                if let Some(s) = m[key].as_str().filter(|s| !s.is_empty()) {
                    names.push(Value::String(s.into()));
                }
            }
        }
        let saved = if remove { removed } else { Vec::new() };
        parked.insert(model.into(), json!({"models":saved,"excluded":names}));
    }
    if let Some(original) = base["models"].as_array() {
        models.sort_by_key(|m| original.iter().position(|entry| entry == m));
    }
    if remove && (had_models || !models.is_empty()) {
        fields.insert(list_key.into(), Value::Array(models));
    }
    if parked.is_empty() {
        if base["null"] == true {
            fields.insert("excluded-models".into(), Value::Null);
        } else if base["present"] == true {
            fields.insert("excluded-models".into(), Value::Array(excluded));
        } else {
            fields.remove("excluded-models");
        }
        fields.remove("relay-disabled-models");
        fields.remove("relay-model-exclusion-base");
    } else {
        excluded = merged_exclusions(&excluded, &parked)?;
        fields.insert("excluded-models".into(), Value::Array(excluded));
        fields.insert("relay-disabled-models".into(), Value::Object(parked));
        fields.insert("relay-model-exclusion-base".into(), base);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_A: &str = "sk-ant-fixture-aaaa-1111";
    const CLAUDE_B: &str = "sk-ant-fixture-bbbb-2222";
    const OPENAI: &str = "sk-openai-fixture-cccc-3333";
    const NEW: &str = "sk-new-fixture-dddd-4444";

    fn fixture() -> Value {
        json!({
            "routing": {"strategy": "fill-first"},
            "oauth": {
                "auth-dir": "/x",
                "model-alias": {"claude": [{"name": "claude-opus-4-5", "alias": "opus", "fork": true}]},
                "excluded-models": {"codex": ["gpt-5-mini"]},
            },
            "api-keys": {
                "claude": [{
                    "name": "Work",
                    "base-url": "https://api.example.com/v1",
                    "headers": {"x-team": "a"},
                    "priority": 4,
                    "models": [{"name": "claude-x", "alias": "cx", "display-name": "CX"}],
                    "keys": [
                        {"api-key": CLAUDE_A, "prefix": "a", "models": [{"name": "per-key", "alias": "pk"}]},
                        {"api-key": CLAUDE_B, "headers": {"x-key": "b"}},
                    ],
                }],
                "openai-compatibility": [
                    {"name": "local", "disabled": true, "base-url": "http://127.0.0.1:9/v1", "keys": [{"api-key": OPENAI}]},
                ],
            },
        })
    }

    fn loaded(doc: &Value) -> Catalog {
        let mut catalog = Catalog::default();
        catalog.load(doc).unwrap();
        catalog
    }

    fn ids(catalog: &Catalog) -> (Vec<String>, Vec<Vec<String>>) {
        let groups = catalog.providers();
        (
            groups.iter().map(|g| g.id.clone()).collect(),
            groups
                .iter()
                .map(|g| g.keys.iter().map(|k| k.id.clone()).collect())
                .collect(),
        )
    }

    fn draft(kind: Kind, name: &str, url: &str, keys: Vec<KeyDraft>) -> GroupDraft {
        GroupDraft {
            kind,
            name: name.into(),
            base_url: url.into(),
            keys,
        }
    }

    fn new(secret: &str) -> KeyDraft {
        KeyDraft::New(Secret::new(secret))
    }

    #[test]
    fn shared_switch_restores_all_aliases_in_order_and_rejects_a_foreign_key() {
        let mut doc = fixture();
        let group = &mut doc[API_KEYS]["openai-compatibility"][0];
        group["disabled"] = json!(false);
        group["models"] = json!([{"name":"one","alias":"a","extra":42},{"name":"two","alias":"b"},{"name":"one","alias":"c"}]);
        let switch = |catalog: &Catalog, key: Option<String>, enabled| Edit::ToggleModel {
            group: Some(catalog.providers()[1].id.clone()),
            key,
            provider: Provider::Claude,
            model: "one".into(),
            enabled,
        };
        let catalog = loaded(&doc);
        let key = catalog.providers()[0].keys[0].id.clone();
        assert!(apply(&catalog, &doc, &switch(&catalog, Some(key), false)).is_err());
        let (off, _) = apply(&catalog, &doc, &switch(&catalog, None, false)).unwrap();
        assert_eq!(
            off[API_KEYS]["openai-compatibility"][0]["models"],
            json!([{"name":"two","alias":"b"}])
        );
        let catalog = loaded(&off);
        let (on, _) = apply(&catalog, &off, &switch(&catalog, None, true)).unwrap();
        assert_eq!(on, doc);
    }

    #[test]
    fn oauth_default_switch_undo_removes_only_its_exclusion() {
        let doc = fixture();
        let change = |enabled| Edit::ToggleModel {
            key: None,
            group: None,
            provider: Provider::Codex,
            model: "gpt-5".into(),
            enabled,
        };
        let (off, _) = apply(&loaded(&doc), &doc, &change(false)).unwrap();
        assert_eq!(
            off["oauth"]["excluded-models"]["codex"],
            json!(["gpt-5-mini", "gpt-5"])
        );
        let (on, _) = apply(&loaded(&off), &off, &change(true)).unwrap();
        assert_eq!(
            on["oauth"]["excluded-models"],
            doc["oauth"]["excluded-models"]
        );
        let change = |enabled| Edit::ToggleModel {
            key: None,
            group: None,
            provider: Provider::Claude,
            model: "claude-sonnet".into(),
            enabled,
        };
        let (off, _) = apply(&loaded(&doc), &doc, &change(false)).unwrap();
        let (on, _) = apply(&loaded(&off), &off, &change(true)).unwrap();
        assert!(on["oauth"]["excluded-models"].get("claude").is_none());
    }

    #[test]
    fn multiple_switches_restore_inherited_fields_in_any_order() {
        let mut key = Map::new();
        let inherited = vec![json!("old*")];
        for name in ["first", "second"] {
            toggle_model(
                &mut key,
                "models",
                name,
                false,
                false,
                Some((&inherited, &[])),
            )
            .unwrap();
        }
        assert!(!key.contains_key("models"));
        toggle_model(&mut key, "models", "first", true, false, None).unwrap();
        assert!(
            key["excluded-models"]
                .as_array()
                .unwrap()
                .contains(&json!("old*"))
        );
        assert!(
            key["excluded-models"]
                .as_array()
                .unwrap()
                .contains(&json!("second"))
        );
        toggle_model(&mut key, "models", "second", true, false, None).unwrap();
        assert_eq!(key, Map::new());
    }

    #[test]
    fn model_switches_restore_alias_metadata_and_key_overrides() {
        let mut oauth=serde_json::from_value::<Map<String,Value>>(json!({"model-alias":[{"name":"source","alias":"visible","fork":false,"custom":12}],"excluded-models":["old*"]})).unwrap();
        let original = oauth.clone();
        toggle_model(&mut oauth, "model-alias", "source", false, true, None).unwrap();
        assert_eq!(oauth["model-alias"], json!([]));
        assert!(
            oauth["excluded-models"]
                .as_array()
                .unwrap()
                .contains(&json!("visible"))
        );
        toggle_model(&mut oauth, "model-alias", "source", true, true, None).unwrap();
        assert_eq!(oauth["model-alias"], original["model-alias"]);
        assert_eq!(oauth["excluded-models"], original["excluded-models"]);
        let mut group = serde_json::from_value::<Map<String, Value>>(
            json!({"models":[{"name":"source","alias":"visible","context-length":123}]}),
        )
        .unwrap();
        let models = group["models"].clone();
        toggle_model(&mut group, "models", "source", false, false, None).unwrap();
        assert_eq!(group["models"], models);
        toggle_model(&mut group, "models", "source", true, false, None).unwrap();
        assert_eq!(group["models"], models);
    }

    #[test]
    fn add_group_appends_validated_provider() {
        let doc = fixture();
        let catalog = loaded(&doc);
        let edit = Edit::SaveGroup {
            group: None,
            draft: draft(
                Kind::OpenAiCompatible,
                " Gateway ",
                "https://gw.example.com/v1/",
                vec![new(NEW)],
            ),
        };
        let (next, summary) = apply(&catalog, &doc, &edit).unwrap();
        assert_eq!(summary, "Added OpenAI-compatible provider Gateway");
        assert_eq!(
            next["api-keys"]["openai-compatibility"][1],
            json!({"name": "Gateway", "base-url": "https://gw.example.com/v1", "keys": [{"api-key": NEW}]})
        );
        assert_eq!(next["routing"], doc["routing"]);
        assert!(!format!("{edit:?}").contains(NEW));

        for (bad, url, keys) in [
            ("", "https://gw.example.com", vec![new(NEW)]),
            ("LOCAL", "https://gw.example.com", vec![new(NEW)]),
            ("g", "http://gw.example.com", vec![new(NEW)]),
            ("g", "https://gw.example.com/?token=x", vec![new(NEW)]),
            ("g", "https://gw.example.com", vec![]),
            ("g", "https://gw.example.com", vec![new("has space")]),
            ("g", "https://gw.example.com", vec![new(NEW), new(NEW)]),
            (
                "g",
                "https://gw.example.com",
                vec![KeyDraft::Keep("x".into())],
            ),
        ] {
            let edit = Edit::SaveGroup {
                group: None,
                draft: draft(Kind::OpenAiCompatible, bad, url, keys),
            };
            assert!(apply(&catalog, &doc, &edit).is_err(), "{bad} {url}");
        }
        let claude = Edit::SaveGroup {
            group: None,
            draft: draft(Kind::Claude, "", "", vec![new(NEW)]),
        };
        let (next, summary) = apply(&catalog, &doc, &claude).unwrap();
        assert_eq!(summary, "Added Claude provider Claude group 2");
        assert_eq!(
            next["api-keys"]["claude"][1],
            json!({"keys": [{"api-key": NEW}]})
        );
    }

    #[test]
    fn edit_keeps_blank_secrets_and_metadata_on_same_origin() {
        let doc = fixture();
        let catalog = loaded(&doc);
        let (groups, keys) = ids(&catalog);
        let edit = Edit::SaveGroup {
            group: Some(groups[0].clone()),
            draft: draft(
                Kind::Claude,
                "Work 2",
                "https://API.example.com/v2",
                vec![
                    KeyDraft::Keep(keys[0][0].clone()),
                    KeyDraft::Replace(keys[0][1].clone(), Secret::new(NEW)),
                    new("sk-third-fixture-eeee-5555"),
                ],
            ),
        };
        let (next, summary) = apply(&catalog, &doc, &edit).unwrap();
        assert_eq!(summary, "Saved Work 2");
        let group = &next["api-keys"]["claude"][0];
        assert_eq!(group["base-url"], "https://api.example.com/v2");
        assert_eq!(group["headers"], json!({"x-team": "a"}));
        assert_eq!(group["priority"], 4);
        assert_eq!(group["models"], doc["api-keys"]["claude"][0]["models"]);
        assert_eq!(group["keys"][0], doc["api-keys"]["claude"][0]["keys"][0]);
        assert_eq!(
            group["keys"][1],
            json!({"api-key": NEW, "headers": {"x-key": "b"}})
        );
        assert_eq!(group["keys"][2]["api-key"], "sk-third-fixture-eeee-5555");

        let dropped = Edit::SaveGroup {
            group: Some(groups[0].clone()),
            draft: draft(
                Kind::Claude,
                "Work",
                "https://api.example.com/v1",
                vec![KeyDraft::Keep(keys[0][1].clone())],
            ),
        };
        let (next, _) = apply(&catalog, &doc, &dropped).unwrap();
        assert_eq!(
            next["api-keys"]["claude"][0]["keys"],
            json!([{"api-key": CLAUDE_B, "headers": {"x-key": "b"}}])
        );

        let foreign = Edit::SaveGroup {
            group: Some(groups[0].clone()),
            draft: draft(
                Kind::Claude,
                "Work",
                "https://api.example.com/v1",
                vec![KeyDraft::Keep(keys[1][0].clone())],
            ),
        };
        assert!(apply(&catalog, &doc, &foreign).is_err());
        let twice = Edit::SaveGroup {
            group: Some(groups[0].clone()),
            draft: draft(
                Kind::Claude,
                "Work",
                "https://api.example.com/v1",
                vec![
                    KeyDraft::Keep(keys[0][0].clone()),
                    KeyDraft::Keep(keys[0][0].clone()),
                ],
            ),
        };
        assert!(apply(&catalog, &doc, &twice).is_err());
    }

    #[test]
    fn endpoint_domain_change_never_carries_old_secrets_or_headers() {
        let doc = fixture();
        let catalog = loaded(&doc);
        let (groups, keys) = ids(&catalog);
        for url in [
            "https://evil.example.net/v1",
            "https://api.example.com:8443/v1",
            "",
        ] {
            let keep = Edit::SaveGroup {
                group: Some(groups[0].clone()),
                draft: draft(
                    Kind::Claude,
                    "Work",
                    url,
                    vec![KeyDraft::Keep(keys[0][0].clone())],
                ),
            };
            assert_eq!(
                apply(&catalog, &doc, &keep).unwrap_err(),
                REENTER_KEYS,
                "{url}"
            );
        }
        let replaced = Edit::SaveGroup {
            group: Some(groups[0].clone()),
            draft: draft(
                Kind::Claude,
                "Work",
                "https://other.example.net/v1",
                vec![KeyDraft::Replace(keys[0][1].clone(), Secret::new(NEW))],
            ),
        };
        let (next, summary) = apply(&catalog, &doc, &replaced).unwrap();
        assert!(summary.contains("headers were removed"), "{summary}");
        let group = &next["api-keys"]["claude"][0];
        assert_eq!(group["keys"], json!([{"api-key": NEW}]));
        assert!(group.get("headers").is_none());
        assert_eq!(group["priority"], 4);
        let text = next.to_string();
        assert!(!text.contains(CLAUDE_A) && !text.contains(CLAUDE_B));
    }

    #[test]
    fn enabling_a_legacy_key_removes_only_its_wildcard_in_place() {
        let mut doc = fixture();
        doc[PARKED] = json!({"claude":[{"keys":[{"api-key":"parked"}]}]});
        doc["oauth"]["excluded-models"]["claude"] = json!([]);
        doc[API_KEYS]["claude"][0]["keys"] = json!([{
            "api-key":CLAUDE_A, "prefix":"local", "excluded-models":["*", "old-*"]
        }]);
        doc[API_KEYS]["claude"]
            .as_array_mut()
            .unwrap()
            .push(json!({"keys":[{"api-key":CLAUDE_B}]}));
        let catalog = loaded(&doc);
        let group = catalog.providers()[0].id.clone();
        let switch = Edit::EnableExcluded {
            group: group.clone(),
        };
        let ordinary = Edit::SetEnabled {
            group: group.clone(),
            enabled: true,
        };
        assert!(apply(&catalog, &doc, &ordinary).is_err());
        let add_key = Edit::SaveGroup {
            group: Some(group),
            draft: draft(
                Kind::Claude,
                "Work",
                "https://api.example.com/v1",
                vec![new(NEW)],
            ),
        };
        assert!(apply(&catalog, &doc, &add_key).is_err());
        let (next, _) = apply(&catalog, &doc, &switch).unwrap();
        doc[API_KEYS]["claude"][0]["keys"][0]["excluded-models"] = json!(["old-*"]);
        assert_eq!(next, doc);
        assert!(loaded(&next).providers()[0].enabled());
        assert!(apply(&loaded(&next), &next, &switch).is_err());
    }

    #[test]
    fn inherited_and_multiple_wildcards_are_read_only_and_mixed_groups_park_intact() {
        let mut doc = fixture();
        doc[API_KEYS]["claude"][0]["excluded-models"] = json!(["*"]);
        let catalog = loaded(&doc);
        let group = &catalog.providers()[0];
        assert_eq!(
            group.disabled,
            Some(DisabledReason::AllExcluded { can_enable: false })
        );
        let on = Edit::EnableExcluded {
            group: group.id.clone(),
        };
        assert!(apply(&catalog, &doc, &on).is_err());
        doc[API_KEYS]["claude"][0]["keys"][1]["excluded-models"] = json!([]);
        let catalog = loaded(&doc);
        let group = &catalog.providers()[0];
        assert!(group.enabled());
        let off = Edit::SetEnabled {
            group: group.id.clone(),
            enabled: false,
        };
        let (parked, _) = apply(&catalog, &doc, &off).unwrap();
        let catalog = loaded(&parked);
        let on = Edit::SetEnabled {
            group: catalog.providers()[0].id.clone(),
            enabled: true,
        };
        assert_eq!(apply(&catalog, &parked, &on).unwrap().0, doc);
    }

    #[test]
    fn claude_disable_moves_group_outside_api_keys_and_back() {
        let doc = fixture();
        let catalog = loaded(&doc);
        let (groups, _) = ids(&catalog);
        let off = Edit::SetEnabled {
            group: groups[0].clone(),
            enabled: false,
        };
        let (parked, summary) = apply(&catalog, &doc, &off).unwrap();
        assert_eq!(summary, "Disabled Work");
        assert!(parked["api-keys"].get("claude").is_none());
        assert_eq!(parked[PARKED]["claude"][0], doc["api-keys"]["claude"][0]);

        let catalog = loaded(&parked);
        let parked_id = catalog.providers()[0].id.clone();
        assert!(!catalog.providers()[0].enabled());
        let on = Edit::SetEnabled {
            group: parked_id,
            enabled: true,
        };
        let (restored, summary) = apply(&catalog, &parked, &on).unwrap();
        assert_eq!(summary, "Enabled Work");
        assert!(restored.get(PARKED).is_none());
        assert_eq!(
            restored["api-keys"]["claude"][0],
            doc["api-keys"]["claude"][0]
        );
    }

    #[test]
    fn enabling_requires_a_valid_configuration() {
        let mut doc = fixture();
        doc["api-keys"]["openai-compatibility"][0]["base-url"] = json!("http://gw.example.com");
        doc[PARKED] = json!({"claude": [{"name": "Old", "keys": []}]});
        let catalog = loaded(&doc);
        let groups = catalog.providers();
        let parked = groups.iter().find(|g| g.name == "Old").unwrap();
        let local = groups.iter().find(|g| g.name == "local").unwrap();
        for id in [&parked.id, &local.id] {
            let edit = Edit::SetEnabled {
                group: id.clone(),
                enabled: true,
            };
            let error = apply(&catalog, &doc, &edit).unwrap_err();
            assert!(error.starts_with("Fix "), "{error}");
        }
        let doc = fixture();
        let catalog = loaded(&doc);
        let local = catalog.providers()[1].id.clone();
        let on = Edit::SetEnabled {
            group: local.clone(),
            enabled: true,
        };
        let (next, _) = apply(&catalog, &doc, &on).unwrap();
        assert!(
            next["api-keys"]["openai-compatibility"][0]
                .get("disabled")
                .is_none()
        );
        let catalog = loaded(&next);
        let off = Edit::SetEnabled {
            group: catalog.providers()[1].id.clone(),
            enabled: false,
        };
        let (next, _) = apply(&catalog, &next, &off).unwrap();
        assert_eq!(
            next["api-keys"]["openai-compatibility"][0]["disabled"],
            true
        );
    }

    #[test]
    fn delete_needs_the_exact_name() {
        let doc = fixture();
        let catalog = loaded(&doc);
        let (groups, _) = ids(&catalog);
        let wrong = Edit::Delete {
            group: groups[1].clone(),
            confirm: "Local".into(),
        };
        assert_eq!(
            apply(&catalog, &doc, &wrong).unwrap_err(),
            "Type local exactly to delete it"
        );
        let right = Edit::Delete {
            group: groups[1].clone(),
            confirm: "local".into(),
        };
        let (next, _) = apply(&catalog, &doc, &right).unwrap();
        assert!(next["api-keys"].get("openai-compatibility").is_none());
        let catalog = loaded(&next);
        let last = Edit::Delete {
            group: catalog.providers()[0].id.clone(),
            confirm: "Work".into(),
        };
        let (empty, _) = apply(&catalog, &next, &last).unwrap();
        assert!(empty.get("api-keys").is_none());
        assert_eq!(empty["oauth"], doc["oauth"]);
    }

    #[test]
    fn model_edits_preserve_extra_fields_and_per_key_overrides() {
        let doc = fixture();
        let catalog = loaded(&doc);
        let (groups, _) = ids(&catalog);
        let alias = |name: &str, alias: &str| Alias {
            name: name.into(),
            alias: alias.into(),
        };
        let edit = Edit::GroupModels {
            group: groups[0].clone(),
            models: vec![alias("claude-x", "cx"), alias("claude-y", "")],
        };
        let (next, _) = apply(&catalog, &doc, &edit).unwrap();
        let group = &next["api-keys"]["claude"][0];
        assert_eq!(
            group["models"],
            json!([{"name": "claude-x", "alias": "cx", "display-name": "CX"}, {"name": "claude-y"}])
        );
        assert_eq!(
            group["keys"][0]["models"],
            json!([{"name": "per-key", "alias": "pk"}])
        );

        let duplicate = Edit::GroupModels {
            group: groups[0].clone(),
            models: vec![alias("a", "Same"), alias("b", "same")],
        };
        assert_eq!(
            apply(&catalog, &doc, &duplicate).unwrap_err(),
            "Alias same is used twice"
        );
        let shadow = Edit::GroupModels {
            group: groups[0].clone(),
            models: vec![alias("a", "b"), alias("b", "")],
        };
        assert!(apply(&catalog, &doc, &shadow).is_err());

        let oauth = Edit::OAuthModels {
            provider: Provider::Claude,
            aliases: vec![
                alias("claude-opus-4-5", "opus"),
                alias("claude-sonnet-4-5", "sonnet"),
            ],
            excluded: vec!["claude-3-*".into()],
        };
        let (next, _) = apply(&catalog, &doc, &oauth).unwrap();
        assert_eq!(
            next["oauth"]["model-alias"]["claude"],
            json!([
                {"name": "claude-opus-4-5", "alias": "opus", "fork": true},
                {"name": "claude-sonnet-4-5", "alias": "sonnet", "fork": true},
            ])
        );
        assert_eq!(
            next["oauth"]["excluded-models"]["claude"],
            json!(["claude-3-*"])
        );
        assert_eq!(
            next["oauth"]["excluded-models"]["codex"],
            json!(["gpt-5-mini"])
        );
        assert_eq!(next["oauth"]["auth-dir"], "/x");

        let cleared = Edit::OAuthModels {
            provider: Provider::Codex,
            aliases: vec![],
            excluded: vec![],
        };
        let (next, _) = apply(&catalog, &doc, &cleared).unwrap();
        assert!(next["oauth"].get("excluded-models").is_none());
        for bad in [
            Edit::OAuthModels {
                provider: Provider::Codex,
                aliases: vec![alias("same", "same")],
                excluded: vec![],
            },
            Edit::OAuthModels {
                provider: Provider::Codex,
                aliases: vec![alias("gpt-5", "")],
                excluded: vec![],
            },
            Edit::OAuthModels {
                provider: Provider::Codex,
                aliases: vec![],
                excluded: vec!["a".into(), "A".into()],
            },
            Edit::OAuthModels {
                provider: Provider::Codex,
                aliases: vec![],
                excluded: vec!["two words".into()],
            },
        ] {
            assert!(apply(&catalog, &doc, &bad).is_err(), "{bad:?}");
        }
    }
}
