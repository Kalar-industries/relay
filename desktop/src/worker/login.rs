use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};

use super::api::{Api, ApiError, LoginStatus};
use super::priority::Provider;

const POLL: Duration = Duration::from_secs(2);
const LIFETIME: Duration = Duration::from_secs(5 * 60 + 15);

pub fn endpoint(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "/v0/management/anthropic-auth-url",
        Provider::Codex => "/v0/management/codex-auth-url",
        Provider::Antigravity => "/v0/management/antigravity-auth-url",
    }
}

fn authorize_prefix(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "https://claude.ai/oauth/authorize?",
        Provider::Codex => "https://auth.openai.com/oauth/authorize?",
        Provider::Antigravity => "https://accounts.google.com/o/oauth2/v2/auth?",
    }
}

pub fn trusted_url(provider: Provider, url: &str) -> bool {
    url.starts_with(authorize_prefix(provider))
        && url.len() <= 4096
        && url.bytes().all(|b| b.is_ascii_graphic() && b != b'\\')
        && !url.contains('#')
}

pub fn valid_state(state: &str) -> bool {
    (1..=256).contains(&state.len())
        && !state.contains("..")
        && state
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

pub async fn open(url: &str) -> Result<(), String> {
    let status = Command::new("/usr/bin/open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    match timeout(Duration::from_secs(10), status).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => Err("could not open the browser".into()),
    }
}

pub async fn wait(api: Api, state: String) -> Result<(), String> {
    let deadline = Instant::now() + LIFETIME;
    while Instant::now() < deadline {
        sleep(POLL).await;
        match api.login_status(&state).await {
            Ok(LoginStatus::Wait) => {}
            Ok(LoginStatus::Ok) => return Ok(()),
            Ok(LoginStatus::Failed) => return Err("the provider did not complete sign-in".into()),
            Err(ApiError::Transport(_)) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("sign-in timed out".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_provider_authorize_pages_are_trusted() {
        assert!(trusted_url(
            Provider::Claude,
            "https://claude.ai/oauth/authorize?code=true&state=abc"
        ));
        assert!(trusted_url(
            Provider::Codex,
            "https://auth.openai.com/oauth/authorize?state=abc"
        ));
        assert!(trusted_url(
            Provider::Antigravity,
            "https://accounts.google.com/o/oauth2/v2/auth?access_type=offline&state=abc"
        ));
        for bad in [
            "https://claude.ai/oauth/authorize?state=abc",
            "http://accounts.google.com/o/oauth2/v2/auth?state=abc",
            "https://accounts.google.com.evil.com/o/oauth2/v2/auth?state=abc",
            "https://accounts.google.com@evil.com/o/oauth2/v2/auth?state=abc",
            "https://accounts.google.com/o/oauth2/v2/auth?state=abc#frag",
            "https://accounts.google.com/o/oauth2/v2/auth",
        ] {
            assert!(!trusted_url(Provider::Antigravity, bad), "{bad}");
        }
        for bad in [
            "https://auth.openai.com/oauth/authorize?state=abc",
            "http://claude.ai/oauth/authorize?x",
            "https://claude.ai.evil.com/oauth/authorize?x",
            "https://claude.ai@evil.com/oauth/authorize?x",
            "https://claude.ai:8443/oauth/authorize?x",
            "https://claude.ai/oauth/authorize?x y",
            "https://claude.ai/oauth/authorize?x#frag",
            "https://claude.ai/oauth/authorize",
            "file:///etc/passwd",
        ] {
            assert!(!trusted_url(Provider::Claude, bad), "{bad}");
        }
    }

    #[test]
    fn states_are_query_safe() {
        assert!(valid_state("aZ09-_."));
        for bad in ["", "a/b", "a&b=c", "a..b", "a b", "a%20"] {
            assert!(!valid_state(bad), "{bad}");
        }
    }
}
