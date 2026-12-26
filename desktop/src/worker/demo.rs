use std::collections::HashMap;
use std::sync::mpsc;

use chrono::{Duration, Timelike, Utc};
use serde_json::{Value, json};

use super::activity::{Activity, Client, Cooldown, Identity, Sample, Scope};
use super::api::{AuthFile, AuthStatus};
use super::health::{Probe, ProbeError};
use super::priority::{self, NamedWindow, Plan, Provider, Window};
use super::providers::{Catalog, ModelAccess};
use super::{
    Account, Channels, Command, Edit, Edited, PORT, QuotaHistory, QuotaPoint, STALE, STOP_TO_SAVE,
    Snapshot, edit,
};

const CLAUDE_MODELS: [&str; 3] = ["claude-haiku-4-5", "claude-opus-4-5", "claude-sonnet-4-5"];
const CODEX_MODELS: [&str; 3] = ["gpt-5", "gpt-5-codex", "gpt-5-mini"];
const GEMINI_MODELS: [&str; 3] = ["gemini-2.5-flash", "gemini-2.5-pro", "gemini-3-pro-preview"];
const RUNNING: &str = "Demo proxy running. Nothing listens on a port and no data leaves Relay.";
const NO_COPY: &str = "The demo never copies keys. Real keys stay in the real app.";

