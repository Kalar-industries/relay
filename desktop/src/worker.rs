mod activity;
mod api;
pub use activity::{Activity, Cooldown, Credit, Credits, Identity, Sample};
mod child;
mod demo;
mod edit;
mod files;
pub use files::Theme;
mod health;
mod history;
pub use history::{QuotaHistory, QuotaPoint};
mod login;
mod priority;
mod providers;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::JoinHandle;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle as TaskHandle;
use tokio::time::{MissedTickBehavior, interval_at, timeout};

use api::{Api, ApiError, AuthFile};
use child::Launcher;
use files::Paths;
use health::{Probe, ProbeError};
use priority::{ApplyError, Plan, PriorityWriter};
use providers::{Catalog, Rejected};

pub use health::{Availability, Check, Health, Unknown, short_time};
pub use priority::Provider;
pub use providers::{
    DisabledReason, Edit, Endpoint, GroupDraft, KeyDraft, Kind, ModelAccess, ProviderGroup, Secret,
};
#[cfg(test)]
pub use {
    health::{AuthFailure, Usage},
    priority::{NamedWindow, Window},
};

pub const PORT: u16 = 18327;
pub const STOP_TO_SAVE: &str = "Stop the proxy in Settings to save changes.";
const STALE: &str = "Settings changed on disk. The list is updated; review and save again.";
const PBCOPY: &str = "/usr/bin/pbcopy";
const CYCLE: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    OpenUsage {
        index: String,
        identity: String,
    },
    CheckVersion,
    CheckCatalog,
    Theme(Theme),
    ClearLocal {
        index: String,
        identity: String,
    },
    CheckAccounts(Option<String>),
    SetModels {
        index: String,
        identity: String,
        models: Vec<String>,
        enabled: bool,
    },
    AccountAction {
        index: String,
        identity: String,
        action: String,
        value: String,
    },
    Redeem {
        index: String,
        identity: String,
        credit: Credit,
    },
    Start,
    Stop,
    Refresh,
    Login(Provider),
    SetPriority(String, i32),
    Automatic(bool),
    CopyClientKey,
    CopyApiKey(String),
    Edit {
        request: u64,
        revision: u64,
        edit: Edit,
    },
    Quit,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub known_models: HashMap<String, Vec<String>>,
    pub sdk_version: String,
    pub model_catalog: Option<files::ModelCatalog>,
    pub catalog_check: Option<DateTime<Utc>>,
    pub update_result: Option<String>,
    pub activity: Activity,
    pub activity_error: Option<String>,
    pub checks: HashMap<String, String>,
    pub credits: HashMap<String, Credits>,
    pub quota_history: QuotaHistory,
    pub demo: bool,
    pub port: u16,
    pub running: bool,
    pub busy: bool,
    pub automatic: bool,
    pub theme: Theme,
    pub accounts: Vec<Account>,
    pub providers: Vec<ProviderGroup>,
    pub config_error: Option<String>,
    pub revision: u64,
    pub message: String,
    pub error: bool,
    pub edited: Option<Edited>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edited {
    pub request: u64,
    pub result: Result<(), String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub index: String,
    pub identity: String,
    pub additional: priority::AdditionalWindows,
    pub checked_at: Option<DateTime<Utc>>,
    pub name: String,
    pub label: String,
    pub provider: String,
    pub priority: i32,
    pub availability: Availability,
    pub health: Health,
}

impl Account {
    pub fn view(file: &AuthFile, probe: Option<&Probe>, now: DateTime<Utc>) -> Account {
        let (availability, health) = health::assess(file, probe);
        Account {
            index: file.auth_index.clone().unwrap_or_default(),
            identity: String::new(),
            additional: Default::default(),
            checked_at: probe.map(|_| now),
            name: file.name.clone(),
            label: file.label.clone(),
            provider: file.provider.clone(),
            priority: file.priority,
            availability,
            health,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Mode {
    Demo,
    Real { start_proxy: bool },
}

impl Mode {
    pub fn from_args(args: impl IntoIterator<Item = OsString>) -> Mode {
        let args: Vec<OsString> = args.into_iter().skip(1).collect();
        if args.iter().any(|a| a == "--demo") {
            Mode::Demo
        } else {
            Mode::Real {
                start_proxy: args.iter().any(|a| a == "--start-proxy"),
            }
        }
    }
}

type Channels = (
    mpsc::Sender<Command>,
    mpsc::Receiver<Snapshot>,
    JoinHandle<()>,
);

pub fn launch(mode: &Mode) -> Channels {
    match mode {
        Mode::Demo => demo::spawn(),
        Mode::Real { start_proxy } => {
            let channels = spawn_with(default_paths(), PathBuf::from(PBCOPY));
            if *start_proxy {
                let _ = channels.0.send(Command::Start);
            }
            channels
        }
    }
}

fn default_paths() -> Result<Paths, String> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or("HOME is not set")?;
    let exe = std::env::current_exe().map_err(|e| format!("cannot find Relay executable: {e}"))?;
    let dir = exe
        .parent()
        .ok_or("cannot find Relay executable directory")?;
    let mut paths = Paths {
        data: PathBuf::from(home).join("Library/Application Support/Relay"),
        launcher: dir.join("cpa-launcher"),
        port: PORT,
    };
    paths.port = files::configured_port(&paths)?;
    Ok(paths)
}

fn spawn_with(paths: Result<Paths, String>, clipboard: PathBuf) -> Channels {
    let (command_tx, command_rx) = mpsc::channel();
    let (snapshot_tx, snapshot_rx) = mpsc::channel();
    let handle = std::thread::Builder::new()
        .name("relay-worker".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => {
                    let _ = snapshot_tx.send(Snapshot {
                        message: format!("Cannot start worker: {e}"),
                        error: true,
                        ..Snapshot::default()
                    });
                    return;
                }
            };
            let (events_tx, events_rx) = unbounded_channel();
            let forward = events_tx.clone();
            let check_pending = Arc::new(AtomicBool::new(false));
            let pending = check_pending.clone();
            let (interrupt, interrupted) = tokio::sync::watch::channel(());
            std::thread::Builder::new()
                .name("relay-commands".into())
                .spawn(move || {
                    while let Ok(command) = command_rx.recv() {
                        if matches!(command, Command::CheckAccounts(_))
                            && pending.swap(true, Ordering::SeqCst)
                        {
                            continue;
                        }
                        if matches!(command, Command::Stop | Command::Quit) {
                            let _ = interrupt.send(());
                        }
                        if forward.send(Event::Command(command)).is_err() {
                            return;
                        }
                    }
                    let _ = forward.send(Event::Disconnected);
                })
                .expect("spawn command thread");
            let worker = Worker::new(
                paths,
                clipboard,
                snapshot_tx,
                events_tx,
                interrupted,
                check_pending,
            );
            runtime.block_on(worker.run(events_rx));
            runtime.shutdown_timeout(Duration::from_secs(2));
        })
        .expect("spawn worker thread");
    (command_tx, snapshot_rx, handle)
}

enum Event {
    Command(Command),
    Disconnected,
    LoginFinished(Provider, Result<(), String>),
}

struct Server {
    launcher: Launcher,
    api: Api,
}

impl Snapshot {
    fn update_catalog(&mut self, catalog: Option<files::ModelCatalog>) {
        if !self.running
            || self.catalog_check.is_some_and(|started| {
                Utc::now() - started >= chrono::Duration::minutes(10)
                    || catalog
                        .as_ref()
                        .and_then(|state| state.last_run.started_at.parse::<DateTime<Utc>>().ok())
                        .is_some_and(|at| at >= started)
            })
        {
            self.catalog_check = None;
        }
        self.model_catalog = catalog;
    }
}

