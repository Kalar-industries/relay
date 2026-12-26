use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use std::os::fd::AsRawFd;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::history::QuotaHistory;
use super::providers;

const MAX_FILE: u64 = 1 << 20;

#[derive(Clone, Debug)]
pub struct Paths {
    pub data: PathBuf,
    pub launcher: PathBuf,
    pub port: u16,
}

impl Paths {
    pub fn config(&self) -> PathBuf {
        self.data.join("config.yaml")
    }

    pub fn auth(&self) -> PathBuf {
        self.data.join("auth")
    }

    pub fn settings(&self) -> PathBuf {
        self.data.join("relay.json")
    }

    pub fn history(&self) -> PathBuf {
        self.data.join("quota-history.json")
    }
}

pub struct Secrets {
    pub client_key: String,
    pub management_key: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub automatic: bool,
    pub theme: Theme,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            automatic: true,
            theme: Theme::System,
            extra: Default::default(),
        }
    }
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn private_dir(path: &Path) -> Result<(), String> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("cannot create {}: {e}", path.display())),
    }
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.file_type().is_dir() || meta.uid() != uid() {
        return Err(format!(
            "{} must be a directory owned by you",
            path.display()
        ));
    }
    if meta.mode() & 0o777 != 0o700 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

fn read_private(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(format!(
            "{} must be a private regular file owned by you",
            path.display()
        ));
    }
    let mut raw = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if raw.len() as u64 > MAX_FILE {
        return Err(format!("{} is too large", path.display()));
    }
    Ok(Some(raw))
}

fn write_private(path: &Path, raw: &[u8], replace: bool) -> Result<(), String> {
    let target = if replace {
        path.with_extension(format!("{}.tmp", random_hex()?))
    } else {
        path.to_path_buf()
    };
    let mut file: File = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&target)
        .map_err(|e| format!("{}: {e}", target.display()))?;
    let result = file
        .write_all(raw)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            if replace {
                fs::rename(&target, path)
            } else {
                Ok(())
            }
        });
    if result.is_err() {
        let _ = fs::remove_file(&target);
    }
    result.map_err(|e| format!("{}: {e}", path.display()))
}

fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("random source: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn config_document(paths: &Paths, secrets: &Secrets) -> Value {
    json!({
        "config-version": 8,
        "server": {"host": "127.0.0.1", "port": paths.port},
        "access": {"api-keys": [secrets.client_key]},
        "management": {"secret-key": secrets.management_key},
        "oauth": {"auth-dir": paths.auth().to_string_lossy()},
        "routing": {"strategy": "fill-first", "session-affinity": true},
    })
}

pub fn configured_port(paths: &Paths) -> Result<u16, String> {
    let Some(raw) = read_private(&paths.config())? else {
        return Ok(paths.port);
    };
    let doc: Value = serde_json::from_slice(&raw).map_err(|_| "Invalid Relay configuration")?;
    doc.pointer("/server/port")
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok())
        .filter(|p| *p > 0)
        .ok_or_else(|| "Invalid local port".into())
}

