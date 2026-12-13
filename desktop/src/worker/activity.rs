use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;

use super::{Account, Snapshot, Worker, health, priority};

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Activity {
    #[serde(default)]
    pub since: String,
    #[serde(default)]
    pub until: String,
    #[serde(default)]
    pub samples: Vec<Sample>,
    #[serde(default)]
    pub accounts: Vec<Identity>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Sample {
    pub auth_index: String,
    #[serde(deserialize_with = "timestamp")]
    pub at: DateTime<Utc>,
    #[serde(default)]
    pub client: Client,
    pub failed: bool,
    pub tokens: i64,
    pub model: String,
}

fn timestamp<'de, D: serde::Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
    String::deserialize(d)?
        .parse()
        .map_err(serde::de::Error::custom)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize)]
pub enum Client {
    Codex,
    #[serde(rename = "Claude Code")]
    Claude,
    OpenCode,
    #[serde(rename = "curl")]
    Curl,
    #[serde(rename = "Chat Completions")]
    Chat,
    Messages,
    Responses,
    #[default]
    #[serde(other)]
    Unknown,
}

impl Client {
    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::OpenCode => "OpenCode",
            Self::Curl => "curl",
            Self::Chat => "Chat Completions",
            Self::Messages => "Messages",
            Self::Responses => "Responses",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "scope", rename_all = "lowercase")]