struct Worker {
    check_pending: Arc<AtomicBool>,
    paths: Result<Paths, String>,
    clipboard: PathBuf,
    catalog: Catalog,
    out: mpsc::Sender<Snapshot>,
    events: UnboundedSender<Event>,
    interrupted: tokio::sync::watch::Receiver<()>,
    snapshot: Snapshot,
    server: Option<Server>,
    login: Option<TaskHandle<()>>,
    rejected: bool,
    connected: bool,
}

impl Worker {
    fn new(
        paths: Result<Paths, String>,
        clipboard: PathBuf,
        out: mpsc::Sender<Snapshot>,
        events: UnboundedSender<Event>,
        interrupted: tokio::sync::watch::Receiver<()>,
        check_pending: Arc<AtomicBool>,
    ) -> Worker {
        let prefs = paths
            .as_ref()
            .ok()
            .and_then(|p| files::settings(p).ok())
            .unwrap_or_default();
        let snapshot = Snapshot {
            port: paths.as_ref().map_or(PORT, |p| p.port),
            automatic: prefs.automatic,
            theme: prefs.theme,
            quota_history: paths.as_ref().map(files::load_history).unwrap_or_default(),
            message: "Stopped".into(),
            ..Snapshot::default()
        };
        Worker {
            check_pending,
            paths,
            clipboard,
            catalog: Catalog::default(),
            out,
            events,
            interrupted,
            snapshot,
            server: None,
            login: None,
            rejected: false,
            connected: true,
        }
    }

    fn emit(&mut self) {
        self.snapshot
            .update_catalog(self.paths.as_ref().ok().and_then(files::model_catalog));
        if self.out.send(self.snapshot.clone()).is_err() {
            self.connected = false;
        }
    }

    fn record_history(&mut self) {
        if self
            .snapshot
            .quota_history
            .record_accounts(&self.snapshot.accounts, Utc::now())
            && let Ok(paths) = &self.paths
        {
            let _ = files::save_history(paths, &self.snapshot.quota_history);
        }
    }

    fn report(&mut self, message: impl Into<String>, error: bool) {
        self.snapshot.message = message.into();
        self.snapshot.error = error;
        self.snapshot.busy = false;
        self.emit();
    }

    fn busy(&mut self, message: &str) {
        self.snapshot.busy = true;
        self.snapshot.message = message.into();
        self.snapshot.error = false;
        self.emit();
    }

    async fn run(mut self, mut events: UnboundedReceiver<Event>) {
        if let Ok(paths) = self.paths()
            && let Ok(output) = tokio::process::Command::new(&paths.launcher)
                .arg("-version")
                .output()
                .await
            && let Ok(v) = serde_json::from_slice::<Value>(&output.stdout)
        {
            self.snapshot.sdk_version = v["sdk_version"].as_str().unwrap_or("unknown").into();
        }
        self.load_config();
        self.emit();
        let mut cycle = interval_at(tokio::time::Instant::now() + CYCLE, CYCLE);
        cycle.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut activity = interval_at(
            tokio::time::Instant::now() + Duration::from_secs(5),
            Duration::from_secs(5),
        );
        activity.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut restart = None;
        while self.connected {
            tokio::select! {
                event = events.recv() => match event {
                    None | Some(Event::Disconnected) | Some(Event::Command(Command::Quit)) => break,
                    Some(Event::Command(command)) => {
                        if matches!(command,Command::Stop|Command::Start) {restart=None;}
                        self.handle(command).await;
                    },
                    Some(Event::LoginFinished(provider, result)) => self.login_finished(provider, result).await,
                },
                status = wait_child(&mut self.server) => {
                    self.child_exited(status);
                    restart=Some(tokio::time::Instant::now()+Duration::from_secs(5));
                },
                _ = tokio::time::sleep_until(restart.unwrap_or_else(tokio::time::Instant::now)), if restart.is_some() => {
                    restart=None;
                    self.start().await;
                },
                _ = activity.tick(), if self.server.is_some() => self.poll_activity().await,
                _ = cycle.tick() => {
                    if self.server.is_some() {
                        self.refresh(self.snapshot.automatic).await;
                    }
                }
            }
        }
        self.shutdown().await;
        self.snapshot.message = "Stopped".into();
        self.snapshot.error = false;
        self.emit();
    }