pub fn spawn() -> Channels {
    let (command_tx, command_rx) = mpsc::channel();
    let (snapshot_tx, snapshot_rx) = mpsc::channel();
    let handle = std::thread::Builder::new()
        .name("relay-demo".into())
        .spawn(move || {
            let mut demo = Demo::new();
            if snapshot_tx.send(demo.snapshot.clone()).is_err() {
                return;
            }
            loop {
                match command_rx.recv_timeout(std::time::Duration::from_secs(3)) {
                    Ok(Command::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(command) => demo.handle(command),
                    Err(mpsc::RecvTimeoutError::Timeout) if demo.snapshot.running => {
                        demo.tick(Utc::now())
                    }
                    Err(_) => continue,
                }
                if snapshot_tx.send(demo.snapshot.clone()).is_err() {
                    break;
                }
            }
        })
        .expect("spawn demo thread");
    (command_tx, snapshot_rx, handle)
}

fn sample_config() -> Value {
    json!({
        "oauth": {
            "model-alias": {"claude": [{"name": "claude-opus-4-5", "alias": "opus"}]},
            "excluded-models": {"codex": ["gpt-5-mini"]},
        },
        "api-keys": {
            "claude": [{
                "name": "Anthropic direct",
                "models": [{"name": "claude-sonnet-4-5", "alias": "sonnet-direct"}],
                "keys": [{"api-key": "demo-anthropic-key-0001"}, {"api-key": "demo-anthropic-key-0002"}],
            }],
            "openai-compatibility": [
                {
                    "name": "Local Llama",
                    "base-url": "http://127.0.0.1:11434/v1",
                    "models": [{"name": "llama3.1:8b", "alias": "llama"}],
                    "keys": [{"api-key": "demo-local-llama-key-0003"}],
                },
                {
                    "name": "Imported gateway",
                    "disabled": true,
                    "base-url": "https://gateway.example.com/v1",
                    "headers": {"x-team": "demo"},
                    "keys": [{"api-key": "demo-gateway-key-0004"}],
                },
            ],
        },
        "relay-disabled-providers": {"claude": [{
            "name": "Old office proxy",
            "base-url": "http://proxy.example.net/v1",
            "keys": [{"api-key": "demo-old-proxy-key-0005"}],
        }]},
    })
}

fn account(name: &str, label: &str, provider: &str, priority: i32) -> AuthFile {
    AuthFile {
        name: name.into(),
        label: label.into(),
        provider: provider.into(),
        priority,
        disabled: false,
        auth_index: Some(name.into()),
        account_id: None,
        status: AuthStatus::Active,
        unavailable: false,
        next_retry: None,
    }
}

fn window(used: f64, days: i64) -> Window {
    Window {
        used_percent: used,
        resets_at: Utc::now() + Duration::days(days) + Duration::hours(3),
        exhausted: used >= 100.,
    }
}

fn gemini_quota(started: chrono::DateTime<Utc>) -> Value {
    let at = |offset: Duration| (started + offset).to_rfc3339();
    json!({"groups": [
        {"displayName": "Gemini Models", "buckets": [
            {"bucketId": "gemini-weekly", "window": "weekly", "remainingFraction": 0.85, "resetTime": at(Duration::days(5) + Duration::hours(6))},
            {"bucketId": "gemini-5h", "window": "5h", "remainingFraction": 1}
        ]},
        {"displayName": "Claude and GPT models", "buckets": [
            {"bucketId": "3p-weekly", "window": "weekly", "remainingFraction": 0.5, "resetTime": at(Duration::days(2) + Duration::hours(12))},
            {"bucketId": "3p-5h", "window": "5h", "remainingFraction": 1}
        ]}
    ]})
}

fn sample_accounts(started: chrono::DateTime<Utc>) -> (Vec<AuthFile>, HashMap<String, Probe>) {
    let mut lab = account("claude-lab.json", "lab@example.com", "claude", 1);
    lab.status = AuthStatus::Error;
    let mut night = account("codex-night.json", "night@example.com", "codex", 3);
    night.unavailable = true;
    night.next_retry = Some(Utc::now() + Duration::hours(3));
    let mut backup = account("codex-backup.json", "backup@example.com", "codex", 1);
    backup.disabled = true;
    let files = vec![
        account("claude-work.json", "work@example.com", "claude", 3),
        account("claude-personal.json", "personal@example.com", "claude", 2),
        lab,
        account("codex-dev.json", "dev@example.com", "codex", 5),
        account("codex-team.json", "team@example.com", "codex", 4),
        night,
        backup,
        account(
            "antigravity-gemini.json",
            "gemini@example.com",
            "antigravity",
            1,
        ),
    ];
    let probes = HashMap::from([
        ("claude-work.json".to_string(), Ok(Some(window(42., 2)))),
        (
            "claude-personal.json".to_string(),
            Err(ProbeError::Status(401)),
        ),
        ("claude-lab.json".to_string(), Ok(Some(window(12., 4)))),
        ("codex-dev.json".to_string(), Ok(Some(window(100., 1)))),
        ("codex-team.json".to_string(), Err(ProbeError::Unreachable)),
        ("codex-night.json".to_string(), Ok(Some(window(81., 5)))),
        (
            "antigravity-gemini.json".to_string(),
            Ok(Provider::Antigravity
                .weekly(&gemini_quota(started), started)
                .unwrap_or_default()),
        ),
    ]);
    (files, probes)
}

/// Weekly quota readings that end at the current usage: busy days and quiet
/// nights since each cycle began, then a steady six hours. Codex burns fast
/// enough to run dry before its next restock; Claude keeps pace.
fn sample_history(accounts: &[Account], now: chrono::DateTime<Utc>) -> QuotaHistory {
    let mut latest = QuotaHistory::default();
    latest.record_accounts(accounts, now);
    let per_hour = |p: &QuotaPoint| match (p.account.as_str(), p.pool.as_str()) {
        ("claude-work.json", _) => 0.5,
        ("codex-night.json", _) => 2.4,
        (_, "Gemini") => 0.4,
        (_, "Claude & GPT") => 0.7,
        _ => 0.,
    };
    latest
        .points()
        .iter()
        .flat_map(|p| {
            let recent = (0..=24).map(move |step| QuotaPoint {
                at: p.at - Duration::minutes(15 * step),
                used_percent: (p.used_percent - per_hour(p) * step as f64 / 4.).max(0.),
                ..p.clone()
            });
            let six_hours_ago = (p.used_percent - per_hour(p) * 6.).max(0.);
            cycle_history(p, six_hours_ago, p.at - Duration::hours(6)).chain(recent)
        })
        .collect::<Vec<_>>()
        .into()
}

/// A reading every three hours from the cycle start of `p` until `until`,
/// when usage reached `used`. Daytime hours burn more than night hours.
fn cycle_history(
    p: &QuotaPoint,
    used: f64,
    until: chrono::DateTime<Utc>,
) -> impl Iterator<Item = QuotaPoint> {
    let start = p.resets_at - Duration::days(7);
    let hours = (until - start).num_hours().max(0);
    let busy = move |h: i64| {
        if (8..22).contains(&(start + Duration::hours(h)).hour()) {
            1.
        } else {
            0.15
        }
    };
    let total: f64 = (0..hours).map(busy).sum();
    let p = p.clone();
    (0..hours)
        .scan(0., move |spent, h| {
            *spent += busy(h);
            Some((h + 1, *spent))
        })
        .filter(move |&(h, _)| h % 3 == 0 && h < hours)
        .map(move |(h, spent)| QuotaPoint {
            at: start + Duration::hours(h),
            used_percent: used * spent / total,
            ..p.clone()
        })
}

struct Demo {
    doc: Value,
    catalog: Catalog,
    files: Vec<AuthFile>,
    probes: HashMap<String, Probe>,
    snapshot: Snapshot,
    added: usize,
    started: chrono::DateTime<Utc>,
    cleared: std::collections::HashSet<String>,
    sequence: usize,
    disabled_models: std::collections::HashSet<(String, String)>,
}

impl Demo {
    fn new() -> Demo {
        let doc = sample_config();
        let started = Utc::now();
        let (files, probes) = sample_accounts(started);
        let mut demo = Demo {
            doc,
            catalog: Catalog::default(),
            files,
            probes,
            snapshot: Snapshot {
                demo: true,
                port: PORT,
                automatic: true,
                running: true,
                ..Snapshot::default()
            },
            added: 0,
            started,
            cleared: Default::default(),
            sequence: 0,
            disabled_models: Default::default(),
        };
        demo.snapshot.model_catalog = Some(
            serde_json::from_value(json!({
                "version": 2,
                "last_run": {
                    "finished_at": started.to_rfc3339(),
                    "outcome": "partially_applied",
                    "added": [{"id":"claude-demo-sonnet"}, {"id":"gemini-demo-flash"}]
                },
                "held": {"codex-pro/codex-demo-pro": {"reason":"smoke_failed"}},
                "core_upgrade": {"current":"v8.1.23","target":"v8.1.38"}
            }))
            .unwrap(),
        );
        demo.snapshot.sdk_version = "v8.1.23 (demo fixture)".into();
        demo.reload();
        let notes = demo.rebalance();
        demo.refresh(notes);
        demo.snapshot.quota_history = sample_history(&demo.snapshot.accounts, started);
        demo
    }

    fn reload(&mut self) {
        let loaded = self.catalog.load(&self.doc);
        self.snapshot.config_error = loaded.err();
        self.snapshot.providers = self.catalog.providers();
        self.snapshot.revision = self.catalog.revision();
    }

    fn report(&mut self, message: impl Into<String>, error: bool) {
        self.snapshot.message = message.into();
        self.snapshot.error = error;
        self.snapshot.busy = false;
    }

    fn refresh(&mut self, notes: Vec<String>) {
        if self.snapshot.running {
            let now = Utc::now();
            self.snapshot.accounts = self
                .files
                .iter()
                .map(|f| Account::view(f, self.probes.get(&f.name), now))
                .collect();
            self.sample_activity();
        } else {
            self.snapshot.activity = Activity::default();
            self.snapshot.accounts.clear();
        }
        let message = match (notes.is_empty(), self.snapshot.running) {
            (false, _) => notes.join(". "),
            (true, true) => RUNNING.into(),
            (true, false) => "Stopped".into(),
        };
        self.report(message, false);
    }

    fn sample_activity(&mut self) {
        let now = Utc::now();
        let mut activity = Activity {
            since: (now - Duration::minutes(45)).to_rfc3339(),
            until: now.to_rfc3339(),
            ..Activity::default()
        };
        for a in &mut self.snapshot.accounts {
            a.identity = format!("demo-{}", a.name);
            if a.provider == Provider::Antigravity.name() && a.health.usage.is_some() {
                a.additional =
                    Provider::Antigravity.additional_windows(&gemini_quota(self.started), now);
            } else if a.health.usage.is_some() {
                a.additional.five_hour = Some(Window {
                    used_percent: 23.,
                    resets_at: self.started + Duration::hours(3),
                    exhausted: false,
                });
                if a.name == "claude-work.json" {
                    a.additional.scoped = vec![
                        NamedWindow {
                            name: "Opus".into(),
                            window: Window {
                                used_percent: 63.,
                                resets_at: self.started + Duration::days(4),
                                exhausted: false,
                            },
                        },
                        NamedWindow {
                            name: "Fable".into(),
                            window: Window {
                                used_percent: 12.,
                                resets_at: self.started
                                    + Duration::days(5)
                                    + Duration::minutes(241),
                                exhausted: false,
                            },
                        },
                    ];
                }
            }
            let catalog = match a.provider.as_str() {
                "claude" => CLAUDE_MODELS,
                "antigravity" => GEMINI_MODELS,
                _ => CODEX_MODELS,
            };
            let model_access: Vec<_> = catalog
                .into_iter()
                .filter(|id| {
                    !self.doc["oauth"]["excluded-models"][&a.provider]
                        .as_array()
                        .is_some_and(|rules| rules.iter().any(|rule| rule == id))
                })
                .map(|id| ModelAccess {
                    id: id.to_owned(),
                    enabled: !self
                        .disabled_models
                        .contains(&(a.index.clone(), id.to_owned())),
                })
                .collect();
            activity.accounts.push(Identity {
                cooldowns: Some(
                    if a.name == "codex-night.json" && !self.cleared.contains(&a.index) {
                        vec![Cooldown {
                            scope: Scope::Credential,
                            reason: "credential_quota".into(),
                            retry_at: self.started + Duration::minutes(48),
                            http_status: None,
                        }]
                    } else {
                        vec![]
                    },
                ),
                source_models: Vec::new(),
                models: model_access
                    .iter()
                    .filter(|m| m.enabled)
                    .map(|m| m.id.clone())
                    .collect(),
                model_access,
                auth_index: a.index.clone(),
                identity: a.identity.clone(),
                name: a.name.clone(),
                provider: a.provider.clone(),
                disabled: a.availability == super::Availability::Disabled,
                config_index: -1,
                key_index: -1,
            });
            self.snapshot
                .credits
                .entry(a.index.clone())
                .or_insert_with(|| super::Credits {
                    known: true,
                    identity: a.identity.clone(),
                    redeemable: true,
                    credits: vec![super::Credit {
                        id: "demo-reset".into(),
                        label: "Weekly reset (demo)".into(),
                        count: 2,
                        expires: (now + Duration::days(4)).to_rfc3339(),
                        confirmation: "demo-confirmation".into(),
                    }],
                });
        }
        let mut claude = 0;
        let mut compat = 0;
        for g in &self.snapshot.providers {
            if g.disabled == Some(super::DisabledReason::Parked) {
                continue;
            }
            for (j, k) in g.keys.iter().enumerate() {
                let is_claude = g.kind == super::Kind::Claude;
                activity.accounts.push(Identity {
                    cooldowns: Some(if is_claude && j == 1 && !self.cleared.contains(&k.id) {
                        vec![Cooldown {
                            scope: Scope::Model {
                                model_key: "claude-sonnet-4-5".into(),
                            },
                            reason: "quota".into(),
                            retry_at: self.started + Duration::minutes(8),
                            http_status: Some(429),
                        }]
                    } else {
                        vec![]
                    }),
                    source_models: Vec::new(),
                    model_access: Vec::new(),
                    models: g.models.iter().map(|m| m.name.clone()).collect(),
                    auth_index: k.id.clone(),
                    identity: format!("demo-{}", k.id),
                    name: String::new(),
                    provider: if is_claude {
                        "claude"
                    } else {
                        "openai-compatibility"
                    }
                    .into(),
                    disabled: !g.enabled() || k.all_excluded,
                    config_index: if is_claude { claude } else { compat },
                    key_index: if is_claude { -1 } else { j as i64 },
                });
                if is_claude {
                    claude += 1;
                }
            }
            if g.kind == super::Kind::OpenAiCompatible {
                compat += 1;
            }
        }
        activity.samples = std::mem::take(&mut self.snapshot.activity.samples);
        self.snapshot.activity = activity;
        if self.snapshot.activity.samples.is_empty() {
            for offset in (0..48).rev() {
                self.tick(
                    now - Duration::seconds(if offset < 12 { offset * 4 } else { offset * 50 }),
                );
            }
        }
    }

    fn tick(&mut self, now: chrono::DateTime<Utc>) {
        let a = &mut self.snapshot.activity;
        a.until = now.to_rfc3339();
        a.samples.retain(|s| s.at > now - Duration::hours(1));
        let candidates: Vec<_> = a
            .accounts
            .iter()
            .filter(|i| {
                !i.disabled
                    && (matches!(i.name.as_str(), "claude-work.json" | "codex-team.json")
                        || i.name.is_empty())
            })
            .collect();
        if candidates.is_empty() {
            return;
        }
        self.sequence += 1;
        let target = candidates[self.sequence % candidates.len()];
        let (client, model) = match target.provider.as_str() {
            "claude" if target.name.is_empty() => (Client::OpenCode, "claude-sonnet-4-5"),
            "claude" => (Client::Claude, "claude-opus-4-5"),
            "codex" => (Client::Codex, "gpt-5"),
            _ => (Client::Chat, "llama3.1:8b"),
        };
        a.samples.push(Sample {
            client,
            model: model.into(),
            auth_index: target.auth_index.clone(),
            at: now,
            tokens: 225 + (self.sequence % 7) as i64 * 123,
            failed: self.sequence.is_multiple_of(9) || target.active(now).next().is_some(),
        });
    }

    fn rebalance(&mut self) -> Vec<String> {
        if !self.snapshot.automatic || !self.snapshot.running {
            return Vec::new();
        }
        let mut notes = Vec::new();
        for provider in Provider::ALL {
            let targets = match priority::plan(provider, &self.files, &self.probes) {
                Plan::Apply { targets, .. } => targets,
                Plan::Incomplete(account) => {
                    notes.push(format!(
                        "Kept {} order: no usage for {account}",
                        provider.name()
                    ));
                    continue;
                }
                Plan::Skip => continue,
            };
            for file in &mut self.files {
                if let Some(priority) = targets.get(&file.name) {
                    file.priority = *priority;
                }
            }
        }
        notes
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Theme(theme) => {
                self.snapshot.theme = theme;
                self.report("Demo appearance changed", false)
            }
            Command::ClearLocal { index, identity } => {
                if !self.snapshot.activity.identity(&index).is_some_and(|a| {
                    a.identity == identity && a.active(Utc::now()).next().is_some()
                }) {
                    return self.report("Account or cooldown changed", true);
                }
                self.cleared.insert(index);
                self.refresh(vec!["Local timers cleared. No provider reset.".into()]);
            }
            Command::OpenUsage { .. } => {
                self.report("Demo: Usage page not opened. No browser started.", false)
            }
            Command::CheckCatalog => {
                if let Some(catalog) = &mut self.snapshot.model_catalog {
                    catalog.last_run.finished_at = Utc::now().to_rfc3339();
                    catalog.last_run.outcome = "unchanged".into();
                    catalog.last_run.added = None;
                }
                self.report("Demo catalog checked locally.", false)
            }
            Command::CheckVersion => {
                self.snapshot.update_result =
                    Some("Demo · Core v8.1.24 available. No network request sent.".into());
                self.report("", false)
            }
            Command::CheckAccounts(only) => {
                let (accounts, skipped) = self.snapshot.check_targets(only.as_deref());
                let checked = accounts.len();
                for a in accounts {
                    self.snapshot.checks.insert(
                        a.auth_index.clone(),
                        "Demo · read-only health check passed".into(),
                    );
                }
                self.report(
                    format!("Demo checked {checked} accounts · {skipped} disabled skipped"),
                    false,
                );
            }
            Command::SetModels {
                index,
                identity,
                models,
                enabled,
            } => {
                if !self
                    .snapshot
                    .bound(&index)
                    .is_some_and(|a| a.can_switch(&identity, &models, enabled))
                {
                    return self.report("Account or model changed", true);
                }
                let count = models.len();
                for model in models {
                    if enabled {
                        self.disabled_models.remove(&(index.clone(), model));
                    } else {
                        self.disabled_models.insert((index.clone(), model));
                    }
                }
                self.refresh(vec![format!(
                    "{count} sample {} {}",
                    if count == 1 { "model" } else { "models" },
                    if enabled { "enabled" } else { "disabled" }
                )]);
            }
            Command::AccountAction {
                index,
                identity,
                action,
                value,
            } => {
                let Some(position) = self.files.iter().position(|a| {
                    a.auth_index.as_ref() == Some(&index) && format!("demo-{}", a.name) == identity
                }) else {
                    return self.report("Account changed", true);
                };
                match action.as_str() {
                    "label" => self.files[position].label = value,
                    "enabled" => self.files[position].disabled = value == "true",
                    "delete" if value == self.files[position].name => {
                        self.files.remove(position);
                    }
                    _ => return self.report("Invalid account change", true),
                }
                self.refresh(vec!["Sample account saved".into()]);
            }
            Command::Redeem {
                index,
                identity,
                credit,
            } => {
                let Some(account) = self
                    .snapshot
                    .accounts
                    .iter()
                    .find(|a| a.index == index && a.identity == identity)
                else {
                    return self.report("Account changed", true);
                };
                if account.availability == super::Availability::Disabled {
                    return self.report("Account disabled", true);
                }
                if let Some(credits) = self.snapshot.credits.get_mut(&index)
                    && let Some(c) = credits.credits.iter_mut().find(|c| {
                        c.id == credit.id && c.confirmation == credit.confirmation && c.count > 0
                    })
                {
                    c.count -= 1;
                    c.confirmation = format!("demo-confirmation-{}", c.count);
                    self.report("Demo reset redeemed. No provider request sent.", false);
                    return;
                }
                self.report("Credit changed; check again", true);
            }
            Command::Start if self.snapshot.running => self.report("Already running", false),
            Command::Start => {
                self.snapshot.running = true;
                let notes = self.rebalance();
                self.refresh(notes);
            }
            Command::Stop => {
                self.snapshot.running = false;
                self.refresh(Vec::new());
            }
            Command::Refresh if self.snapshot.running => {
                let notes = self.rebalance();
                self.refresh(notes);
            }
            Command::Login(_) | Command::SetPriority(..) | Command::Refresh
                if !self.snapshot.running =>
            {
                self.report("Relay is not running", true)
            }
            Command::Refresh => {}
            Command::Login(provider) => {
                self.added += 1;
                let name = format!("{}-new-{}.json", provider.name(), self.added);
                let label = format!("new{}@example.com", self.added);
                self.probes.insert(
                    name.clone(),
                    Ok(provider.has_weekly_quota().then(|| window(0., 7))),
                );
                self.files.push(account(&name, &label, provider.name(), 0));
                self.refresh(vec![format!(
                    "Added sample {} account {label}. The demo never opens a browser.",
                    provider.name()
                )]);
            }
            Command::SetPriority(name, value) => {
                match self.files.iter_mut().find(|f| f.name == name) {
                    Some(file) => {
                        file.priority = value;
                        self.refresh(vec!["Priority saved".into()]);
                    }
                    None => self.report(format!("Unknown account {name}"), true),
                }
            }
            Command::Automatic(on) => {
                self.snapshot.automatic = on;
                let mut notes = self.rebalance();
                if notes.is_empty() {
                    notes.push(
                        if on {
                            "Automatic priority on"
                        } else {
                            "Automatic priority off"
                        }
                        .into(),
                    );
                }
                self.refresh(notes);
            }
            Command::CopyClientKey | Command::CopyApiKey(_) => self.report(NO_COPY, false),
            Command::Edit {
                request,
                revision,
                edit,
            } => self.edit(request, revision, &edit),
            Command::Quit => {}
        }
    }

    fn edit(&mut self, request: u64, revision: u64, change: &Edit) {
        let result = if self.snapshot.running {
            Err(STOP_TO_SAVE.to_string())
        } else if !self.catalog.is_current(&self.doc, revision) {
            Err(STALE.to_string())
        } else {
            edit::apply(&self.catalog, &self.doc, change).map(|(next, summary)| {
                self.doc = next;
                summary
            })
        };
        self.reload();
        let (message, error) = match &result {
            Ok(summary) => (format!("{summary} in this demo window"), false),
            Err(reason) => (reason.clone(), true),
        };
        self.snapshot.edited = Some(Edited {
            request,
            result: result.map(drop),
        });
        self.report(message, error);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration as Wait;

    use super::super::health::Check;
    use super::super::{Availability, GroupDraft, KeyDraft, Kind, Mode, Secret};
    use super::*;

    fn next(snapshots: &mpsc::Receiver<Snapshot>) -> Snapshot {
        snapshots.recv_timeout(Wait::from_secs(5)).unwrap()
    }

    #[test]
    fn sign_in_model_switch_is_local_and_survives_stop() {
        let mut demo = Demo::new();
        let index = "claude-work.json";
        let model = CLAUDE_MODELS[0];
        let change = |enabled| Command::SetModels {
            index: index.into(),
            identity: format!("demo-{index}"),
            models: vec![model.into()],
            enabled,
        };
        let enabled = |demo: &Demo, name: &str| {
            demo.snapshot
                .activity
                .identity(name)
                .unwrap()
                .model_access
                .iter()
                .find(|m| m.id == model)
                .unwrap()
                .enabled
        };
        demo.handle(change(false));
        demo.handle(Command::Stop);
        demo.handle(Command::Start);
        assert!(!enabled(&demo, index));
        assert!(enabled(&demo, "claude-lab.json"));
        demo.handle(change(true));
        assert!(enabled(&demo, index));

        let bulk = |models: Vec<String>, enabled| Command::SetModels {
            index: index.into(),
            identity: format!("demo-{index}"),
            models,
            enabled,
        };
        let all: Vec<String> = demo
            .snapshot
            .activity
            .identity(index)
            .unwrap()
            .model_access
            .iter()
            .map(|m| m.id.clone())
            .collect();
        assert!(all.len() > 1);
        demo.handle(bulk(vec![all[0].clone(), all[0].clone()], false));
        assert!(demo.snapshot.error);
        assert!(enabled(&demo, index));
        demo.handle(bulk(all.clone(), false));
        assert!(!demo.snapshot.error, "{}", demo.snapshot.message);
        let access = |demo: &Demo| {
            demo.snapshot
                .activity
                .identity(index)
                .unwrap()
                .model_access
                .clone()
        };
        assert!(access(&demo).iter().all(|m| !m.enabled));
        demo.handle(bulk(all, true));
        assert!(access(&demo).iter().all(|m| m.enabled));
    }

    #[test]
    fn simulated_switches_and_local_clears_keep_their_identity_and_credits() {
        let mut demo = Demo::new();
        demo.handle(Command::Theme(super::super::Theme::Dark));
        assert_eq!(demo.snapshot.theme, super::super::Theme::Dark);
        let account = demo.snapshot.accounts[0].clone();
        let switch = |identity| Command::AccountAction {
            index: account.index.clone(),
            identity,
            action: "enabled".into(),
            value: "true".into(),
        };
        demo.handle(switch("stale".into()));
        assert!(demo.snapshot.error);
        assert_eq!(
            demo.snapshot.accounts[0].availability,
            Availability::Enabled
        );
        demo.handle(switch(account.identity.clone()));
        assert_eq!(
            demo.snapshot.accounts[0].availability,
            Availability::Disabled
        );
        let key = &demo
            .snapshot
            .providers
            .iter()
            .find(|g| g.keys.len() == 2)
            .unwrap()
            .keys[1];
        let index = demo.snapshot.key_index(&key.id).unwrap();
        let current = demo.snapshot.bound(&index).unwrap();
        assert!(!current.active(Utc::now()).next().unwrap().account_wide());
        let identity = current.identity.clone();
        let credits = demo.snapshot.credits.clone();
        let clear = |identity| Command::ClearLocal {
            index: index.clone(),
            identity,
        };
        demo.handle(clear("stale".into()));
        assert!(demo.snapshot.error);
        demo.handle(clear(identity));
        assert!(!demo.snapshot.error);
        demo.handle(Command::Refresh);
        assert_eq!(
            demo.snapshot
                .bound(&index)
                .unwrap()
                .active(Utc::now())
                .count(),
            0
        );
        assert_eq!(demo.snapshot.credits, credits);
        assert!(
            demo.snapshot
                .bound("codex-night.json")
                .unwrap()
                .active(Utc::now())
                .next()
                .unwrap()
                .account_wide()
        );
        demo.handle(Command::Stop);
        assert!(demo.snapshot.activity.samples.is_empty());
    }

    #[test]
    fn demo_checks_and_confirmed_resets_are_local_and_keep_priorities() {
        let mut demo = Demo::new();
        let priorities: Vec<_> = demo.files.iter().map(|a| a.priority).collect();
        demo.handle(Command::CheckAccounts(None));
        assert!(demo.snapshot.message.contains("3 disabled skipped"));
        assert_eq!(
            priorities,
            demo.files.iter().map(|a| a.priority).collect::<Vec<_>>()
        );
        let a = demo.snapshot.accounts[0].clone();
        let credit = demo.snapshot.credits[&a.index].credits[0].clone();
        demo.handle(Command::Redeem {
            index: a.index.clone(),
            identity: a.identity.clone(),
            credit: credit.clone(),
        });
        assert_eq!(demo.snapshot.credits[&a.index].credits[0].count, 1);
        demo.handle(Command::Redeem {
            index: a.index.clone(),
            identity: a.identity,
            credit,
        });
        assert!(demo.snapshot.error);
        assert_eq!(demo.snapshot.credits[&a.index].credits[0].count, 1);
    }

    #[test]
    fn demo_flag_wins_before_any_real_paths() {
        let args = |list: &[&str]| {
            list.iter()
                .map(Into::into)
                .collect::<Vec<std::ffi::OsString>>()
        };
        assert_eq!(
            Mode::from_args(args(&["relay", "--start-proxy", "--demo"])),
            Mode::Demo
        );
        assert_eq!(
            Mode::from_args(args(&["relay", "--start-proxy"])),
            Mode::Real { start_proxy: true }
        );
        assert_eq!(
            Mode::from_args(args(&["--demo"])),
            Mode::Real { start_proxy: false }
        );
    }

    #[test]
    fn demo_shows_examples_of_every_state() {
        let demo = Demo::new();
        let s = &demo.snapshot;
        assert!(s.demo && s.running && !s.error);
        let states: Vec<(&str, String)> = s
            .accounts
            .iter()
            .map(|a| (a.label.as_str(), a.health.headline(a.availability)))
            .collect();
        for expected in [
            ("work@example.com", "Ready"),
            ("personal@example.com", "Sign in again"),
            ("lab@example.com", "Sign in again"),
            ("dev@example.com", "Limit reached"),
            ("team@example.com", "Usage unknown"),
            ("night@example.com", "Ready"),
            ("backup@example.com", "Disabled"),
        ] {
            assert!(
                states.contains(&(expected.0, expected.1.to_string())),
                "{states:?}"
            );
        }
        assert!(
            s.accounts
                .iter()
                .any(|a| a.availability == Availability::Disabled
                    && a.health.auth == Check::Unknown(super::super::Unknown::Disabled))
        );
        let issues: Vec<bool> = s.providers.iter().map(|g| g.issue.is_some()).collect();
        assert_eq!(issues, [false, true, false, false]);
        assert!(s.message.contains("Kept claude order"), "{}", s.message);
        let codex = s.activity.identity("codex-dev.json").unwrap();
        assert!(codex.model_access.iter().all(|m| m.id != "gpt-5-mini"));
    }

    #[test]
    fn demo_edits_stay_in_memory_and_never_copy() {
        let (commands, snapshots, handle) = spawn();
        let first = next(&snapshots);
        assert!(first.demo);
        let local = first.providers[2].id.clone();
        let edit = Edit::SetEnabled {
            group: local.clone(),
            enabled: false,
        };
        commands
            .send(Command::Edit {
                request: 1,
                revision: first.revision,
                edit: edit.clone(),
            })
            .unwrap();
        let refused = next(&snapshots);
        assert_eq!(refused.message, STOP_TO_SAVE);
        assert_eq!(
            refused.edited,
            Some(Edited {
                request: 1,
                result: Err(STOP_TO_SAVE.into())
            })
        );

        commands.send(Command::Stop).unwrap();
        let stopped = next(&snapshots);
        assert!(!stopped.running && stopped.accounts.is_empty());
        commands
            .send(Command::Edit {
                request: 2,
                revision: stopped.revision,
                edit,
            })
            .unwrap();
        let saved = next(&snapshots);
        assert!(!saved.error, "{saved:?}");
        assert!(saved.message.ends_with("in this demo window"));
        assert!(!saved.providers[2].enabled());

        let add = Edit::SaveGroup {
            group: None,
            draft: GroupDraft {
                kind: Kind::OpenAiCompatible,
                name: "Example".into(),
                base_url: "https://api.example.org/v1".into(),
                keys: vec![KeyDraft::New(Secret::new("demo-typed-key-0099"))],
            },
        };
        commands
            .send(Command::Edit {
                request: 3,
                revision: stopped.revision,
                edit: add.clone(),
            })
            .unwrap();
        assert_eq!(next(&snapshots).message, STALE);
        commands
            .send(Command::Edit {
                request: 4,
                revision: saved.revision,
                edit: add,
            })
            .unwrap();
        let added = next(&snapshots);
        assert_eq!(added.providers.len(), 5, "{added:?}");

        commands
            .send(Command::CopyApiKey(added.providers[0].keys[0].id.clone()))
            .unwrap();
        assert_eq!(next(&snapshots).message, NO_COPY);
        commands.send(Command::CopyClientKey).unwrap();
        assert_eq!(next(&snapshots).message, NO_COPY);

        commands.send(Command::Start).unwrap();
        commands
            .send(Command::Login(Provider::Antigravity))
            .unwrap();
        next(&snapshots);
        let signed = next(&snapshots);
        assert!(signed.message.contains("never opens a browser"));
        assert_eq!(signed.accounts.len(), 9);
        let gemini = signed
            .accounts
            .iter()
            .find(|a| a.name == "antigravity-new-1.json")
            .unwrap();
        assert_eq!(gemini.health.headline(gemini.availability), "Ready");
        assert_eq!(gemini.health.usage, None);
        drop(commands);
        handle.join().unwrap();
    }
}