pub enum Scope {
    Credential,
    Model { model_key: String },
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Cooldown {
    #[serde(flatten)]
    pub scope: Scope,
    pub reason: String,
    #[serde(deserialize_with = "timestamp")]
    pub retry_at: DateTime<Utc>,
    pub http_status: Option<u16>,
}

impl Cooldown {
    pub fn account_wide(&self) -> bool {
        matches!(self.scope, Scope::Credential)
    }
    pub fn remaining(&self, now: DateTime<Utc>) -> String {
        let remaining = self.retry_at - now;
        let seconds = remaining.num_seconds().max(0) + i64::from(remaining.subsec_nanos() > 0);
        if seconds >= 3600 {
            format!(
                "{}h {:02}m {:02}s",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        } else {
            format!("{}m {:02}s", seconds / 60, seconds % 60)
        }
    }
    pub fn detail(&self, now: DateTime<Utc>) -> String {
        let target = match &self.scope {
            Scope::Credential => "All models",
            Scope::Model { model_key } => model_key.as_str(),
        };
        let status = self
            .http_status
            .map_or(String::new(), |n| format!(" · HTTP {n}"));
        format!(
            "{target} · {}{status} · retry in {}",
            self.reason.replace('_', " "),
            self.remaining(now)
        )
    }
}

impl Identity {
    pub fn active(&self, now: DateTime<Utc>) -> impl Iterator<Item = &Cooldown> {
        self.cooldowns
            .iter()
            .flatten()
            .filter(move |c| c.retry_at > now)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Identity {
    pub cooldowns: Option<Vec<Cooldown>>,
    #[serde(default, deserialize_with = "model_list")]
    pub models: Vec<String>,
    #[serde(default)]
    pub source_models: Vec<String>,
    #[serde(default)]
    pub model_access: Vec<super::ModelAccess>,
    pub auth_index: String,
    pub identity: String,
    pub name: String,
    pub provider: String,
    pub disabled: bool,
    pub config_index: i64,
    pub key_index: i64,
}

fn model_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::<Vec<String>>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Credit {
    pub id: String,
    pub label: String,
    pub count: i64,
    pub expires: String,
    pub confirmation: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Credits {
    pub known: bool,
    #[serde(default, deserialize_with = "null_list")]
    pub credits: Vec<Credit>,
    #[serde(default)]
    pub identity: String,
    #[serde(default)]
    pub redeemable: bool,
}

fn null_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Credit>, D::Error> {
    Ok(Option::<Vec<Credit>>::deserialize(d)?.unwrap_or_default())
}

impl Activity {
    pub fn identity(&self, index: &str) -> Option<&Identity> {
        self.accounts.iter().find(|a| a.auth_index == index)
    }

    pub fn fresh(&self, now: DateTime<Utc>) -> bool {
        self.until
            .parse::<DateTime<Utc>>()
            .is_ok_and(|at| (0..=15).contains(&(now - at).num_seconds()))
    }

    pub fn scope(&self) -> String {
        let time = |s: &str| {
            DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|t| t.with_timezone(&Utc).format("%H:%M").to_string())
                .unwrap_or_else(|| "unknown".into())
        };
        format!(
            "{}–{} UTC · last hour · max 4096 attempts/process",
            time(&self.since),
            time(&self.until)
        )
    }

    pub fn stats(&self, index: Option<&str>) -> String {
        let samples: Vec<_> = self
            .samples
            .iter()
            .filter(|s| index.is_none_or(|i| s.auth_index == i))
            .collect();
        if samples.is_empty() {
            return "No requests · success rate unknown".into();
        }
        let success = samples.iter().filter(|s| !s.failed).count();
        let tokens: i64 = samples
            .iter()
            .fold(0_i64, |total, s| total.saturating_add(s.tokens.max(0)));
        format!(
            "{} requests · {tokens} tokens · {:.1}% success",
            samples.len(),
            success as f64 * 100. / samples.len() as f64
        )
    }
}

impl Snapshot {
    pub fn bound(&self, index: &str) -> Option<&Identity> {
        self.activity
            .identity(index)
            .filter(|_| self.running && self.activity.fresh(Utc::now()))
    }

    pub fn route_name(&self, index: &str) -> String {
        if let Some(a) = self.accounts.iter().find(|a| a.index == index) {
            return format!("{} · {}", a.label, a.provider);
        }
        for group in &self.providers {
            for key in &group.keys {
                if self.key_index(&key.id).as_deref() == Some(index) {
                    return format!("{} · {}", key.masked, group.name);
                }
            }
        }
        "Removed or unknown account".into()
    }

    pub(super) fn check_targets(&self, only: Option<&str>) -> (Vec<Identity>, usize) {
        let mut skipped = 0;
        let mut disabled = std::collections::HashSet::new();
        for group in &self.providers {
            for key in &group.keys {
                if !group.enabled() || key.all_excluded {
                    if let Some(index) = self.key_index(&key.id) {
                        disabled.insert(index);
                    } else if only.is_none() {
                        skipped += 1;
                    }
                }
            }
        }
        let mut targets = Vec::new();
        for account in &self.activity.accounts {
            if only.is_some_and(|index| index != account.auth_index) {
                continue;
            }
            if account.disabled || disabled.contains(&account.auth_index) {
                skipped += 1;
            } else {
                targets.push(account.clone());
            }
        }
        (targets, skipped)
    }

    pub fn key_index(&self, id: &str) -> Option<String> {
        let mut claude_index = 0;
        let mut compat_index = 0;
        for group in &self.providers {
            if group.disabled == Some(super::DisabledReason::Parked) {
                continue;
            }
            for (key_index, key) in group.keys.iter().enumerate() {
                let (provider, config, inner) = if group.kind == super::Kind::Claude {
                    ("claude", claude_index, -1)
                } else {
                    ("openai-compatibility", compat_index, key_index as i64)
                };
                if key.id == id {
                    return self
                        .activity
                        .accounts
                        .iter()
                        .find(|a| {
                            a.name.is_empty()
                                && a.provider == provider
                                && a.config_index == config
                                && a.key_index == inner
                        })
                        .map(|a| a.auth_index.clone());
                }
                if group.kind == super::Kind::Claude {
                    claude_index += 1;
                }
            }
            if group.kind == super::Kind::OpenAiCompatible {
                compat_index += 1;
            }
        }
        None
    }
}

pub fn forecast(used: f64, reset: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let left = (reset - now).num_seconds() as f64;
    if left <= 0. {
        return "Reset reached; check quota again".into();
    }
    if !used.is_finite() || !(0. ..=100.).contains(&used) || left > 604800. {
        return "Pace unknown · insufficient window data".into();
    }
    if used >= 100. {
        return "Weekly quota exhausted".into();
    }
    let elapsed = (604800. - left) / 86400.;
    if elapsed < 1. / 24. || used == 0. {
        return "Pace unknown · insufficient data".into();
    }
    let pace = used / elapsed;
    let days = (100. - used) / pace;
    let outcome = if days * 86400. < left {
        format!(
            "runs out {} before reset",
            super::short_time(now + chrono::Duration::seconds((days * 86400.) as i64))
        )
    } else {
        "lasts through reset".into()
    };
    format!("{pace:.1}% of quota/day · {outcome}")
}

fn release_message(installed: &str, latest: &str) -> String {
    fn parts(v: &str) -> Option<[u64; 3]> {
        let mut parts = v.strip_prefix('v')?.split('.');
        let values = [
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        ];
        parts.next().is_none().then_some(values)
    }
    match (parts(installed), parts(latest)) {
        (Some(a), Some(b)) if a < b => format!(
            "Core {latest} available. Install a Relay build with this version to update from {installed}."
        ),
        (Some(a), Some(b)) if a == b => format!("Core {installed} is up to date."),
        (Some(_), Some(_)) => format!("Core {installed} is newer than stable {latest}."),
        _ => format!("Installed {installed} · stable {latest} · cannot compare versions"),
    }
}

impl Worker {
    pub(super) async fn wait_for_check<F: std::future::Future>(
        &mut self,
        request: F,
    ) -> Option<F::Output> {
        tokio::pin!(request);
        let delay = std::time::Duration::from_secs(5);
        let mut poll = tokio::time::interval_at(tokio::time::Instant::now() + delay, delay);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _=self.interrupted.changed()=>return None,
                result=&mut request=>return Some(result),
                _=poll.tick()=>self.poll_activity().await,
            }
        }
    }