    async fn handle(&mut self, command: Command) {
        match command {
            Command::OpenUsage { index, identity } => self.open_usage(index, identity).await,
            Command::CheckVersion => self.check_version().await,
            Command::CheckCatalog => {
                let Ok(api) = self.api() else {
                    return self.report("Proxy unavailable", true);
                };
                self.busy("Checking the model catalog…");
                self.interrupted.borrow_and_update();
                tokio::select! {
                    _ = self.interrupted.changed() => self.report("", false),
                    result = api.check_catalog() => match result {
                        Ok(started) => {
                            self.snapshot.catalog_check = Some(started);
                            self.report("", false);
                        }
                        Err(e) => self.report(format!("Catalog check failed. {e}"), true),
                    }
                }
            }
            Command::ClearLocal { index, identity } => self.clear_local(index, identity).await,
            Command::Theme(theme) => match self
                .paths()
                .and_then(|p| files::update_settings(&p, |s| s.theme = theme))
            {
                Ok(()) => {
                    self.snapshot.theme = theme;
                    self.report("Appearance saved", false)
                }
                Err(e) => self.report(format!("Cannot save appearance. {e}"), true),
            },
            Command::CheckAccounts(only) => {
                self.check_accounts(only).await;
                self.check_pending.store(false, Ordering::SeqCst);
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
                    return self.report("Account changed. Refresh and try again.", true);
                }
                self.account_action(json!({"auth_index":index,"identity":identity,"action":"models","models":models,"enabled":enabled})).await
            }
            Command::AccountAction {
                index,
                identity,
                action,
                value,
            } => {
                self.account_action(
                    json!({"auth_index":index,"identity":identity,"action":action,
                    "label":value,"confirm":value,"disabled":value=="true"}),
                )
                .await
            }
            Command::Redeem {
                index,
                identity,
                credit,
            } => self.redeem_credit(index, identity, credit).await,
            Command::Start => self.start().await,
            Command::Stop => {
                self.interrupted.borrow_and_update();
                self.busy("Stopping");
                self.shutdown().await;
                self.report("Stopped", false);
            }
            Command::Refresh => {
                self.busy("Refreshing");
                self.refresh(self.snapshot.automatic).await;
            }
            Command::Login(provider) => self.login(provider).await,
            Command::SetPriority(name, priority) => self.set_priority(name, priority).await,
            Command::Automatic(on) => self.set_automatic(on).await,
            Command::CopyClientKey => self.copy_client_key().await,
            Command::CopyApiKey(id) => self.copy_api_key(&id).await,
            Command::Edit {
                request,
                revision,
                edit,
            } => self.edit(request, revision, &edit),
            Command::Quit => {}
        }
    }

    fn paths(&self) -> Result<Paths, String> {
        self.paths.clone()
    }

    async fn start(&mut self) {
        if self.server.is_some() {
            return self.report("Already running", false);
        }
        self.load_config();
        self.busy("Starting");
        match self.launch().await {
            Ok(server) => {
                self.server = Some(server);
                self.rejected = false;
                self.snapshot.running = true;
                self.refresh(self.snapshot.automatic).await;
            }
            Err(reason) => self.report(reason, true),
        }
    }

    async fn launch(&self) -> Result<Server, String> {
        let paths = self.paths()?;
        files::launcher_ready(&paths.launcher)?;
        let secrets = files::prepare(&paths)?;
        let api = Api::new(paths.port, secrets.client_key, secrets.management_key)?;
        let launcher = child::start(&paths, &api).await?;
        Ok(Server { launcher, api })
    }

    async fn shutdown(&mut self) {
        if let Some(login) = self.login.take() {
            login.abort();
        }
        if let Some(mut server) = self.server.take() {
            child::stop(&mut server.launcher).await;
        }
        self.snapshot.running = false;
        self.snapshot.accounts.clear();
        self.snapshot.activity = Activity::default();
        self.snapshot.activity_error = None;
        self.snapshot.checks.clear();
        self.snapshot.credits.clear();
    }

    fn child_exited(&mut self, status: Option<std::process::ExitStatus>) {
        let detail = self
            .server
            .as_ref()
            .map(|s| s.launcher.last_error())
            .unwrap_or_default();
        if let Some(login) = self.login.take() {
            login.abort();
        }
        self.server = None;
        self.snapshot.running = false;
        self.snapshot.accounts.clear();
        self.snapshot.activity = Activity::default();
        self.snapshot.activity_error = None;
        self.snapshot.checks.clear();
        self.snapshot.credits.clear();
        let status = status
            .map(|s| s.to_string())
            .unwrap_or_else(|| "unknown status".into());
        let message = if detail.is_empty() {
            format!("Launcher stopped ({status})")
        } else {
            format!("Launcher stopped ({status}): {detail}")
        };
        self.report(message, true);
    }

    fn api(&mut self) -> Result<Api, String> {
        let server = self.server.as_mut().ok_or("Relay is not running")?;
        if !matches!(server.launcher.child.try_wait(), Ok(None)) {
            return Err("Launcher is not running".into());
        }
        if self.rejected {
            return Err("Management key was rejected; stop and start Relay".into());
        }
        Ok(server.api.clone())
    }

    fn api_failed(&mut self, context: &str, error: ApiError) -> String {
        if matches!(error, ApiError::Rejected(_)) {
            self.rejected = true;
        }
        format!("{context}: {error}")
    }

    async fn refresh(&mut self, rebalance: bool) {
        self.load_config();
        let api = match self.api() {
            Ok(api) => api,
            Err(reason) => return self.report(reason, true),
        };
        match self.collect(&api, rebalance).await {
            Ok((notes, error)) => self.report(notes, error),
            Err(reason) => self.report(reason, true),
        }
    }

    async fn collect(&mut self, api: &Api, rebalance: bool) -> Result<(String, bool), String> {
        let mut files = api
            .auth_files()
            .await
            .map_err(|e| self.api_failed("Accounts", e))?;
        let now = Utc::now();
        let mut usage: HashMap<String, Probe> = HashMap::new();
        let mut extra_windows = HashMap::new();
        let mut credits = HashMap::new();
        for account in files.iter().filter(|f| !f.disabled) {
            let Some(provider) = Provider::parse(&account.provider) else {
                continue;
            };
            let Some(status) = self
                .wait_for_check(probe(api, provider, account, &mut credits))
                .await
            else {
                return Ok(("Stopping".into(), false));
            };
            match status {
                Err(code) => return Err(self.api_failed("Usage", ApiError::Rejected(code))),
                Ok((result, extra)) => {
                    usage.insert(account.name.clone(), result);
                    extra_windows.insert(account.name.clone(), extra);
                }
            }
        }
        let mut notes = Vec::new();
        let mut error = false;
        if let Err(e) = api.models().await {
            notes.push(self.api_failed("Client model list", e));
            error = true;
        }
        if rebalance {
            let mut patched = false;
            for provider in Provider::ALL {
                let (changed, targets) = match priority::plan(provider, &files, &usage) {
                    Plan::Skip => continue,
                    Plan::Incomplete(account) => {
                        notes.push(format!(
                            "Kept {} order: no usage for {account}",
                            provider.name()
                        ));
                        continue;
                    }
                    Plan::Apply { changed, targets } if !changed.is_empty() => (changed, targets),
                    Plan::Apply { .. } => continue,
                };
                patched = true;
                match priority::apply_priorities(api, &changed, &targets).await {
                    Ok(()) => notes.push(format!("Reordered {} accounts", provider.name())),
                    Err(failure) => {
                        error = true;
                        notes.push(match failure {
                            ApplyError::Rejected(code) => {
                                self.api_failed("Priorities", ApiError::Rejected(code))
                            }
                            ApplyError::RolledBack(e) => format!(
                                "{} priority update failed ({e}); restored",
                                provider.name()
                            ),
                            ApplyError::RollbackFailed(e, names) => {
                                format!(
                                    "{} priority update failed ({e}); not restored: {}",
                                    provider.name(),
                                    names.join(", ")
                                )
                            }
                        });
                        if self.rejected {
                            break;
                        }
                    }
                }
            }
            if patched && !self.rejected {
                files = api
                    .auth_files()
                    .await
                    .map_err(|e| self.api_failed("Accounts", e))?;
            }
        }
        let unavailable = usage.values().filter(|u| u.is_err()).count();
        if unavailable > 0 && !rebalance {
            notes.push(format!("Usage unavailable for {unavailable} account(s)"));
        }
        self.snapshot.credits = credits;
        self.snapshot.accounts = files
            .iter()
            .map(|f| {
                let mut a = Account::view(f, usage.get(&f.name), now);
                if let Some(quota) = extra_windows.remove(&f.name).flatten() {
                    a.identity = quota.identity;
                    a.additional = quota.windows;
                    a.checked_at = Some(quota.at);
                }
                a
            })
            .collect();
        self.record_history();
        self.poll_activity().await;
        if notes.is_empty() {
            notes.push("Running".into());
        }
        Ok((notes.join(". "), error))
    }

    async fn set_priority(&mut self, name: String, value: i32) {
        let api = match self.api() {
            Ok(api) => api,
            Err(reason) => return self.report(reason, true),
        };
        if !self.snapshot.accounts.iter().any(|a| a.name == name) {
            return self.report(format!("Unknown account {name}"), true);
        }
        self.busy("Saving priority");
        if let Err(e) = api.set_priority(&name, value).await {
            let message = self.api_failed("Priority", e);
            return self.report(message, true);
        }
        match api.auth_files().await {
            Ok(files) => {
                for account in &mut self.snapshot.accounts {
                    if let Some(file) = files.iter().find(|f| f.name == account.name) {
                        account.priority = file.priority;
                    }
                }
                let note = if self.snapshot.automatic {
                    "Priority saved; automatic mode may reorder it"
                } else {
                    "Priority saved"
                };
                self.report(note, false);
            }
            Err(e) => {
                let message = self.api_failed("Accounts", e);
                self.report(message, true);
            }
        }
    }

    async fn set_automatic(&mut self, on: bool) {
        let saved = self
            .paths()
            .and_then(|paths| files::update_settings(&paths, |s| s.automatic = on));
        if let Err(reason) = saved {
            return self.report(format!("Cannot save setting: {reason}"), true);
        }
        self.snapshot.automatic = on;
        if on && self.server.is_some() {
            self.busy("Reordering accounts");
            self.refresh(true).await;
        } else {
            self.report(
                if on {
                    "Automatic priority on"
                } else {
                    "Automatic priority off"
                },
                false,
            );
        }
    }

    fn current_config(&self) -> Result<Value, String> {
        let paths = self.paths()?;
        match files::read_raw(&paths)? {
            Some(raw) => {
                files::check(&paths, &raw)?;
                serde_json::from_slice(&raw).map_err(|_| "Invalid Relay configuration".into())
            }
            None => Ok(json!({})),
        }
    }

    fn load_config(&mut self) {
        let loaded = self
            .current_config()
            .and_then(|doc| self.catalog.load(&doc));
        self.snapshot.config_error = match loaded {
            Ok(()) => None,
            Err(reason) => {
                self.catalog.clear();
                Some(format!("Cannot read provider settings: {reason}"))
            }
        };
        self.snapshot.providers = self.catalog.providers();
        self.snapshot.revision = self.catalog.revision();
    }

    fn edit(&mut self, request: u64, revision: u64, edit: &Edit) {
        let result = self.save(revision, edit);
        self.load_config();
        let (message, error) = match &result {
            Ok(summary) => (summary.clone(), false),
            Err(reason) => (reason.clone(), true),
        };
        self.snapshot.edited = Some(Edited {
            request,
            result: result.map(drop),
        });
        self.report(message, error);
    }

    fn save(&mut self, revision: u64, edit: &Edit) -> Result<String, String> {
        if self.server.is_some() {
            return Err(STOP_TO_SAVE.into());
        }
        let paths = self.paths()?;
        if child::port_in_use(paths.port) {
            return Err(format!(
                "Port {} is in use by another Relay or proxy. Quit it before saving changes.",
                paths.port
            ));
        }
        let lock = files::lock_for_write(&paths)?;
        if files::read_raw(&paths)?.is_none() {
            files::prepare(&paths)?;
        }
        let doc = self.current_config()?;
        if !self.catalog.is_current(&doc, revision) {
            return Err(STALE.into());
        }
        let (next, summary) = edit::apply(&self.catalog, &doc, edit)?;
        let raw = serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?;
        files::check(&paths, &raw)?;
        files::replace_config(&lock, &paths, &raw)?;
        Ok(summary)
    }

    async fn copy_api_key(&mut self, id: &str) {
        let current = match self.current_config() {
            Ok(current) => current,
            Err(reason) => return self.report(format!("Cannot read API keys: {reason}"), true),
        };
        let secret = match self.catalog.select_key(id, &current) {
            Ok(secret) => secret,
            Err(Rejected::Unknown) => {
                return self.report("Unknown API key; refresh and try again", true);
            }
            Err(Rejected::Stale) => {
                self.load_config();
                return self.report("API keys changed; list updated, copy again", true);
            }
        };
        let kind = self
            .catalog
            .key(id)
            .map_or("API", |(slot, _)| slot.group.kind.title());
        let copied = format!("Copied {kind} key {}", secret.masked());
        match pbcopy(&self.clipboard, secret.expose()).await {
            Ok(()) => self.report(copied, false),
            Err(reason) => self.report(reason, true),
        }
    }

    async fn copy_client_key(&mut self) {
        let clipboard = self.clipboard.clone();
        let result = async {
            let paths = self.paths()?;
            let secrets = files::prepare(&paths)?;
            pbcopy(&clipboard, &secrets.client_key).await
        };
        match result.await {
            Ok(()) => self.report("Client key copied", false),
            Err(reason) => self.report(reason, true),
        }
    }

    async fn login(&mut self, provider: Provider) {
        let api = match self.api() {
            Ok(api) => api,
            Err(reason) => return self.report(reason, true),
        };
        self.busy("Opening sign-in");
        let (url, state) = match api.login_url(login::endpoint(provider)).await {
            Ok(pair) => pair,
            Err(e) => {
                let message = self.api_failed("Sign-in", e);
                return self.report(message, true);
            }
        };
        if !login::trusted_url(provider, &url) || !login::valid_state(&state) {
            return self.report("Sign-in returned an untrusted address", true);
        }
        if let Err(reason) = login::open(&url).await {
            return self.report(reason, true);
        }
        if let Some(previous) = self.login.take() {
            previous.abort();
        }
        let events = self.events.clone();
        self.login = Some(tokio::spawn(async move {
            let result = login::wait(api, state).await;
            let _ = events.send(Event::LoginFinished(provider, result));
        }));
        self.report(
            format!("Finish {} sign-in in your browser", provider.name()),
            false,
        );
    }

    async fn login_finished(&mut self, provider: Provider, result: Result<(), String>) {
        self.login = None;
        match result {
            Ok(()) => {
                self.busy("Loading accounts");
                self.refresh(self.snapshot.automatic).await;
                if !self.snapshot.error {
                    self.report(format!("{} account added", provider.name()), false);
                }
            }
            Err(reason) => self.report(
                format!("{} sign-in failed: {reason}", provider.name()),
                true,
            ),
        }
    }
}

