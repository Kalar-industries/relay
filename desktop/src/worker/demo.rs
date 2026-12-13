use std::collections::HashMap;
use std::sync::mpsc;

use chrono::{Duration, Utc};
use serde_json::{Value, json};

use super::api::{AuthFile, AuthStatus};
use super::health::ProbeError;
use super::priority::{self, Plan, Provider, Window};
use super::providers::Catalog;
use super::{Account, Channels, Command, Edit, Edited, PORT, STALE, STOP_TO_SAVE, Snapshot, edit};

const CLAUDE_MODELS: [&str; 3] = ["claude-haiku-4-5", "claude-opus-4-5", "claude-sonnet-4-5"];
const CODEX_MODELS: [&str; 3] = ["gpt-5", "gpt-5-codex", "gpt-5-mini"];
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
            while let Ok(command) = command_rx.recv() {
                if command == Command::Quit {
                    break;
                }
                demo.handle(command);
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

fn sample_accounts() -> (Vec<AuthFile>, HashMap<String, Result<Window, ProbeError>>) {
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
    ];
    let probes = HashMap::from([
        ("claude-work.json".to_string(), Ok(window(42., 2))),
        (
            "claude-personal.json".to_string(),
            Err(ProbeError::Status(401)),
        ),
        ("claude-lab.json".to_string(), Ok(window(12., 4))),
        ("codex-dev.json".to_string(), Ok(window(100., 1))),
        ("codex-team.json".to_string(), Err(ProbeError::Unreachable)),
        ("codex-night.json".to_string(), Ok(window(81., 5))),
    ]);
    (files, probes)
}

fn excluded(patterns: &[String], model: &str) -> bool {
    patterns.iter().any(|pattern| {
        let pattern = pattern.to_lowercase();
        match pattern.strip_suffix('*') {
            Some(prefix) => model.starts_with(prefix),
            None => model == pattern,
        }
    })
}

struct Demo {
    doc: Value,
    catalog: Catalog,
    files: Vec<AuthFile>,
    probes: HashMap<String, Result<Window, ProbeError>>,
    snapshot: Snapshot,
    added: usize,
}