fn parse_config(paths: &Paths, raw: &[u8]) -> Result<Secrets, String> {
    let invalid = || {
        format!(
            "{} was not written by Relay; move it away to recreate",
            paths.config().display()
        )
    };
    let mut doc: Value = serde_json::from_slice(raw).map_err(|_| invalid())?;
    let text = |pointer: &str| {
        doc.pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let secrets = Secrets {
        client_key: text("/access/api-keys/0").ok_or_else(invalid)?,
        management_key: text("/management/secret-key").ok_or_else(invalid)?,
    };
    providers::check_sections(&doc)
        .map_err(|reason| format!("{} is not valid: {reason}", paths.config().display()))?;
    if let Some(section) = doc.get_mut("oauth").and_then(Value::as_object_mut) {
        section.remove("model-alias");
        section.remove("excluded-models");
    }
    let root = doc.as_object_mut().ok_or_else(invalid)?;
    root.remove(providers::API_KEYS);
    root.remove(providers::PARKED);
    let mut expected = config_document(paths, &secrets);
    if doc["routing"].is_object() {
        expected["routing"] = doc["routing"].clone();
    }
    if doc != expected {
        return Err(invalid());
    }
    Ok(secrets)
}

pub fn prepare(paths: &Paths) -> Result<Secrets, String> {
    private_dir(&paths.data)?;
    private_dir(&paths.auth())?;
    if let Some(raw) = read_private(&paths.config())? {
        return parse_config(paths, &raw);
    }
    let secrets = Secrets {
        client_key: random_hex()?,
        management_key: random_hex()?,
    };
    let raw =
        serde_json::to_vec_pretty(&config_document(paths, &secrets)).map_err(|e| e.to_string())?;
    write_private(&paths.config(), &raw, false)?;
    Ok(secrets)
}

pub fn read_raw(paths: &Paths) -> Result<Option<Vec<u8>>, String> {
    read_private(&paths.config())
}

pub fn check(paths: &Paths, raw: &[u8]) -> Result<(), String> {
    parse_config(paths, raw).map(drop)
}

pub struct WriteLock {
    _auth: File,
}

pub fn lock_for_write(paths: &Paths) -> Result<WriteLock, String> {
    private_dir(&paths.data)?;
    private_dir(&paths.auth())?;
    let auth = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(paths.auth())
        .map_err(|e| format!("{}: {e}", paths.auth().display()))?;
    if unsafe { libc::flock(auth.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(
            "Another Relay proxy is using these accounts. Stop it before saving changes.".into(),
        );
    }
    Ok(WriteLock { _auth: auth })
}

pub fn replace_config(_lock: &WriteLock, paths: &Paths, raw: &[u8]) -> Result<(), String> {
    write_private(&paths.config(), raw, true)?;
    File::open(&paths.data)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| format!("{}: {e}", paths.data.display()))
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ModelCatalog {
    version: u8,
    pub last_run: CatalogRun,
    pub held: std::collections::BTreeMap<String, HeldModel>,
    pub core_upgrade: Option<CoreUpgrade>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct CatalogRun {
    #[serde(default)]
    pub started_at: String,
    pub finished_at: String,
    pub outcome: String,
    pub added: Option<Vec<AddedModel>>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AddedModel {
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct HeldModel {
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct CoreUpgrade {
    pub current: String,
    pub target: String,
}

pub fn model_catalog(paths: &Paths) -> Option<ModelCatalog> {
    let dir = paths.data.join("catalog-sync");
    let meta = fs::symlink_metadata(&dir).ok()?;
    if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o777 != 0o700 {
        return None;
    }
    let raw = read_private(&dir.join("state.json")).ok()??;
    let state: ModelCatalog = serde_json::from_slice(&raw).ok()?;
    (state.version == 2).then_some(state)
}

pub fn settings(paths: &Paths) -> Result<Settings, String> {
    match read_private(&paths.settings())? {
        Some(raw) => serde_json::from_slice(&raw).map_err(|_| "Invalid Relay preferences".into()),
        None => Ok(Settings::default()),
    }
}

pub fn update_settings(paths: &Paths, update: impl FnOnce(&mut Settings)) -> Result<(), String> {
    private_dir(&paths.data)?;
    let mut prefs = settings(paths)?;
    update(&mut prefs);
    let raw = serde_json::to_vec(&prefs).map_err(|e| e.to_string())?;
    write_private(&paths.settings(), &raw, true)
}

/// Best effort: a missing, unreadable, or corrupt history starts empty.
pub fn load_history(paths: &Paths) -> QuotaHistory {
    read_private(&paths.history())
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn save_history(paths: &Paths, history: &QuotaHistory) -> Result<(), String> {
    private_dir(&paths.data)?;
    let raw = serde_json::to_vec(history).map_err(|e| e.to_string())?;
    write_private(&paths.history(), &raw, true)
}

pub fn launcher_ready(path: &Path) -> Result<(), String> {
    let meta =
        fs::metadata(path).map_err(|_| format!("launcher not found at {}", path.display()))?;
    if !meta.is_file() || meta.mode() & 0o111 == 0 {
        return Err(format!("{} is not an executable file", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn temp_paths(tag: &str) -> Paths {
        let base =
            std::env::temp_dir().join(format!("relay-worker-{tag}-{}", random_hex().unwrap()));
        Paths {
            data: base.join("Relay"),
            launcher: base.join("cpa-launcher"),
            port: 18327,
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn catalog_reads_only_private_v2_state() {
        let paths = temp_paths("catalog");
        let dir = paths.data.join("catalog-sync");
        assert!(model_catalog(&paths).is_none());
        assert!(!dir.exists());
        fs::create_dir_all(&paths.data).unwrap();
        private_dir(&dir).unwrap();
        let path = dir.join("state.json");
        write_private(&path, br#"{"confirmed_digests":{}}"#, false).unwrap();
        assert!(model_catalog(&paths).is_none());
        let raw = br#"{"version":2,"last_run":{"finished_at":"2026-12-26T01:00:00Z","outcome":"unchanged","added":null},"held":{"test":{"reason":"served_missing"}},"core_upgrade":{"current":"v8.1.23","target":""}}"#;
        write_private(&path, raw, true).unwrap();
        let state = model_catalog(&paths).unwrap();
        assert_eq!(state.held["test"].reason, "served_missing");
        assert_eq!(state.core_upgrade.unwrap().target, "");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(model_catalog(&paths).is_none());
        assert_eq!(mode(&path), 0o644);
        fs::remove_dir_all(paths.data.parent().unwrap()).unwrap();
    }

    #[test]
    fn prepare_creates_private_config_once() {
        let paths = temp_paths("prepare");
        fs::create_dir_all(paths.data.parent().unwrap()).unwrap();
        let first = prepare(&paths).unwrap();
        assert_eq!(mode(&paths.data), 0o700);
        assert_eq!(mode(&paths.auth()), 0o700);
        assert_eq!(mode(&paths.config()), 0o600);
        assert_eq!(first.client_key.len(), 64);
        assert_ne!(first.client_key, first.management_key);
        let doc: Value = serde_json::from_slice(&fs::read(paths.config()).unwrap()).unwrap();
        assert_eq!(doc.pointer("/routing/strategy"), Some(&json!("fill-first")));
        assert_eq!(doc.pointer("/routing/session-affinity"), Some(&json!(true)));
        assert_eq!(doc.pointer("/server/port"), Some(&json!(18327)));
        let again = prepare(&paths).unwrap();
        assert_eq!(again.client_key, first.client_key);
        assert_eq!(again.management_key, first.management_key);
        fs::remove_dir_all(paths.data.parent().unwrap()).unwrap();
    }

    #[test]
    fn migrated_config_preserves_security_boundaries() {
        let mut paths = temp_paths("migrated");
        fs::create_dir_all(paths.data.parent().unwrap()).unwrap();
        let keys = prepare(&paths).unwrap();
        let mut doc = config_document(&paths, &keys);
        doc["server"]["port"] = json!(8317);
        doc["routing"]["retry"] = json!({"request-retry":3});
        doc["oauth"]["model-alias"] = json!({});
        doc["api-keys"] = json!({"claude":[]});
        fs::write(paths.config(), doc.to_string()).unwrap();
        paths.port = configured_port(&paths).unwrap();
        assert_eq!(paths.port, 8317);
        assert_eq!(prepare(&paths).unwrap().client_key, keys.client_key);
        doc["server"]["host"] = json!("0.0.0.0");
        assert!(parse_config(&paths, doc.to_string().as_bytes()).is_err());
        fs::remove_dir_all(paths.data.parent().unwrap()).unwrap();
    }

    #[test]
    fn api_keys_accept_claude_parked_and_validated_openai_compatibility() {
        let paths = temp_paths("api-keys");
        let keys = Secrets {
            client_key: "client".into(),
            management_key: "management".into(),
        };
        let parses = |section: Value| {
            let mut doc = config_document(&paths, &keys);
            doc["api-keys"] = section;
            parse_config(&paths, doc.to_string().as_bytes()).is_ok()
        };
        let disabled = json!({"name":"local","disabled":true});
        assert!(parses(json!({"claude":[]})));
        assert!(parses(json!({"openai-compatibility":[disabled]})));
        assert!(parses(
            json!({"claude":[{}],"openai-compatibility":[disabled, disabled]})
        ));
        assert!(!parses(json!({})));
        assert!(!parses(json!([])));
        assert!(!parses(json!({"gemini":[]})));
        assert!(!parses(json!({"claude":[],"codex":[]})));
        assert!(!parses(json!({"claude":{}})));
        assert!(!parses(json!({"openai-compatibility":{}})));
        assert!(!parses(json!({"openai-compatibility":["local"]})));
        assert!(!parses(json!({"openai-compatibility":[{"name":"local"}]})));
        assert!(!parses(
            json!({"openai-compatibility":[{"disabled":false}]})
        ));
        assert!(!parses(
            json!({"openai-compatibility":[{"disabled":"true"}]})
        ));
        assert!(!parses(
            json!({"openai-compatibility":[disabled, {"disabled":false}]})
        ));
        let valid =
            json!({"name":"gw","base-url":"https://gw.example.com/v1","keys":[{"api-key":"sk-x"}]});
        assert!(parses(json!({"openai-compatibility":[valid]})));
        assert!(parses(json!({"claude":[{"keys":[]}]})));
        let parked = |section: Value| {
            let mut doc = config_document(&paths, &keys);
            doc[providers::PARKED] = section;
            parse_config(&paths, doc.to_string().as_bytes()).is_ok()
        };
        assert!(parked(json!({"claude":[{"keys":[{"api-key":"sk-x"}]}]})));
        assert!(!parked(json!({"codex":[]})));
        assert!(!parses(json!({"claude":[{"disabled":true}]})));
    }

    #[test]
    fn write_lock_excludes_a_running_launcher_and_writes_privately() {
        let paths = temp_paths("lock");
        fs::create_dir_all(paths.data.parent().unwrap()).unwrap();
        prepare(&paths).unwrap();
        let held = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(paths.auth())
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert!(lock_for_write(&paths).is_err());
        drop(held);
        let lock = lock_for_write(&paths).unwrap();
        let raw = fs::read(paths.config()).unwrap();
        replace_config(&lock, &paths, &raw).unwrap();
        assert_eq!(mode(&paths.config()), 0o600);
        assert!(!paths.config().with_extension("tmp").exists());
        fs::remove_dir_all(paths.data.parent().unwrap()).unwrap();
    }

    #[test]
    fn prepare_refuses_foreign_or_public_config() {
        let paths = temp_paths("foreign");
        fs::create_dir_all(paths.data.parent().unwrap()).unwrap();
        prepare(&paths).unwrap();
        fs::set_permissions(paths.config(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(prepare(&paths).is_err());
        fs::remove_file(paths.config()).unwrap();
        write_private(&paths.config(), br#"{"config-version": 8}"#, false).unwrap();
        assert!(prepare(&paths).is_err());
        fs::remove_dir_all(paths.data.parent().unwrap()).unwrap();
    }

    #[test]
    fn old_preferences_default_to_system_and_keep_unrelated_keys() {
        let paths = temp_paths("theme");
        fs::create_dir_all(&paths.data).unwrap();
        write_private(
            &paths.settings(),
            br#"{"automatic":false,"other":1}"#,
            false,
        )
        .unwrap();
        assert_eq!(settings(&paths).unwrap().theme, Theme::System);
        update_settings(&paths, |s| s.theme = Theme::Light).unwrap();
        let prefs = settings(&paths).unwrap();
        assert!(!prefs.automatic);
        assert_eq!(prefs.theme, Theme::Light);
        assert_eq!(prefs.extra["other"], 1);
        fs::set_permissions(paths.settings(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(update_settings(&paths, |s| s.theme = Theme::Dark).is_err());
        fs::remove_dir_all(paths.data.parent().unwrap()).unwrap();
    }

    #[test]
    fn quota_history_saves_privately_and_loads_best_effort() {
        let paths = temp_paths("history");
        fs::create_dir_all(paths.data.parent().unwrap()).unwrap();
        assert_eq!(load_history(&paths), QuotaHistory::default());
        let point = super::super::history::QuotaPoint {
            at: chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
            provider: "claude".into(),
            pool: String::new(),
            account: "work.json".into(),
            used_percent: 42.,
            resets_at: chrono::DateTime::from_timestamp(1_800_100_000, 0).unwrap(),
        };
        let history = QuotaHistory::from(vec![point]);
        save_history(&paths, &history).unwrap();
        assert_eq!(mode(&paths.history()), 0o600);
        assert_eq!(load_history(&paths), history);
        save_history(&paths, &history).unwrap();
        assert_eq!(fs::read_dir(&paths.data).unwrap().count(), 1);
        fs::write(paths.history(), b"not json").unwrap();
        assert_eq!(load_history(&paths), QuotaHistory::default());
        write_private(&paths.history(), b"[]", true).unwrap();
        fs::set_permissions(paths.history(), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(load_history(&paths), QuotaHistory::default());
        fs::remove_dir_all(paths.data.parent().unwrap()).unwrap();
    }

    #[test]
    fn automatic_setting_round_trips_privately() {
        let paths = temp_paths("settings");
        fs::create_dir_all(paths.data.parent().unwrap()).unwrap();
        assert!(settings(&paths).unwrap().automatic);
        update_settings(&paths, |s| s.automatic = false).unwrap();
        update_settings(&paths, |s| s.theme = Theme::Dark).unwrap();
        assert!(!settings(&paths).unwrap().automatic);
        assert_eq!(settings(&paths).unwrap().theme, Theme::Dark);
        assert_eq!(mode(&paths.settings()), 0o600);
        update_settings(&paths, |s| s.automatic = true).unwrap();
        assert!(settings(&paths).unwrap().automatic);
        fs::remove_dir_all(paths.data.parent().unwrap()).unwrap();
    }
}
