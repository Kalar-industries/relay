use std::io::{BufRead, BufReader, PipeReader};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout};

use super::api::Api;
use super::files::Paths;

const STARTUP: Duration = Duration::from_secs(20);
const GRACE: Duration = Duration::from_secs(10);
const LSOF: &str = "/usr/sbin/lsof";

pub struct Launcher {
    pub child: Child,
    _lifetime: std::io::PipeWriter,
    stderr: Arc<Mutex<String>>,
}

impl Launcher {
    pub fn last_error(&self) -> String {
        self.stderr
            .lock()
            .map(|line| line.clone())
            .unwrap_or_default()
    }
}

pub fn port_in_use(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

pub fn parse_lsof(output: &str) -> Vec<(u32, String)> {
    let mut pid = None;
    let mut listeners = Vec::new();
    for line in output.lines() {
        match line.split_at_checked(1) {
            Some(("p", value)) => pid = value.parse().ok(),
            Some(("n", value)) => {
                if let Some(pid) = pid {
                    listeners.push((pid, value.to_string()));
                }
            }
            _ => {}
        }
    }
    listeners
}

pub fn owns_port(listeners: &[(u32, String)], pid: u32, port: u16) -> bool {
    let expected = format!("127.0.0.1:{port}");
    !listeners.is_empty()
        && listeners
            .iter()
            .all(|(owner, addr)| *owner == pid && *addr == expected)
}

async fn listeners(port: u16) -> Result<Vec<(u32, String)>, String> {
    let output = Command::new(LSOF)
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpn"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(Duration::from_secs(5), output)
        .await
        .map_err(|_| "lsof timed out".to_string())?
        .map_err(|e| format!("lsof: {e}"))?;
    Ok(parse_lsof(&String::from_utf8_lossy(&output.stdout)))
}

fn keep_last_line(stderr: PipeReader) -> Arc<Mutex<String>> {
    let last = Arc::new(Mutex::new(String::new()));
    let sink = last.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { return };
            if let Ok(mut last) = sink.lock() {
                *last = line.chars().take(300).collect();
            }
        }
    });
    last
}

pub async fn start(paths: &Paths, probe: &Api) -> Result<Launcher, String> {
    if port_in_use(paths.port) {
        return Err(format!(
            "Port {} is already in use by another program",
            paths.port
        ));
    }
    let (stderr, stderr_writer) =
        std::io::pipe().map_err(|e| format!("cannot create pipe: {e}"))?;
    let (input, lifetime) =
        std::io::pipe().map_err(|e| format!("cannot create lifetime pipe: {e}"))?;
    let child = Command::new(&paths.launcher)
        .arg("-config")
        .arg(paths.config())
        .arg("-local-model")
        .arg("-exit-on-stdin-close")
        .current_dir(&paths.data)
        .env_remove("MANAGEMENT_PASSWORD")
        .stdin(input)
        .stdout(Stdio::null())
        .stderr(stderr_writer)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot start launcher: {e}"))?;
    let mut launcher = Launcher {
        child,
        _lifetime: lifetime,
        stderr: keep_last_line(stderr),
    };
    match verify(&mut launcher, paths.port, probe).await {
        Ok(()) => Ok(launcher),
        Err(reason) => {
            stop(&mut launcher).await;
            let detail = launcher.last_error();
            Err(if detail.is_empty() {
                reason
            } else {
                format!("{reason}: {detail}")
            })
        }
    }
}

async fn verify(launcher: &mut Launcher, port: u16, probe: &Api) -> Result<(), String> {
    let deadline = Instant::now() + STARTUP;
    loop {
        if let Some(status) = launcher.child.try_wait().map_err(|e| e.to_string())? {
            sleep(Duration::from_millis(100)).await;
            return Err(format!("launcher exited ({status})"));
        }
        let pid = launcher.child.id().ok_or("launcher exited")?;
        if owns_port(&listeners(port).await?, pid, port) {
            return match probe.anonymous_models_status().await {
                Ok(401) => Ok(()),
                Ok(code) => Err(format!("unexpected anonymous response HTTP {code}")),
                Err(e) => Err(format!("launcher probe failed: {e}")),
            };
        }
        if Instant::now() >= deadline {
            return Err("launcher did not open its port in time".into());
        }
        sleep(Duration::from_millis(150)).await;
    }
}

pub async fn stop(launcher: &mut Launcher) -> Option<ExitStatus> {
    if let Some(pid) = launcher.child.id() {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
    if let Ok(status) = timeout(GRACE, launcher.child.wait()).await {
        return status.ok();
    }
    let _ = launcher.child.start_kill();
    launcher.child.wait().await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsof_output_maps_pids_to_addresses() {
        let output = "p123\nn127.0.0.1:18327\np9\nn*:18327\n";
        assert_eq!(
            parse_lsof(output),
            vec![(123, "127.0.0.1:18327".into()), (9, "*:18327".into())]
        );
    }

    #[test]
    fn ownership_requires_sole_loopback_listener() {
        let own = vec![(5, "127.0.0.1:18327".to_string())];
        assert!(owns_port(&own, 5, 18327));
        assert!(!owns_port(&own, 6, 18327));
        assert!(!owns_port(&[], 5, 18327));
        let shared = vec![
            (5, "127.0.0.1:18327".to_string()),
            (7, "*:18327".to_string()),
        ];
        assert!(!owns_port(&shared, 5, 18327));
        assert!(!owns_port(&[(5, "*:18327".to_string())], 5, 18327));
    }
}
