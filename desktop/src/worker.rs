mod api;
mod child;
mod files;
mod login;
mod priority;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle as TaskHandle;
use tokio::time::{MissedTickBehavior, interval_at, timeout};

use api::{Api, ApiError, AuthFile};
use child::Launcher;
use files::Paths;
use priority::{ApplyError, Plan, PriorityWriter, Provider, Window};

pub const PORT: u16 = 18327;
const CYCLE: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Start,
    Stop,
    Refresh,
    Login(String),
    SetPriority(String, i32),
    Automatic(bool),
    CopyKey,
    Quit,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub port: u16,
    pub running: bool,
    pub busy: bool,
    pub automatic: bool,
    pub accounts: Vec<Account>,
    pub models: Vec<String>,
    pub message: String,
    pub error: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Account {
    pub name: String,
    pub label: String,
    pub provider: String,
    pub priority: i32,
    pub disabled: bool,
    pub used: Option<f64>,
    pub reset: Option<String>,
}

pub fn spawn() -> (
    mpsc::Sender<Command>,
    mpsc::Receiver<Snapshot>,
    JoinHandle<()>,
) {
    spawn_with(default_paths())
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

fn spawn_with(
    paths: Result<Paths, String>,
) -> (
    mpsc::Sender<Command>,
    mpsc::Receiver<Snapshot>,
    JoinHandle<()>,
) {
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
            let (interrupt, interrupted) = tokio::sync::watch::channel(());
            std::thread::Builder::new()
                .name("relay-commands".into())
                .spawn(move || {
                    while let Ok(command) = command_rx.recv() {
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
            runtime
                .block_on(Worker::new(paths, snapshot_tx, events_tx, interrupted).run(events_rx));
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

struct Worker {
    paths: Result<Paths, String>,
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
        out: mpsc::Sender<Snapshot>,
        events: UnboundedSender<Event>,
        interrupted: tokio::sync::watch::Receiver<()>,
    ) -> Worker {
        let automatic = paths.as_ref().map(files::load_automatic).unwrap_or(true);
        let snapshot = Snapshot {
            port: paths.as_ref().map_or(PORT, |p| p.port),
            automatic,
            message: "Stopped".into(),
            ..Snapshot::default()
        };
        Worker {
            paths,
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
        if self.out.send(self.snapshot.clone()).is_err() {
            self.connected = false;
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
        self.emit();
        let mut cycle = interval_at(tokio::time::Instant::now() + CYCLE, CYCLE);
        cycle.set_missed_tick_behavior(MissedTickBehavior::Delay);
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
            Command::Login(provider) => self.login(&provider).await,
            Command::SetPriority(name, priority) => self.set_priority(name, priority).await,
            Command::Automatic(on) => self.set_automatic(on).await,
            Command::CopyKey => self.copy_key().await,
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
        self.snapshot.models.clear();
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
        self.snapshot.models.clear();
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
        let mut usage: HashMap<String, Result<Window, String>> = HashMap::new();
        for account in files.iter().filter(|f| !f.disabled) {
            let Some(provider) = Provider::parse(&account.provider) else {
                continue;
            };
            let status = tokio::select! {
                biased;
                _ = self.interrupted.changed() => return Ok(("Stopping".into(), false)),
                status = probe(api, provider, account, now) => status,
            };
            match status {
                Err(ApiError::Rejected(code)) => {
                    return Err(self.api_failed("Usage", ApiError::Rejected(code)));
                }
                result => {
                    usage.insert(account.name.clone(), result.map_err(|e| e.to_string()));
                }
            }
        }
        let mut notes = Vec::new();
        let mut error = false;
        match api.models().await {
            Ok(models) => self.snapshot.models = models,
            Err(e) => {
                notes.push(self.api_failed("Models", e));
                error = true;
            }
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
        self.snapshot.accounts = files
            .iter()
            .map(|f| account_view(f, usage.get(&f.name)))
            .collect();
        if notes.is_empty() {
            notes.push(format!(
                "Running on 127.0.0.1:{}",
                self.paths.as_ref().map(|p| p.port).unwrap_or(PORT)
            ));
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
                        account.disabled = file.disabled;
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
            .and_then(|paths| files::save_automatic(&paths, on));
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

    async fn copy_key(&mut self) {
        let result = async {
            let paths = self.paths()?;
            let secrets = files::prepare(&paths)?;
            pbcopy(&secrets.client_key).await
        };
        match result.await {
            Ok(()) => self.report("Client key copied", false),
            Err(reason) => self.report(reason, true),
        }
    }

    async fn login(&mut self, name: &str) {
        let Some(provider) = Provider::parse(name) else {
            return self.report(format!("Unknown provider {name}"), true);
        };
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

async fn probe(
    api: &Api,
    provider: Provider,
    account: &AuthFile,
    now: DateTime<Utc>,
) -> Result<Window, ApiError> {
    let unavailable = |reason: &str| ApiError::Transport(reason.to_string());
    let index = account
        .auth_index
        .as_deref()
        .ok_or_else(|| unavailable("no auth index"))?;
    let headers = provider.usage_headers(account).map_err(unavailable)?;
    let (status, body) = api.api_call(index, provider.usage_url(), &headers).await?;
    if status != 200 {
        return Err(unavailable(&format!("HTTP {status}")));
    }
    let data: serde_json::Value = serde_json::from_str(&body).map_err(|_| ApiError::BadJson)?;
    provider.weekly(&data, now).map_err(unavailable)
}

fn account_view(file: &AuthFile, usage: Option<&Result<Window, String>>) -> Account {
    let window = usage.and_then(|u| u.as_ref().ok());
    Account {
        name: file.name.clone(),
        label: file.label.clone(),
        provider: file.provider.clone(),
        priority: file.priority,
        disabled: file.disabled,
        used: window.map(|w| w.used_percent),
        reset: window.map(|w| short_time(w.resets_at)),
    }
}

fn short_time(moment: DateTime<Utc>) -> String {
    moment
        .with_timezone(&Local)
        .format("%a %-d %b %H:%M")
        .to_string()
}

async fn pbcopy(text: &str) -> Result<(), String> {
    let text = text.to_string();
    let copy = tokio::task::spawn_blocking(move || {
        let mut child = std::process::Command::new("/usr/bin/pbcopy")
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
    use std::os::unix::fs::MetadataExt;

    use super::*;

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

    #[test]
    fn missing_launcher_reports_error_without_creating_data() {
        let root = temp_root("missing");
        let paths = Paths {
            data: root.join("Relay"),
            launcher: root.join("cpa-launcher"),
            port: free_port(),
        };
        let (commands, snapshots, handle) = spawn_with(Ok(paths.clone()));
        let first = snapshots.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!first.running && first.automatic && !first.busy);
        commands.send(Command::Start).unwrap();
        let failed = settled(&snapshots, "start");
        assert!(failed.error && !failed.running, "{failed:?}");
        assert!(!paths.data.exists());
        commands.send(Command::Login("gemini".into())).unwrap();
        assert!(settled(&snapshots, "login").error);
        drop(commands);
        handle.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "needs RELAY_LAUNCHER pointing at a built cpa-launcher"]
    fn real_launcher_lifecycle() {
        let launcher = PathBuf::from(std::env::var("RELAY_LAUNCHER").expect("RELAY_LAUNCHER"));
        let root = temp_root("lifecycle");
        let paths = Paths {
            data: root.join("Relay"),
            launcher,
            port: free_port(),
        };
        let (commands, snapshots, handle) = spawn_with(Ok(paths.clone()));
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
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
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
            running
                .accounts
                .iter()
                .all(|a| a.used.is_none() && a.reset.is_none())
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

        commands.send(Command::Refresh).unwrap();
        let refreshed = settled(&snapshots, "refresh");
        assert!(refreshed.running && !refreshed.error, "{refreshed:?}");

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
        assert!(!files::load_automatic(&paths));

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
}