async fn wait_child(server: &mut Option<Server>) -> Option<std::process::ExitStatus> {
    match server {
        Some(server) => server.launcher.child.wait().await.ok(),
        None => std::future::pending().await,
    }
}

struct CheckedQuota {
    identity: String,
    windows: priority::AdditionalWindows,
    at: DateTime<Utc>,
}

async fn probe(
    api: &Api,
    provider: Provider,
    account: &AuthFile,
    credits: &mut HashMap<String, Credits>,
) -> Result<(Probe, Option<CheckedQuota>), u16> {
    let Some(index) = account.auth_index.as_deref() else {
        return Ok((Err(ProbeError::NoAuthIndex), None));
    };
    let reply = match api
        .relay_post("/relay/probe", json!({"auth_index": index}))
        .await
    {
        Err(ApiError::Rejected(code)) => return Err(code),
        Err(ApiError::BadJson) => return Ok((Err(ProbeError::Unrecognized), None)),
        Err(_) => return Ok((Err(ProbeError::Unreachable), None)),
        Ok(reply) => reply,
    };
    if reply["reason"].as_str() == Some("no_usage_access") {
        return Ok((Err(ProbeError::NoUsageAccess), None));
    }
    let code = reply["status_code"].as_i64().unwrap_or(0);
    if code != 200 {
        return Ok((Err(ProbeError::Status(code)), None));
    }
    if let Ok(value) = serde_json::from_value(reply["resets"].clone()) {
        credits.insert(index.to_owned(), value);
    }
    let now = Utc::now();
    Ok((
        provider
            .weekly(&reply["body"], now)
            .map_err(|_| ProbeError::Unrecognized),
        reply["identity"].as_str().map(|id| CheckedQuota {
            identity: id.to_owned(),
            windows: provider.additional_windows(&reply["body"], now),
            at: now,
        }),
    ))
}

