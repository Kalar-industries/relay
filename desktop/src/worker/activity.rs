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
    pub at: String,
    pub failed: bool,
    pub tokens: i64,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Identity {
    #[serde(default, deserialize_with = "model_list")]
    pub models: Vec<String>,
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
    pub fn recent(&self, index: &str) -> Vec<&Sample> {
        self.samples
            .iter()
            .filter(|s| s.auth_index == index)
            .collect()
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
    pub fn route_name(&self, index: &str) -> String {
        if let Some(a) = self.accounts.iter().find(|a| a.index == index) {
            return format!("{} / {}", a.provider, a.label);
        }
        for group in &self.providers {
            for key in &group.keys {
                if self.key_index(&key.id).as_deref() == Some(index) {
                    return format!("{} / {}", group.name, key.masked);
                }
            }
        }
        "Removed or unknown account".into()
    }

    pub fn key_index(&self, id: &str) -> Option<String> {
        let mut claude_index = 0;
        let mut compat_index = 0;
        for group in &self.providers {
            if group.kind == super::Kind::Claude && !group.enabled {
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
        return "0% remaining · exhausted before reset".into();
    }
    let elapsed = (604800. - left) / 86400.;
    if elapsed < 1. / 24. || used == 0. {
        return format!(
            "{:.1}% remaining · pace unknown · insufficient data",
            100. - used
        );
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
    format!(
        "{:.1}% remaining · {pace:.1}% of quota/day · {outcome}",
        100. - used
    )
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
        match result {
            Ok(v) => self.report(v, false),
            Err(e) => self.report(format!("Update check failed: {e}"), true),
        }
    }

    pub(super) async fn account_action(
        &mut self,
        index: String,
        identity: String,
        action: String,
        value: String,
    ) {
        let result=async {
            let api=self.api()?;
            let body=json!({"auth_index":index,"identity":identity,"action":action,"label":value,"confirm":value,"disabled":value=="true"});
            api.relay_post("/relay/account",body).await.map_err(|e|e.to_string())?;
            let files=api.auth_files().await.map_err(|e|e.to_string())?;
            self.snapshot.accounts=files.iter().map(|f|{
                let mut next=Account::view(f,None,Utc::now());
                if let Some(old)=self.snapshot.accounts.iter().find(|a|a.index==next.index&&a.availability==next.availability){next.health=old.health.clone();next.five_hour=old.five_hour;next.checked_at=old.checked_at;}
                next
            }).collect();
            self.poll_activity().await;
            Ok::<_,String>(())
        }.await;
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
        let accounts: Vec<_> = self
            .snapshot
            .activity
            .accounts
            .iter()
            .filter(|a| only.as_ref().is_none_or(|i| i == &a.auth_index))
            .cloned()
            .collect();
        let skipped = accounts.iter().filter(|a| a.disabled).count()
            + if only.is_none() {
                self.snapshot
                    .providers
                    .iter()
                    .filter(|g| !g.enabled)
                    .map(|g| {
                        g.keys
                            .iter()
                            .filter(|k| self.snapshot.key_index(&k.id).is_none())
                            .count()
                    })
                    .sum::<usize>()
            } else {
                0
            };
        let total = accounts.iter().filter(|a| !a.disabled).count();
        let mut done = 0;
        self.busy(&format!("Checking 0/{total} · {skipped} disabled skipped"));
        for account in accounts.into_iter().filter(|a| !a.disabled) {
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
                            a.five_hour = provider.five_hour(&v["body"], now).ok();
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
                a.five_hour = None;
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