    pub(super) async fn poll_activity(&mut self) {
        let Ok(api) = self.api() else {
            return;
        };
        match api
            .relay_get("/relay/requests")
            .await
            .and_then(|v| serde_json::from_value(v).map_err(|_| super::ApiError::BadJson))
        {
            Ok(activity) => {
                self.snapshot.activity = activity;
                self.bind_accounts();
                self.emit();
            }
            Err(e) => {
                self.snapshot.activity = Activity::default();
                self.snapshot.credits.clear();
                self.snapshot.checks.clear();
                self.snapshot.activity_error = Some(format!("Request history unavailable: {e}"));
                self.emit();
            }
        }
    }

    fn bind_accounts(&mut self) {
        self.snapshot.activity_error = None;
        self.snapshot.credits.retain(|index, credits| {
            self.snapshot
                .activity
                .accounts
                .iter()
                .any(|a| !a.disabled && a.auth_index == *index && a.identity == credits.identity)
        });
        for identity in &self.snapshot.activity.accounts {
            if !identity.name.is_empty() {
                let models = self
                    .snapshot
                    .known_models
                    .entry(identity.provider.clone())
                    .or_default();
                models.extend(identity.models.iter().cloned());
                models.sort();
                models.dedup();
            }
        }
        for group in self.snapshot.providers.clone() {
            let mut choices = Vec::new();
            for key in &group.keys {
                if let Some(index) = self.snapshot.key_index(&key.id)
                    && let Some(account) = self
                        .snapshot
                        .activity
                        .accounts
                        .iter()
                        .find(|a| a.auth_index == index)
                {
                    self.snapshot.known_models.insert(
                        key.id.clone(),
                        account
                            .source_models
                            .iter()
                            .chain(&key.access.disabled)
                            .cloned()
                            .collect(),
                    );
                    choices.extend(account.models.iter().cloned());
                }
            }
            let models = self
                .snapshot
                .known_models
                .entry(format!("api:{}", group.name))
                .or_default();
            models.extend(choices);
            models.sort();
            models.dedup();
        }
        for a in &mut self.snapshot.accounts {
            if let Some(i) = self
                .snapshot
                .activity
                .accounts
                .iter()
                .find(|i| i.name == a.name)
            {
                if !a.identity.is_empty() && a.identity != i.identity {
                    a.checked_at = None;
                    a.additional = Default::default();
                    a.health.usage = None;
                    a.health.quota = health::Check::Unknown(health::Unknown::NotChecked);
                    a.health.auth = health::Check::Unknown(health::Unknown::NotChecked);
                    self.snapshot.checks.remove(&a.index);
                }
                a.availability = if i.disabled {
                    super::Availability::Disabled
                } else {
                    super::Availability::Enabled
                };
                a.index = i.auth_index.clone();
                a.identity = i.identity.clone();
            }
        }
    }

