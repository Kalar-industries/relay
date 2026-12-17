use std::fmt;

use chrono::{DateTime, Local, Utc};

use super::api::{AuthFile, AuthStatus};
use super::priority::{Provider, Window};

pub type Probe = Result<Option<Window>, ProbeError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeError {
    NoAuthIndex,
    NoUsageAccess,
    Status(i64),
    Unreachable,
    Unrecognized,
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProbeError::NoAuthIndex => f.write_str("no auth index"),
            ProbeError::NoUsageAccess => f.write_str("no provider usage access"),
            ProbeError::Status(code) => write!(f, "HTTP {code}"),
            ProbeError::Unreachable => f.write_str("usage service unreachable"),
            ProbeError::Unrecognized => f.write_str("usage response not recognized"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unknown {
    Disabled,
    NotChecked,
    Refreshing,
    NeedsSignIn,
    NoUsageAccess,
    RateLimited,
    Unreachable,
    Unrecognized,
    Upstream(u16),
    Unsupported,
}

impl fmt::Display for Unknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unknown::Disabled => f.write_str("Not checked while disabled"),
            Unknown::NotChecked => f.write_str("Not checked yet"),
            Unknown::Refreshing => f.write_str("The proxy is refreshing this sign-in"),
            Unknown::NeedsSignIn => f.write_str("Needs a working sign-in first"),
            Unknown::NoUsageAccess => f.write_str("This sign-in has no usage details"),
            Unknown::RateLimited => f.write_str("Usage check was rate limited; try later"),
            Unknown::Unreachable => f.write_str("Usage service could not be reached"),
            Unknown::Unrecognized => f.write_str("Usage response was not recognized"),
            Unknown::Upstream(code) => write!(f, "Usage service returned HTTP {code}"),
            Unknown::Unsupported => f.write_str("Relay does not track usage for this provider"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthFailure {
    Rejected,
    ProxyError,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum QuotaFailure {
    Exhausted,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Check<F> {
    Ok,
    Unknown(Unknown),
    Failed(F),
}

impl<F> Check<F> {
    pub fn failed(&self) -> bool {
        matches!(self, Check::Failed(_))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    pub used_percent: f64,
    pub resets_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Health {
    pub auth: Check<AuthFailure>,
    pub quota: Check<QuotaFailure>,
    pub usage: Option<Usage>,
}

impl Health {
    pub fn has_issue(&self) -> bool {
        self.auth.failed() || self.quota.failed()
    }

    pub fn auth_text(&self) -> String {
        match self.auth {
            Check::Ok => "Signed in".into(),
            Check::Failed(AuthFailure::Rejected) => {
                "The provider rejected this sign-in. Sign in again.".into()
            }
            Check::Failed(AuthFailure::ProxyError) => {
                "The proxy reports a sign-in error. Sign in again.".into()
            }
            Check::Unknown(why) => why.to_string(),
        }
    }

    pub fn headline(&self, availability: Availability) -> String {
        if availability == Availability::Disabled {
            return "Disabled".into();
        }
        match (self.auth, self.quota) {
            (Check::Failed(_), _) => "Sign in again".into(),
            (_, Check::Failed(QuotaFailure::Exhausted)) => "Limit reached".into(),
            (_, Check::Ok) | (Check::Ok, Check::Unknown(Unknown::Unsupported)) => "Ready".into(),
            (_, Check::Unknown(_)) => "Usage unknown".into(),
        }
    }
}

pub fn short_time(moment: DateTime<Utc>) -> String {
    moment
        .with_timezone(&Local)
        .format("%a %-d %b %H:%M")
        .to_string()
}

pub fn assess(file: &AuthFile, probe: Option<&Probe>) -> (Availability, Health) {
    if file.disabled || file.status == AuthStatus::Disabled {
        return (
            Availability::Disabled,
            Health {
                auth: Check::Unknown(Unknown::Disabled),
                quota: Check::Unknown(Unknown::Disabled),
                usage: None,
            },
        );
    }
    let mut auth = match file.status {
        AuthStatus::Error => Check::Failed(AuthFailure::ProxyError),
        AuthStatus::Pending | AuthStatus::Refreshing => Check::Unknown(Unknown::Refreshing),
        AuthStatus::Active => Check::Ok,
        _ => Check::Unknown(Unknown::NotChecked),
    };
    let tracks_quota = Provider::parse(&file.provider).is_some_and(Provider::has_weekly_quota);
    let mut quota = Check::Unknown(if tracks_quota {
        Unknown::NotChecked
    } else {
        Unknown::Unsupported
    });
    let mut usage = None;
    match probe {
        Some(Ok(window)) => {
            if !auth.failed() {
                auth = Check::Ok;
            }
            if let Some(window) = window {
                quota = if window.exhausted {
                    Check::Failed(QuotaFailure::Exhausted)
                } else {
                    Check::Ok
                };
                usage = Some(Usage {
                    used_percent: window.used_percent,
                    resets_at: window.resets_at,
                });
            }
        }
        Some(Err(ProbeError::Status(401 | 403))) => {
            auth = Check::Failed(AuthFailure::Rejected);
            if tracks_quota {
                quota = Check::Unknown(Unknown::NeedsSignIn);
            }
        }
        Some(Err(error)) if tracks_quota => {
            quota = Check::Unknown(match error {
                ProbeError::NoAuthIndex | ProbeError::NoUsageAccess => Unknown::NoUsageAccess,
                ProbeError::Status(429) => Unknown::RateLimited,
                ProbeError::Status(code) => {
                    Unknown::Upstream(u16::try_from(*code).unwrap_or_default())
                }
                ProbeError::Unreachable => Unknown::Unreachable,
                ProbeError::Unrecognized => Unknown::Unrecognized,
            });
        }
        Some(Err(_)) | None => {}
    }
    (Availability::Enabled, Health { auth, quota, usage })
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone};

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, 0).unwrap()
    }

    fn file(provider: &str) -> AuthFile {
        AuthFile {
            name: "a.json".into(),
            label: "a".into(),
            provider: provider.into(),
            priority: 0,
            disabled: false,
            auth_index: Some("1".into()),
            account_id: None,
            status: AuthStatus::Active,
            unavailable: false,
            next_retry: None,
        }
    }

    fn window(used: f64, exhausted: bool) -> Window {
        Window {
            used_percent: used,
            resets_at: now() + Duration::days(2),
            exhausted,
        }
    }

    #[test]
    fn disabled_is_availability_not_failure() {
        let mut disabled = file("claude");
        disabled.disabled = true;
        let (availability, health) = assess(&disabled, Some(&Ok(Some(window(10., false)))));
        assert_eq!(availability, Availability::Disabled);
        assert!(!health.has_issue());
        assert_eq!(health.auth, Check::Unknown(Unknown::Disabled));
        assert_eq!(health.usage, None);
        assert_eq!(health.headline(availability), "Disabled");
    }

    #[test]
    fn probe_results_map_to_typed_auth_and_quota() {
        let claude = file("claude");
        let cases = [
            (Ok(Some(window(40., false))), Check::Ok, Check::Ok),
            (
                Ok(Some(window(100., true))),
                Check::Ok,
                Check::Failed(QuotaFailure::Exhausted),
            ),
            (
                Err(ProbeError::Status(401)),
                Check::Failed(AuthFailure::Rejected),
                Check::Unknown(Unknown::NeedsSignIn),
            ),
            (
                Err(ProbeError::Status(429)),
                Check::Ok,
                Check::Unknown(Unknown::RateLimited),
            ),
            (
                Err(ProbeError::Status(502)),
                Check::Ok,
                Check::Unknown(Unknown::Upstream(502)),
            ),
            (
                Err(ProbeError::NoUsageAccess),
                Check::Ok,
                Check::Unknown(Unknown::NoUsageAccess),
            ),
            (
                Err(ProbeError::Unreachable),
                Check::Ok,
                Check::Unknown(Unknown::Unreachable),
            ),
        ];
        for (probe, auth, quota) in cases {
            let (_, health) = assess(&claude, Some(&probe));
            assert_eq!((health.auth, health.quota), (auth, quota), "{probe:?}");
        }
        let (_, unsupported) = assess(&file("gemini"), None);
        assert_eq!(unsupported.quota, Check::Unknown(Unknown::Unsupported));
    }

    #[test]
    fn signed_in_only_accounts_are_ready_without_usage() {
        let gemini = file("antigravity");
        let cases = [
            (None, Check::Ok, "Ready"),
            (Some(Ok(None)), Check::Ok, "Ready"),
            (Some(Err(ProbeError::Status(502))), Check::Ok, "Ready"),
            (
                Some(Err(ProbeError::Status(401))),
                Check::Failed(AuthFailure::Rejected),
                "Sign in again",
            ),
        ];
        for (probe, auth, headline) in cases {
            let (availability, health) = assess(&gemini, probe.as_ref());
            assert_eq!(health.auth, auth, "{probe:?}");
            assert_eq!(health.quota, Check::Unknown(Unknown::Unsupported));
            assert_eq!(health.usage, None);
            assert_eq!(health.headline(availability), headline);
        }
        let (availability, health) = assess(&gemini, Some(&Ok(Some(window(50., false)))));
        assert_eq!((health.auth, health.quota), (Check::Ok, Check::Ok));
        assert_eq!(health.usage.as_ref().map(|u| u.used_percent), Some(50.));
        assert_eq!(health.headline(availability), "Ready");
        let (availability, health) = assess(&gemini, Some(&Ok(Some(window(100., true)))));
        assert_eq!(health.headline(availability), "Limit reached");
    }

    #[test]
    fn auth_file_aggregate_does_not_imply_account_cooldown() {
        let mut errored = file("codex");
        errored.status = AuthStatus::Error;
        errored.unavailable = true;
        let (_, health) = assess(&errored, Some(&Ok(Some(window(5., false)))));
        assert_eq!(health.auth, Check::Failed(AuthFailure::ProxyError));
        assert_eq!(health.quota, Check::Ok);
        assert_eq!(health.headline(Availability::Enabled), "Sign in again");

        let mut cooling = file("codex");
        cooling.unavailable = true;
        cooling.next_retry = Some(now() + Duration::hours(1));
        let (_, health) = assess(&cooling, None);
        assert_eq!(health.quota, Check::Unknown(Unknown::NotChecked));
        cooling.next_retry = Some(now() - Duration::hours(1));
        let (_, health) = assess(&cooling, None);
        assert_eq!(health.quota, Check::Unknown(Unknown::NotChecked));

        let mut refreshing = file("claude");
        refreshing.status = AuthStatus::Refreshing;
        let (_, health) = assess(&refreshing, None);
        assert_eq!(health.auth, Check::Unknown(Unknown::Refreshing));
    }
}