impl Demo {
    fn new() -> Demo {
        let doc = sample_config();
        let (files, probes) = sample_accounts();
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
        };
        demo.snapshot.sdk_version = "v8.1.23 (demo fixture)".into();
        demo.reload();
        let notes = demo.rebalance();
        demo.refresh(notes);
        demo
    }

    fn reload(&mut self) {
        let loaded = self.catalog.load(&self.doc);
        self.snapshot.config_error = loaded.err();
        self.snapshot.providers = self.catalog.providers();
        self.snapshot.oauth_models = self.catalog.oauth_models();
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
            self.snapshot.models = self.models();
            self.sample_activity();
        } else {
            self.snapshot.accounts.clear();
            self.snapshot.models.clear();
        }
        let message = match (notes.is_empty(), self.snapshot.running) {
            (false, _) => notes.join(". "),
            (true, true) => RUNNING.into(),
            (true, false) => "Stopped".into(),
        };
        self.report(message, false);
    }

    fn sample_activity(&mut self) {
        use super::activity::{Activity, Identity, Sample};
        self.snapshot.known_models.insert(
            "claude".into(),
            CLAUDE_MODELS.iter().map(|m| m.to_string()).collect(),
        );
        self.snapshot.known_models.insert(
            "codex".into(),
            CODEX_MODELS.iter().map(|m| m.to_string()).collect(),
        );
        let now = Utc::now();
        let mut activity = Activity {
            since: (now - Duration::minutes(45)).to_rfc3339(),
            until: now.to_rfc3339(),
            ..Activity::default()
        };
        for (i, a) in self.snapshot.accounts.iter_mut().enumerate() {
            a.identity = format!("demo-{}", a.name);
            a.five_hour = Some(Window {
                used_percent: 23.,
                resets_at: now + Duration::hours(3),
                exhausted: false,
            });
            activity.accounts.push(Identity {
                models: Vec::new(),
                auth_index: a.index.clone(),
                identity: a.identity.clone(),
                name: a.name.clone(),
                provider: a.provider.clone(),
                disabled: a.availability == super::Availability::Disabled,
                config_index: -1,
                key_index: -1,
            });
            if i < 3 {
                for n in 0..(8 + i) {
                    activity.samples.push(Sample {
                        auth_index: a.index.clone(),
                        at: (now - Duration::minutes((n * 3 + i) as i64)).to_rfc3339(),
                        failed: n == 3,
                        tokens: 1200,
                        model: if a.provider == "claude" {
                            "claude-sonnet-4-5"
                        } else {
                            "gpt-5"
                        }
                        .into(),
                    });
                }
            }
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
            if g.kind == super::Kind::Claude && !g.enabled {
                continue;
            }
            for (j, k) in g.keys.iter().enumerate() {
                let is_claude = g.kind == super::Kind::Claude;
                activity.accounts.push(Identity {
                    models: Vec::new(),
                    auth_index: k.id.clone(),
                    identity: format!("demo-{}", k.id),
                    name: String::new(),
                    provider: if is_claude {
                        "claude"
                    } else {
                        "openai-compatibility"
                    }
                    .into(),
                    disabled: !g.enabled,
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
        activity.samples.sort_by(|a, b| a.at.cmp(&b.at));
        self.snapshot.activity = activity;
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

    fn models(&self) -> Vec<String> {
        let oauth = self.catalog.oauth_models();
        let mut ids = Vec::new();
        for (provider, base) in [
            (Provider::Claude, CLAUDE_MODELS),
            (Provider::Codex, CODEX_MODELS),
        ] {
            if !self
                .files
                .iter()
                .any(|f| f.provider == provider.name() && !f.disabled)
            {
                continue;
            }
            let Some(models) = oauth.iter().find(|m| m.provider == provider) else {
                continue;
            };
            ids.extend(
                base.iter()
                    .filter(|m| !excluded(&models.excluded, m))
                    .map(|m| m.to_string()),
            );
            ids.extend(models.aliases.iter().map(|a| a.alias.clone()));
        }
        for group in self.catalog.providers().iter().filter(|g| g.enabled) {
            ids.extend(group.models.iter().map(|m| {
                if m.alias.is_empty() {
                    m.name.clone()
                } else {
                    m.alias.clone()
                }
            }));
        }
        ids.sort();
        ids.dedup();
        ids
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::OpenUsage { .. } => self.report(
                "Demo: official Usage page confirmation accepted. No browser opened.",
                false,
            ),
            Command::CheckVersion => self.report(
                "Demo: linked SDK v8.1.23; stable v8.1.24 available. No network request sent.",
                false,
            ),
            Command::CheckAccounts(only) => {
                let mut checked = 0;
                let mut skipped = if only.is_none() {
                    self.snapshot
                        .providers
                        .iter()
                        .filter(|g| !g.enabled && g.kind == super::Kind::Claude)
                        .map(|g| g.keys.len())
                        .sum::<usize>()
                } else {
                    0
                };
                for a in &self.snapshot.activity.accounts {
                    if only.as_ref().is_some_and(|i| i != &a.auth_index) {
                        continue;
                    }
                    if a.disabled {
                        skipped += 1;
                        continue;
                    }
                    self.snapshot.checks.insert(
                        a.auth_index.clone(),
                        "Demo · read-only health check passed".into(),
                    );
                    checked += 1;
                }
                self.report(
                    format!("Demo checked {checked} accounts · {skipped} disabled skipped"),
                    false,
                );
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
                self.probes.insert(name.clone(), Ok(window(0., 7)));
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
            ("night@example.com", "Paused"),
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
        assert!(s.models.contains(&"opus".to_string()));
        assert!(s.models.contains(&"llama".to_string()));
        assert!(!s.models.contains(&"gpt-5-mini".to_string()));
        assert!(s.message.contains("Kept claude order"), "{}", s.message);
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
        assert!(!saved.providers[2].enabled);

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
        commands.send(Command::Login(Provider::Codex)).unwrap();
        next(&snapshots);
        let signed = next(&snapshots);
        assert!(signed.message.contains("never opens a browser"));
        assert_eq!(signed.accounts.len(), 8);
        drop(commands);
        handle.join().unwrap();
    }
}