    pub(super) async fn open_usage(&mut self, index: String, identity: String) {
        self.poll_activity().await;
        if !self.snapshot.activity.accounts.iter().any(|a| {
            a.auth_index == index && a.identity == identity && a.provider == "claude" && !a.disabled
        }) {
            return self.report("Account changed; check it again", true);
        }
        match tokio::process::Command::new("/usr/bin/open")
            .arg("https://claude.ai/settings/usage")
            .status()
            .await
        {
            Ok(s) if s.success() => self.report(
                "Opened official Usage page. Check the browser account before redeeming.",
                false,
            ),
            _ => self.report("Could not open browser", true),
        }
    }

    pub(super) async fn check_version(&mut self) {
        let result = async {
            let paths = self.paths()?;
            let output = tokio::process::Command::new(paths.launcher)
                .arg("-check-update")
                .output()
                .await
                .map_err(|_| "Launcher unavailable".to_string())?;
            if !output.status.success() {
                return Err("Stable release service unavailable".into());
            }
            let v: serde_json::Value = serde_json::from_slice(&output.stdout)
                .map_err(|_| "Invalid release response".to_string())?;
            Ok::<_, String>(release_message(
                v["installed"].as_str().unwrap_or("unknown"),
                v["latest"].as_str().unwrap_or("unknown"),
            ))
        }
        .await;
        self.snapshot.update_result =
            Some(result.unwrap_or_else(|e| format!("Update check failed. {e}")));
        self.report("", false);
    }

    pub(super) async fn clear_local(&mut self, index: String, identity: String) {
        let Ok(api) = self.api() else {
            return self.report("Proxy unavailable", true);
        };
        self.busy("Clearing local cooldown");
        let body = json!({
            "auth_index":index,
            "identity":identity,
            "action":"clear-local",
            "confirm":format!("clear-local:{index}")
        });
        let result = api.relay_post("/relay/account", body).await;
        self.poll_activity().await;
        match result {
            Err(e) => self.report(format!("Could not clear local cooldown. {e}"), true),
            Ok(_) => match self
                .snapshot
                .bound(&index)
                .filter(|a| a.identity == identity && a.cooldowns.is_some())
            {
                Some(a) => {
                    let remaining = a.active(Utc::now()).count();
                    self.report(
                        format!("Local reset complete. {remaining} timers remain. Provider quota unchanged."),
                        false,
                    )
                }
                None => self.report("Local reset sent. Remaining timers unavailable.", true),
            },
        }
    }

    pub(super) async fn account_action(&mut self, body: serde_json::Value) {
        self.busy("Saving account");
        let result =
            async {
                let api = self.api()?;
                api.relay_post("/relay/account", body)
                    .await
                    .map_err(|e| e.to_string())?;
                let files = api.auth_files().await.map_err(|e| e.to_string())?;
                self.snapshot.accounts =
                    files
                        .iter()
                        .map(|f| {
                            let mut next = Account::view(f, None, Utc::now());
                            if let Some(old) = self.snapshot.accounts.iter().find(|a| {
                                a.index == next.index && a.availability == next.availability
                            }) {
                                next.identity = old.identity.clone();
                                next.health = old.health.clone();
                                next.additional = old.additional;
                                next.checked_at = old.checked_at;
                            }
                            next
                        })
                        .collect();
                self.poll_activity().await;
                Ok::<_, String>(())
            }
            .await;
        match result {
            Ok(()) => self.report("Account saved", false),
            Err(e) => self.report(format!("Account change failed: {e}"), true),
        }
    }