async fn pbcopy(program: &std::path::Path, text: &str) -> Result<(), String> {
    let program = program.to_path_buf();
    let text = text.to_string();
    let copy = tokio::task::spawn_blocking(move || {
        let mut child = std::process::Command::new(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("pbcopy: {e}"))?;
        let written = child
            .stdin
            .take()
            .ok_or("pbcopy: no stdin".to_string())
            .and_then(|mut stdin| {
                std::io::Write::write_all(&mut stdin, text.as_bytes())
                    .map_err(|e| format!("pbcopy: {e}"))
            });
        let status = child.wait().map_err(|e| format!("pbcopy: {e}"))?;
        written?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("pbcopy failed ({status})"))
        }
    });
    match timeout(Duration::from_secs(5), copy).await {
        Ok(Ok(result)) => result,
        _ => Err("pbcopy did not finish".into()),
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    use super::*;

    #[test]
    fn catalog_check_waits_for_requested_run() {
        let mut snapshot = Snapshot {
            running: true,
            catalog_check: Some(Utc::now()),
            ..Default::default()
        };
        let state = |at: &str| {
            serde_json::from_value(json!({
                "version": 2,
                "last_run": {"started_at": at, "finished_at": at, "outcome": "applied"},
                "held": {}
            }))
            .unwrap()
        };
        let started = snapshot.catalog_check.unwrap();
        snapshot.update_catalog(Some(state(
            &(started - chrono::Duration::seconds(1)).to_rfc3339(),
        )));
        assert!(snapshot.catalog_check.is_some());
        assert!(!snapshot.busy);
        snapshot.update_catalog(Some(state(&started.to_rfc3339())));
        assert!(snapshot.catalog_check.is_none());
    }

    #[test]
    fn catalog_check_times_out_if_state_never_updates() {
        let mut snapshot = Snapshot {
            running: true,
            catalog_check: Some(Utc::now() - chrono::Duration::minutes(11)),
            ..Default::default()
        };
        snapshot.update_catalog(None);
        assert!(snapshot.catalog_check.is_none());
    }

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    fn temp_root(tag: &str) -> PathBuf {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).unwrap();
        let root = std::env::temp_dir().join(format!("relay-{tag}-{}", u64::from_ne_bytes(bytes)));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn temp_paths(root: &std::path::Path, launcher: PathBuf) -> Paths {
        Paths {
            data: root.join("Relay"),
            launcher,
            port: free_port(),
        }
    }

    fn until(
        snapshots: &mpsc::Receiver<Snapshot>,
        what: &str,
        done: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let snapshot = snapshots
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no snapshot for {what}"));
            if done(&snapshot) {
                return snapshot;
            }
        }
    }

    fn settled(snapshots: &mpsc::Receiver<Snapshot>, what: &str) -> Snapshot {
        until(snapshots, what, |s| !s.busy)
    }

    const CLIENT: &str = "client-fixture-0000000000000000";
    const MANAGEMENT: &str = "management-fixture-000000000000";
    const CLAUDE_A: &str = "sk-ant-fixture-aaaa-1111";
    const CLAUDE_B: &str = "sk-ant-fixture-bbbb-2222";
    const OPENAI: &str = "sk-openai-fixture-cccc-3333";
    const REPLACED: &str = "sk-ant-fixture-dddd-4444";
    const TYPED: &str = "sk-typed-fixture-eeee-5555";
    const ACCOUNT: &str = r#"{"type":"claude","refresh_token":"oauth-fixture-ffff-6666"}"#;

    fn write_config(paths: &Paths, claude_b: &str) {
        let secrets = files::Secrets {
            client_key: CLIENT.into(),
            management_key: MANAGEMENT.into(),
        };
        let mut doc = files::config_document(paths, &secrets);
        doc["api-keys"] = json!({
            "claude": [{"keys": [{"api-key": CLAUDE_A}, {"api-key": claude_b}]}],
            "openai-compatibility": [{"name": "local", "disabled": true, "keys": [{"api-key": OPENAI}]}],
        });
        let path = paths.config();
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, doc.to_string()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn fixture(tag: &str) -> (PathBuf, Paths) {
        let root = temp_root(tag);
        let paths = temp_paths(&root, root.join("cpa-launcher"));
        std::fs::create_dir_all(paths.auth()).unwrap();
        std::fs::set_permissions(&paths.data, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(paths.auth(), std::fs::Permissions::from_mode(0o700)).unwrap();
        write_config(&paths, CLAUDE_B);
        let account = paths.auth().join("claude-a.json");
        std::fs::write(&account, ACCOUNT).unwrap();
        std::fs::set_permissions(&account, std::fs::Permissions::from_mode(0o600)).unwrap();
        (root, paths)
    }

    fn fake_clipboard(root: &std::path::Path) -> (PathBuf, PathBuf) {
        let script = root.join("clipboard.sh");
        let out = root.join("clipboard.out");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n[ $# -eq 0 ] || exit 3\ncat > '{}'\n",
                out.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        (script, out)
    }

    fn assert_no_secrets(text: &str) {
        for secret in [
            CLIENT,
            MANAGEMENT,
            CLAUDE_A,
            CLAUDE_B,
            OPENAI,
            REPLACED,
            TYPED,
            "oauth-fixture",
        ] {
            assert!(!text.contains(secret), "secret leaked: {text}");
        }
    }

    fn config(paths: &Paths) -> Value {
        serde_json::from_slice(&std::fs::read(paths.config()).unwrap()).unwrap()
    }

    fn edit(snapshot: &Snapshot, request: u64, edit: Edit) -> Command {
        Command::Edit {
            request,
            revision: snapshot.revision,
            edit,
        }
    }

    fn add_gateway(name: &str) -> Edit {
        Edit::SaveGroup {
            group: None,
            draft: GroupDraft {
                kind: Kind::OpenAiCompatible,
                name: name.into(),
                base_url: "http://127.0.0.1:9/v1".into(),
                keys: vec![KeyDraft::New(Secret::new(TYPED))],
            },
        }
    }

    #[test]
    fn missing_launcher_reports_error_without_creating_data() {
        let root = temp_root("missing");
        let paths = temp_paths(&root, root.join("cpa-launcher"));
        let (commands, snapshots, handle) =
            spawn_with(Ok(paths.clone()), root.join("no-clipboard"));
        let first = snapshots.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!first.running && first.automatic && !first.busy && !first.demo);
        commands.send(Command::Start).unwrap();
        let failed = settled(&snapshots, "start");
        assert!(failed.error && !failed.running, "{failed:?}");
        assert!(!paths.data.exists());
        commands.send(Command::Login(Provider::Codex)).unwrap();
        assert!(settled(&snapshots, "login").error);
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn api_keys_list_masked_and_copy_by_opaque_id() {
        let (root, paths) = fixture("api-keys");
        let (clipboard, copied) = fake_clipboard(&root);
        let (commands, snapshots, handle) = spawn_with(Ok(paths.clone()), clipboard);

        let first = snapshots.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_no_secrets(&format!("{first:?}"));
        assert_eq!(first.config_error, None);
        let listed: Vec<(&str, Kind, bool, Vec<&str>)> = first
            .providers
            .iter()
            .map(|g| {
                (
                    g.name.as_str(),
                    g.kind,
                    g.enabled(),
                    g.keys.iter().map(|k| k.masked.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                (
                    "Claude group 1",
                    Kind::Claude,
                    true,
                    vec!["••••1111", "••••2222"]
                ),
                ("local", Kind::OpenAiCompatible, false, vec!["••••3333"]),
            ]
        );
        assert!(!copied.exists());

        let disabled = first.providers[1].keys[0].id.clone();
        let command = Command::CopyApiKey(disabled.clone());
        assert_no_secrets(&format!("{command:?}"));
        commands.send(command).unwrap();
        let done = settled(&snapshots, "copy disabled");
        assert!(!done.error, "{done:?}");
        assert_eq!(done.message, "Copied OpenAI-compatible key ••••3333");
        assert_no_secrets(&format!("{done:?}"));
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), OPENAI);

        commands
            .send(Command::CopyApiKey(first.providers[0].keys[0].id.clone()))
            .unwrap();
        assert!(!settled(&snapshots, "copy first").error);
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), CLAUDE_A);

        commands.send(Command::CopyApiKey("forged".into())).unwrap();
        let unknown = settled(&snapshots, "unknown");
        assert!(unknown.error && unknown.message.contains("Unknown API key"));
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), CLAUDE_A);

        write_config(&paths, REPLACED);
        let stale_id = first.providers[0].keys[1].id.clone();
        commands
            .send(Command::CopyApiKey(stale_id.clone()))
            .unwrap();
        let stale = settled(&snapshots, "stale");
        assert!(
            stale.error && stale.message.contains("changed"),
            "{stale:?}"
        );
        assert_no_secrets(&format!("{stale:?}"));
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), CLAUDE_A);
        assert_eq!(stale.providers[0].keys[1].masked, "••••4444");
        assert_ne!(stale.providers[0].keys[1].id, stale_id);
        assert_eq!(stale.providers[0].keys[0].id, first.providers[0].keys[0].id);

        commands
            .send(Command::CopyApiKey(stale.providers[0].keys[1].id.clone()))
            .unwrap();
        assert!(!settled(&snapshots, "copy replaced").error);
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), REPLACED);

        std::fs::write(paths.config(), "{}").unwrap();
        commands
            .send(Command::CopyApiKey(stale.providers[0].keys[0].id.clone()))
            .unwrap();
        let invalid = settled(&snapshots, "invalid config");
        assert!(invalid.error, "{invalid:?}");
        assert_no_secrets(&format!("{invalid:?}"));
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), REPLACED);

        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_config_lists_no_api_keys() {
        let (root, paths) = fixture("api-keys-invalid");
        std::fs::set_permissions(paths.config(), std::fs::Permissions::from_mode(0o644)).unwrap();
        let (commands, snapshots, handle) = spawn_with(Ok(paths), root.join("no-clipboard"));
        let first = snapshots.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(first.providers.is_empty());
        assert!(first.config_error.is_some());
        assert_no_secrets(&format!("{first:?}"));
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_enable_rejects_an_externally_changed_rule() {
        let (root, paths) = fixture("legacy");
        let mut doc = config(&paths);
        doc["api-keys"]["claude"][0]["keys"] =
            json!([{"api-key":CLAUDE_A,"excluded-models":["*"]}]);
        std::fs::write(paths.config(), doc.to_string()).unwrap();
        let (commands, snapshots, handle) =
            spawn_with(Ok(paths.clone()), root.join("no-clipboard"));
        let first = settled(&snapshots, "initial");
        assert!(!first.providers[0].enabled());
        let enable = |s: &Snapshot| Edit::EnableExcluded {
            group: s.providers[0].id.clone(),
        };
        doc["api-keys"]["claude"][0]["keys"][0]["excluded-models"] = json!(["*", "private"]);
        std::fs::write(paths.config(), doc.to_string()).unwrap();
        commands.send(edit(&first, 1, enable(&first))).unwrap();
        let stale = settled(&snapshots, "stale enable");
        assert_eq!(stale.message, STALE);
        assert_eq!(config(&paths), doc);
        commands.send(edit(&stale, 2, enable(&stale))).unwrap();
        assert!(settled(&snapshots, "enable").providers[0].enabled());
        doc["api-keys"]["claude"][0]["keys"][0]["excluded-models"] = json!(["private"]);
        assert_eq!(config(&paths), doc);
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn edits_write_privately_keep_credentials_and_reject_stale_revisions() {
        let (root, paths) = fixture("edits");
        let account = std::fs::read(paths.auth().join("claude-a.json")).unwrap();
        let (commands, snapshots, handle) =
            spawn_with(Ok(paths.clone()), root.join("no-clipboard"));
        let first = settled(&snapshots, "initial");

        commands
            .send(edit(&first, 7, add_gateway("Gateway")))
            .unwrap();
        let added = settled(&snapshots, "add");
        assert_eq!(
            added.edited,
            Some(Edited {
                request: 7,
                result: Ok(())
            }),
            "{added:?}"
        );
        assert_no_secrets(&format!("{added:?}"));
        assert_ne!(added.revision, first.revision);
        assert_eq!(added.providers.len(), 3);
        let doc = config(&paths);
        assert_eq!(doc["access"]["api-keys"], json!([CLIENT]));
        assert_eq!(doc["management"]["secret-key"], MANAGEMENT);
        assert_eq!(
            doc["api-keys"]["claude"][0]["keys"],
            json!([{"api-key": CLAUDE_A}, {"api-key": CLAUDE_B}])
        );
        assert_eq!(
            doc["api-keys"]["openai-compatibility"][1],
            json!({"name": "Gateway", "base-url": "http://127.0.0.1:9/v1", "keys": [{"api-key": TYPED}]})
        );
        assert_eq!(
            std::fs::metadata(paths.config()).unwrap().mode() & 0o777,
            0o600
        );

        let claude = added.providers[0].id.clone();
        commands
            .send(edit(
                &added,
                8,
                Edit::SetEnabled {
                    group: claude.clone(),
                    enabled: false,
                },
            ))
            .unwrap();
        let parked = settled(&snapshots, "disable claude");
        assert!(!parked.error, "{parked:?}");
        let doc = config(&paths);
        assert!(doc["api-keys"].get("claude").is_none());
        assert_eq!(
            doc[providers::PARKED]["claude"][0]["keys"][0]["api-key"],
            CLAUDE_A
        );

        let before = std::fs::read(paths.config()).unwrap();
        commands
            .send(edit(
                &first,
                9,
                Edit::Delete {
                    group: claude,
                    confirm: "Claude group 1".into(),
                },
            ))
            .unwrap();
        let stale = settled(&snapshots, "stale revision");
        assert_eq!(stale.message, STALE);
        assert_eq!(stale.edited.as_ref().map(|e| e.request), Some(9));
        assert_eq!(std::fs::read(paths.config()).unwrap(), before);

        write_config(&paths, REPLACED);
        let external = std::fs::read(paths.config()).unwrap();
        commands
            .send(edit(&parked, 10, add_gateway("Other")))
            .unwrap();
        let changed = settled(&snapshots, "changed on disk");
        assert_eq!(changed.message, STALE);
        assert_eq!(std::fs::read(paths.config()).unwrap(), external);
        assert_eq!(changed.providers[0].keys[1].masked, "••••4444");

        commands
            .send(edit(&changed, 11, add_gateway("local")))
            .unwrap();
        let duplicate = settled(&snapshots, "duplicate name");
        assert!(duplicate.error && duplicate.message.contains("named local"));
        assert_eq!(std::fs::read(paths.config()).unwrap(), external);

        assert_eq!(
            std::fs::read(paths.auth().join("claude-a.json")).unwrap(),
            account
        );
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saves_wait_for_other_instances_and_create_missing_config() {
        let (root, paths) = fixture("guards");
        let (commands, snapshots, handle) =
            spawn_with(Ok(paths.clone()), root.join("no-clipboard"));
        let first = settled(&snapshots, "initial");
        let before = std::fs::read(paths.config()).unwrap();

        let squatter = TcpListener::bind(("127.0.0.1", paths.port)).unwrap();
        commands
            .send(edit(&first, 1, add_gateway("Gateway")))
            .unwrap();
        let busy_port = settled(&snapshots, "port in use");
        assert!(
            busy_port.error && busy_port.message.contains("in use"),
            "{busy_port:?}"
        );
        drop(squatter);

        let held = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(paths.auth())
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        commands
            .send(edit(&first, 2, add_gateway("Gateway")))
            .unwrap();
        let locked = settled(&snapshots, "accounts locked");
        assert!(
            locked.error && locked.message.contains("Another Relay"),
            "Expected the account lock to block writes, got {}",
            locked.message
        );
        assert_eq!(std::fs::read(paths.config()).unwrap(), before);
        drop(held);

        std::fs::remove_file(paths.config()).unwrap();
        commands.send(Command::Refresh).unwrap();
        let empty = settled(&snapshots, "no config");
        assert!(empty.providers.is_empty() && empty.config_error.is_none());
        commands
            .send(edit(&empty, 3, add_gateway("Gateway")))
            .unwrap();
        let created = settled(&snapshots, "created");
        assert!(!created.error, "{created:?}");
        let doc = config(&paths);
        assert_eq!(
            doc["api-keys"]["openai-compatibility"][0]["name"],
            "Gateway"
        );
        assert_eq!(doc["access"]["api-keys"][0].as_str().unwrap().len(), 64);
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    fn published(paths: &Paths) -> Vec<String> {
        let secrets = files::prepare(paths).unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                Api::new(paths.port, secrets.client_key, secrets.management_key)
                    .unwrap()
                    .models()
                    .await
                    .unwrap()
            })
    }

    fn real_launcher() -> PathBuf {
        PathBuf::from(std::env::var("RELAY_LAUNCHER").expect("RELAY_LAUNCHER"))
    }

    #[test]
    #[ignore = "needs RELAY_LAUNCHER pointing at a built cpa-launcher"]
    fn real_launcher_switches_only_one_claude_key_and_preserves_aliases() {
        let root = temp_root("key-models");
        let paths = temp_paths(&root, real_launcher());
        files::prepare(&paths).unwrap();
        let mut doc = config(&paths);
        doc["api-keys"] = json!({"claude":[{
            "name":"same","base-url":"http://127.0.0.1:9","priority":12,
            "models":[{"name":"target","alias":"a"},{"name":"target","alias":"b"},{"name":"other","alias":"keep"},{"name":"private","alias":"hide-it"}],
            "excluded-models":["hide*"],"keys":[{"api-key":CLAUDE_A,"prefix":"one","excluded-models":null},{"api-key":CLAUDE_B,"prefix":"two"}]
        },{"name":"same","base-url":"http://127.0.0.1:9","keys":[{"api-key":"example-key","prefix":"three"}]}]});
        std::fs::write(paths.config(), doc.to_string()).unwrap();
        let (commands, snapshots, handle) =
            spawn_with(Ok(paths.clone()), root.join("no-clipboard"));
        let mut state = settled(&snapshots, "initial");
        for enable in [false, true] {
            let group = &state.providers[0];
            let key = &group.keys[0];
            assert!(key.access.choices(&[]).contains(&ModelAccess {
                id: "target".into(),
                enabled: !enable
            }));
            let switch = Edit::SetModels {
                group: group.id.clone(),
                key: Some(key.id.clone()),
                models: vec!["target".into()],
                enabled: enable,
            };
            commands.send(edit(&state, 1, switch)).unwrap();
            let saved = settled(&snapshots, "save");
            assert!(!saved.error, "{}", saved.message);
            commands.send(Command::Start).unwrap();
            let live = settled(&snapshots, "start");
            assert!(live.running && !live.error, "{}", live.message);
            for (i, prefix) in ["one", "two"].iter().enumerate() {
                let index = live.key_index(&live.providers[0].keys[i].id).unwrap();
                let ids = &live.activity.identity(&index).unwrap().models;
                for alias in ["a", "b"] {
                    assert_eq!(
                        ids.contains(&format!("{prefix}/{alias}")),
                        i == 1 || enable,
                        "{ids:?}"
                    );
                }
                assert!(ids.contains(&format!("{prefix}/keep")));
                assert!(!ids.contains(&format!("{prefix}/hide-it")));
            }
            commands.send(Command::Stop).unwrap();
            state = settled(&snapshots, "stop");
            assert!(!state.known_models[&state.providers[1].keys[0].id].is_empty());
        }
        assert_eq!(config(&paths), doc);
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "needs RELAY_LAUNCHER pointing at a built cpa-launcher"]
    fn real_launcher_switches_all_sign_in_models_in_one_save() {
        let root = temp_root("bulk-models");
        let paths = temp_paths(&root, real_launcher());
        files::prepare(&paths).unwrap();
        let account = paths.auth().join("a.json");
        std::fs::write(&account, r#"{"type":"claude","prefix":"a"}"#).unwrap();
        std::fs::set_permissions(&account, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (commands, snapshots, handle) =
            spawn_with(Ok(paths.clone()), root.join("no-clipboard"));
        settled(&snapshots, "initial");
        commands.send(Command::Start).unwrap();
        let access = |s: &Snapshot| {
            let a = s.accounts.iter().find(|a| a.name == "a.json")?;
            let models = &s.bound(&a.index)?.model_access;
            (!models.is_empty()).then(|| (a.index.clone(), a.identity.clone(), models.clone()))
        };
        let live = until(&snapshots, "model access", |s| {
            !s.busy && access(s).is_some()
        });
        let (index, identity, models) = access(&live).unwrap();
        assert!(
            models.len() > 1 && models.iter().all(|m| m.enabled),
            "{models:?}"
        );
        let all: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
        for enabled in [false, true] {
            commands
                .send(Command::SetModels {
                    index: index.clone(),
                    identity: identity.clone(),
                    models: all.clone(),
                    enabled,
                })
                .unwrap();
            let saved = settled(&snapshots, "bulk switch");
            assert!(!saved.error, "{}", saved.message);
            until(&snapshots, "bulk access", |s| {
                access(s).is_some_and(|(_, _, m)| {
                    m.len() == all.len() && m.iter().all(|m| m.enabled == enabled)
                })
            });
            let disk: Value = serde_json::from_slice(&std::fs::read(&account).unwrap()).unwrap();
            let off = disk["relay_model_switches"]["off"].as_array();
            if enabled {
                assert!(
                    disk.get("relay_model_switches").is_none_or(Value::is_null),
                    "{disk}"
                );
                assert!(
                    disk.get("excluded_models")
                        .is_none_or(|v| v.is_null() || v == &json!([])),
                    "{disk}"
                );
            } else {
                assert_eq!(off.map(Vec::len), Some(all.len()), "{disk}");
            }
            assert_eq!(disk["prefix"], "a");
        }
        commands.send(Command::Stop).unwrap();
        settled(&snapshots, "stop");
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "needs RELAY_LAUNCHER pointing at a built cpa-launcher"]
    fn real_launcher_respects_a_legacy_claude_wildcard_until_explicit_enable() {
        let root = temp_root("legacy-launcher");
        let paths = temp_paths(&root, real_launcher());
        files::prepare(&paths).unwrap();
        let mut doc = config(&paths);
        doc["api-keys"] = json!({"claude":[{
            "base-url":"http://127.0.0.1:9",
            "keys":[{"api-key":CLAUDE_A,"excluded-models":["*"]}],
            "models":[{"name":"claude-x","alias":"legacy-local"}]
        }]});
        std::fs::write(paths.config(), doc.to_string()).unwrap();
        let (commands, snapshots, handle) =
            spawn_with(Ok(paths.clone()), root.join("no-clipboard"));
        let initial = settled(&snapshots, "initial");
        let enable = Edit::EnableExcluded {
            group: initial.providers[0].id.clone(),
        };
        commands.send(Command::Start).unwrap();
        let blocked = settled(&snapshots, "start");
        assert!(blocked.running && !blocked.error, "{blocked:?}");
        assert!(blocked.entries()[0].matches(crate::Filter::Disabled, &blocked, Utc::now()));
        let index = blocked.key_index(&blocked.providers[0].keys[0].id).unwrap();
        assert!(blocked.activity.identity(&index).unwrap().models.is_empty());
        assert_eq!(blocked.check_targets(None), (vec![], 1));
        commands.send(edit(&blocked, 1, enable.clone())).unwrap();
        assert_eq!(settled(&snapshots, "locked").message, STOP_TO_SAVE);
        commands.send(Command::Stop).unwrap();
        let stopped = settled(&snapshots, "stop");
        assert_eq!(config(&paths), doc);
        commands.send(edit(&stopped, 2, enable)).unwrap();
        let enabled = settled(&snapshots, "enable");
        assert!(enabled.providers[0].enabled());
        commands.send(Command::Start).unwrap();
        let restored = settled(&snapshots, "restart");
        assert!(
            published(&paths).iter().any(|m| m == "legacy-local"),
            "{restored:?}"
        );
        assert_eq!(restored.check_targets(None).0.len(), 1);
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "needs RELAY_LAUNCHER pointing at a built cpa-launcher"]
    fn real_launcher_lifecycle() {
        let root = temp_root("lifecycle");
        let paths = temp_paths(&root, real_launcher());
        let (commands, snapshots, handle) =
            spawn_with(Ok(paths.clone()), root.join("no-clipboard"));
        settled(&snapshots, "initial");

        let squatter = TcpListener::bind(("127.0.0.1", paths.port)).unwrap();
        commands.send(Command::Start).unwrap();
        let refused = settled(&snapshots, "occupied start");
        assert!(
            refused.error && !refused.running && refused.message.contains("in use"),
            "{refused:?}"
        );
        drop(squatter);
        for (name, priority) in [("fixture-a.json", 4), ("fixture-b.json", 9)] {
            let body =
                format!(r#"{{"type": "fixture", "priority": {priority}, "label": "{name}"}}"#);
            let path = paths.auth().join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        commands.send(Command::Start).unwrap();
        let running = settled(&snapshots, "start");
        assert!(running.running && !running.error, "{running:?}");
        let listed: Vec<(&str, &str, i32)> = running
            .accounts
            .iter()
            .map(|a| (a.name.as_str(), a.provider.as_str(), a.priority))
            .collect();
        assert_eq!(
            listed,
            [
                ("fixture-a.json", "fixture", 4),
                ("fixture-b.json", "fixture", 9)
            ]
        );
        assert!(
            running.accounts.iter().all(|a| a.health.usage.is_none()
                && a.health.quota == Check::Unknown(Unknown::Unsupported))
        );
        assert_eq!(
            std::fs::metadata(paths.config()).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&paths.data).unwrap().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(paths.auth()).unwrap().mode() & 0o777,
            0o700
        );

        let before = std::fs::read(paths.config()).unwrap();
        commands
            .send(edit(&running, 1, add_gateway("Gateway")))
            .unwrap();
        let live = settled(&snapshots, "live edit");
        assert_eq!(live.message, STOP_TO_SAVE);
        assert!(live.running);
        assert_eq!(std::fs::read(paths.config()).unwrap(), before);

        commands.send(Command::Refresh).unwrap();
        let refreshed = settled(&snapshots, "refresh");
        assert!(refreshed.running && !refreshed.error, "{refreshed:?}");

        let mut sign_in = refreshed.accounts[0].clone();
        for disabled in [true, false] {
            assert!(!sign_in.identity.is_empty());
            commands
                .send(Command::AccountAction {
                    index: sign_in.index.clone(),
                    identity: sign_in.identity.clone(),
                    action: "enabled".into(),
                    value: disabled.to_string(),
                })
                .unwrap();
            let switched = settled(&snapshots, "account switch");
            assert!(switched.running && !switched.error, "{switched:?}");
            sign_in = switched.accounts[0].clone();
            assert_eq!(sign_in.availability == Availability::Disabled, disabled);
            assert_eq!(std::fs::read(paths.config()).unwrap(), before);
        }

        commands
            .send(Command::SetPriority("nobody.json".into(), 3))
            .unwrap();
        assert!(settled(&snapshots, "unknown priority").error);
        commands
            .send(Command::SetPriority("fixture-a.json".into(), 12))
            .unwrap();
        let saved = settled(&snapshots, "priority");
        assert!(!saved.error, "{saved:?}");
        assert_eq!(saved.accounts[0].priority, 12);

        commands.send(Command::Automatic(false)).unwrap();
        let manual = settled(&snapshots, "automatic");
        assert!(!manual.automatic && !manual.error);
        assert!(!files::settings(&paths).unwrap().automatic);

        commands.send(Command::Start).unwrap();
        assert_eq!(
            settled(&snapshots, "second start").message,
            "Already running"
        );

        commands.send(Command::Stop).unwrap();
        let stopped = settled(&snapshots, "stop");
        assert!(!stopped.running && !stopped.error, "{stopped:?}");
        TcpListener::bind(("127.0.0.1", paths.port)).expect("port released after stop");

        commands.send(Command::Start).unwrap();
        let restarted = settled(&snapshots, "restart");
        assert!(restarted.running);
        assert_eq!(
            restarted.accounts[0].priority, 12,
            "priority persisted through the core"
        );
        drop(commands);
        let last = until(&snapshots, "disconnect", |s| !s.running);
        assert!(!last.error);
        handle.join().unwrap();
        TcpListener::bind(("127.0.0.1", paths.port)).expect("port released after disconnect");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "needs RELAY_LAUNCHER pointing at a built cpa-launcher"]
    fn real_launcher_serves_saved_models_and_rejects_live_writes() {
        let root = temp_root("models");
        let paths = temp_paths(&root, real_launcher());
        files::prepare(&paths).unwrap();
        let mut doc = config(&paths);
        doc["api-keys"] = json!({"openai-compatibility":[{
            "name":"Gateway","base-url":"http://127.0.0.1:9/v1",
            "keys":[{"api-key":OPENAI}],"models":[{"name":"llama3.1:8b","alias":"llama-local"}]
        }]});
        doc[providers::PARKED] = json!({"claude":[{
            "name":"Parked","keys":[{"api-key":CLAUDE_A}],"models":[{"name":"claude-x","alias":"parked-alias"}]
        }]});
        doc["oauth"]["model-alias"] = json!({"claude":[{"name":"claude-opus-4-5","alias":"opus"}]});
        doc["oauth"]["excluded-models"] = json!({"claude":["claude-3-*"]});
        std::fs::write(paths.config(), doc.to_string()).unwrap();
        let (commands, snapshots, handle) =
            spawn_with(Ok(paths.clone()), root.join("no-clipboard"));
        settled(&snapshots, "initial");
        let mut request = 0;
        let mut apply = |state: &Snapshot, change: Edit| {
            request += 1;
            commands.send(edit(state, request, change)).unwrap();
            let next = settled(&snapshots, "edit");
            assert_eq!(
                next.edited,
                Some(Edited {
                    request,
                    result: Ok(())
                }),
                "{next:?}"
            );
            next
        };
        let channels = commands.clone();
        channels.send(Command::Start).unwrap();
        let running = settled(&snapshots, "start");
        assert!(running.running && !running.error, "{running:?}");
        assert!(
            published(&paths).contains(&"llama-local".to_string()),
            "{running:?}"
        );
        assert!(!published(&paths).contains(&"parked-alias".to_string()));
        channels.send(Command::Stop).unwrap();
        let stopped = settled(&snapshots, "stop to toggle");
        let off = apply(
            &stopped,
            Edit::SetModels {
                key: None,
                group: stopped
                    .providers
                    .iter()
                    .find(|g| g.name == "Gateway")
                    .unwrap()
                    .id
                    .clone(),
                models: vec!["llama3.1:8b".into()],
                enabled: false,
            },
        );
        channels.send(Command::Start).unwrap();
        let hidden = settled(&snapshots, "model off");
        assert!(
            !published(&paths).contains(&"llama-local".to_string()),
            "{hidden:?}"
        );
        channels.send(Command::Stop).unwrap();
        let stopped = settled(&snapshots, "stop to undo");
        apply(
            &stopped,
            Edit::SetModels {
                key: None,
                group: off
                    .providers
                    .iter()
                    .find(|g| g.name == "Gateway")
                    .unwrap()
                    .id
                    .clone(),
                models: vec!["llama3.1:8b".into()],
                enabled: true,
            },
        );
        channels.send(Command::Start).unwrap();
        let restored = settled(&snapshots, "model restored");
        assert!(
            published(&paths).contains(&"llama-local".to_string()),
            "{restored:?}"
        );

        assert_eq!(config(&paths), doc);
        let mut raw = std::fs::read(paths.config()).unwrap();
        raw.push(b'\n');
        std::fs::write(paths.config(), raw).unwrap();
        channels.send(Command::Refresh).unwrap();
        let rejected = settled(&snapshots, "live write");
        assert!(rejected.error, "{rejected:?}");
        assert!(rejected.message.contains("rejected"), "{rejected:?}");

        channels.send(Command::Stop).unwrap();
        settled(&snapshots, "stop");
        drop(channels);
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