    pub(super) async fn redeem_credit(&mut self, index: String, identity: String, credit: Credit) {
        self.busy("Redeeming confirmed account reset");
        let result=async {
            let api=self.api()?;
            api.relay_post("/relay/redeem",json!({"auth_index":index,"identity":identity,"credit":credit.id,"confirm":credit.confirmation})).await.map_err(|e|e.to_string())
        }.await;
        match result {
            Ok(v) => {
                self.snapshot.credits.remove(&index);
                self.report(
                    format!(
                        "Provider reset result: {} {}",
                        v["outcome"].as_str().unwrap_or("unknown"),
                        v["warning"].as_str().unwrap_or("")
                    ),
                    false,
                )
            }
            Err(e) => self.report(
                format!("Reset not confirmed: {e}. Check this account before retrying."),
                true,
            ),
        }
    }

    pub(super) async fn check_accounts(&mut self, only: Option<String>) {
        let api = match self.api() {
            Ok(a) => a,
            Err(e) => return self.report(e, true),
        };
        self.poll_activity().await;
        let (accounts, skipped) = self.snapshot.check_targets(only.as_deref());
        let total = accounts.len();
        let mut done = 0;
        self.busy(&format!("Checking 0/{total} · {skipped} disabled skipped"));
        for account in accounts {
            let Some(result) = self
                .wait_for_check(api.relay_post(
                    "/relay/probe",
                    json!({"auth_index":account.auth_index,"identity":account.identity}),
                ))
                .await
            else {
                return self.report("Checks stopped", false);
            };
            self.snapshot.credits.remove(&account.auth_index);
            let note = match result {
                Ok(v) => {
                    if let Ok(value) = serde_json::from_value::<Credits>(v["resets"].clone())
                        && value.identity == account.identity
                    {
                        self.snapshot
                            .credits
                            .insert(account.auth_index.clone(), value);
                    }
                    let code = v["status_code"].as_i64().unwrap_or(0);
                    if code == 200 {
                        if let Some(a) = self
                            .snapshot
                            .accounts
                            .iter_mut()
                            .find(|a| a.index == account.auth_index)
                            && let Some(provider) = priority::Provider::parse(&a.provider)
                        {
                            let now = Utc::now();
                            a.health.auth = health::Check::Ok;
                            a.additional = provider.additional_windows(&v["body"], now);
                            a.checked_at = Some(now);
                            if let Ok(w) = provider.weekly(&v["body"], now) {
                                a.health.usage = Some(health::Usage {
                                    used_percent: w.used_percent,
                                    resets_at: w.resets_at,
                                });
                                a.health.quota = if w.exhausted {
                                    health::Check::Failed(health::QuotaFailure::Exhausted)
                                } else {
                                    health::Check::Ok
                                };
                            } else {
                                a.health.usage = None;
                                a.health.quota =
                                    health::Check::Unknown(health::Unknown::Unrecognized);
                            }
                        }
                        "HTTP 200 · read-only check passed".to_string()
                    } else if code == 0 {
                        "Check unavailable: provider usage access or connection failed".into()
                    } else {
                        format!("Check failed · HTTP {code}")
                    }
                }
                Err(e) => format!("Check failed: {e}"),
            };
            if !note.starts_with("HTTP 200")
                && let Some(a) = self
                    .snapshot
                    .accounts
                    .iter_mut()
                    .find(|a| a.index == account.auth_index)
            {
                a.health.usage = None;
                a.additional = Default::default();
                a.checked_at = Some(Utc::now());
                a.health.quota = health::Check::Unknown(health::Unknown::Unreachable);
                if note.contains("HTTP 401") || note.contains("HTTP 403") {
                    a.health.auth = health::Check::Failed(health::AuthFailure::Rejected);
                }
            }
            self.snapshot
                .checks
                .insert(account.auth_index.clone(), note);
            done += 1;
            self.snapshot.message = format!("Checking {done}/{total} · {skipped} disabled skipped");
            self.emit();
        }
        self.report(
            format!(
                "Checked {done} accounts · {skipped} disabled skipped. No generation requests sent."
            ),
            false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    #[test]
    fn excluded_keys_keep_sdk_positions_but_never_receive_health_checks() {
        let mut catalog = super::super::Catalog::default();
        catalog
            .load(&json!({"api-keys":{"claude":[
                {"keys":[{"api-key":"a","excluded-models":["*"]}]},
                {"excluded-models":["old"," * "],"keys":[
                    {"api-key":"b"},{"api-key":"c","excluded-models":null},
                    {"api-key":"d","excluded-models":[]},{"api-key":"e","excluded-models":["old*"]}
                ]}
            ]}}))
            .unwrap();
        let accounts = (0..5)
            .map(|index| {
                serde_json::from_value(json!({
                    "auth_index":index.to_string(),"identity":"test","provider":"claude",
                    "config_index":index,"key_index":-1,"name":"","disabled":false
                }))
                .unwrap()
            })
            .collect();
        let state = Snapshot {
            providers: catalog.providers(),
            activity: Activity {
                accounts,
                ..Activity::default()
            },
            ..Snapshot::default()
        };
        let mixed = &state.providers[1];
        assert!(mixed.enabled());
        assert_eq!(state.key_index(&mixed.keys[2].id).as_deref(), Some("3"));
        let (targets, skipped) = state.check_targets(None);
        assert_eq!(skipped, 3);
        assert_eq!(
            targets
                .iter()
                .map(|a| a.auth_index.as_str())
                .collect::<Vec<_>>(),
            ["3", "4"]
        );
        assert_eq!(state.check_targets(Some("1")), (vec![], 1));
    }

    #[test]
    fn cooldowns_are_optional_scoped_and_expire_at_the_absolute_deadline() {
        let now = Utc::now();
        let mut raw = json!({"auth_index":"idx","identity":"safe","name":"","provider":"claude","disabled":false,"config_index":0,"key_index":-1});
        let parse = |v: &serde_json::Value| serde_json::from_value::<Identity>(v.clone()).unwrap();
        assert!(parse(&raw).cooldowns.is_none());
        raw["cooldowns"] = json!([]);
        assert_eq!(parse(&raw).cooldowns, Some(vec![]));
        raw["cooldowns"] = json!([
            {"scope":"credential","reason":"credential_quota","retry_at":(now+Duration::seconds(1)).to_rfc3339()},
            {"scope":"model","model_key":"only-this","reason":"quota","http_status":429,"retry_at":(now+Duration::milliseconds(1500)).to_rfc3339(),"remaining_seconds":900}
        ]);
        let account = parse(&raw);
        assert!(account.active(now).next().unwrap().account_wide());
        let later = now + Duration::seconds(1);
        let model = account.active(later).next().unwrap();
        assert!(!model.account_wide());
        assert_eq!(
            model.detail(later),
            "only-this · quota · HTTP 429 · retry in 0m 01s"
        );
        assert_eq!(
            account.active(now + Duration::milliseconds(1500)).count(),
            0
        );
        let activity = Activity {
            until: now.to_rfc3339(),
            ..Default::default()
        };
        assert!(activity.fresh(now));
        assert!(!activity.fresh(now + Duration::seconds(16)));
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(release_message("v8.1.9", "v8.1.10").contains("available"));
        assert!(release_message("v8.1.23", "v8.1.23").contains("up to date"));
        assert!(release_message("unknown", "v8.1.23").contains("cannot compare"));
    }
    #[test]
    fn forecasts_handle_boundaries_and_exhaustion() {
        let now = Utc::now();
        assert!(forecast(100., now + Duration::days(1), now).contains("exhausted"));
        assert!(forecast(20., now, now).contains("Reset reached"));
        assert!(forecast(1., now + Duration::days(7), now).contains("insufficient"));
        assert!(forecast(80., now + Duration::days(6), now).contains("before reset"));
        assert!(forecast(10., now + Duration::days(1), now).contains("through reset"));
    }
}
