use std::collections::HashMap;

use chrono::{DateTime, Duration, NaiveDateTime, TimeZone, Utc};
use serde_json::Value;

use super::api::{ApiError, AuthFile};

const WEEK_SECONDS: i64 = 7 * 24 * 60 * 60;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub used_percent: f64,
    pub resets_at: DateTime<Utc>,
    pub exhausted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    pub const ALL: [Provider; 2] = [Provider::Claude, Provider::Codex];

    pub fn parse(name: &str) -> Option<Provider> {
        match name {
            "claude" => Some(Provider::Claude),
            "codex" => Some(Provider::Codex),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
        }
    }

    #[cfg(test)]
    pub fn usage_headers(
        self,
        account: &AuthFile,
    ) -> Result<Vec<(&'static str, String)>, &'static str> {
        let bearer = ("Authorization", "Bearer $TOKEN$".to_string());
        match self {
            Provider::Claude => Ok(vec![
                bearer,
                ("anthropic-beta", "oauth-2025-04-20".to_string()),
            ]),
            Provider::Codex => match account.account_id.as_deref() {
                Some(id) if !id.is_empty() => {
                    Ok(vec![bearer, ("chatgpt-account-id", id.to_string())])
                }
                _ => Err("no chatgpt_account_id"),
            },
        }
    }

    pub fn five_hour(self, data: &Value, now: DateTime<Utc>) -> Result<Window, &'static str> {
        match self {
            Provider::Claude => {
                let w = data.get("five_hour").ok_or("no 5-hour window")?;
                let used = number(w.get("utilization")).ok_or("no usage")?;
                let reset = parse_iso(w.get("resets_at").ok_or("no reset")?)?;
                valid_window(used, reset, now, 18000)
            }
            Provider::Codex => {
                let limits = first(
                    data,
                    &["rate_limit", "rate_limits", "rateLimit", "rateLimits"],
                )
                .ok_or("no limits")?;
                for keys in [
                    ["primary_window", "primaryWindow", "primary"],
                    ["secondary_window", "secondaryWindow", "secondary"],
                ] {
                    if let Some((length, w)) =
                        first(limits, &keys).and_then(|w| codex_window(w, now))
                        && (length - 18000.).abs() < 1.
                    {
                        return valid_window(w.used_percent, w.resets_at, now, 18000);
                    }
                }
                Err("no 5-hour window")
            }
        }
    }

    pub fn weekly(self, data: &Value, now: DateTime<Utc>) -> Result<Window, &'static str> {
        match self {
            Provider::Claude => claude_weekly(data, now),
            Provider::Codex => codex_weekly(data, now),
        }
    }
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn first<'a>(object: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|key| object.get(key))
        .find(|value| !value.is_null())
}

fn parse_iso(value: &Value) -> Result<DateTime<Utc>, &'static str> {
    let text = value.as_str().ok_or("bad weekly reset")?;
    if let Ok(moment) = DateTime::parse_from_rfc3339(text) {
        return Ok(moment.with_timezone(&Utc));
    }
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
        .map(|naive| Utc.from_utc_datetime(&naive))
        .ok_or("bad weekly reset")
}

pub fn claude_weekly(data: &Value, now: DateTime<Utc>) -> Result<Window, &'static str> {
    let window = data
        .get("seven_day")
        .filter(|w| w.is_object())
        .ok_or("no weekly window")?;
    let used = number(window.get("utilization")).ok_or("no weekly usage")?;
    let resets_at = match window.get("resets_at") {
        Some(reset) if !reset.is_null() && reset.as_str() != Some("") => parse_iso(reset)?,
        _ => return Err("weekly reset unknown"),
    };
    let locked = window
        .get("locked_reason")
        .is_some_and(|reason| !reason.is_null());
    let mut window = valid_window(used, resets_at, now, WEEK_SECONDS)?;
    window.exhausted |= locked;
    Ok(window)
}

fn codex_window(window: &Value, now: DateTime<Utc>) -> Option<(f64, Window)> {
    let used = number(first(window, &["used_percent", "usedPercent"]));
    let seconds = number(first(
        window,
        &["limit_window_seconds", "limitWindowSeconds"],
    ));
    let minutes = number(first(window, &["window_minutes", "windowMinutes"]));
    let length = seconds.or(minutes.map(|m| m * 60.0));
    let reset_at = number(first(window, &["reset_at", "resetAt"]));
    let reset_after = number(first(window, &["reset_after_seconds", "resetAfterSeconds"]));
    let resets_at = match (reset_at, reset_after) {
        (Some(at), _) if at > 0.0 => Utc.timestamp_opt(at as i64, 0).single()?,
        (_, Some(after)) if after >= 0.0 => now + Duration::milliseconds((after * 1000.0) as i64),
        _ => return None,
    };
    let (used, length) = (used?, length?);
    if length <= 0.0 {
        return None;
    }
    Some((
        length,
        Window {
            used_percent: used,
            resets_at,
            exhausted: used >= 100.0,
        },
    ))
}

pub fn codex_weekly(data: &Value, now: DateTime<Utc>) -> Result<Window, &'static str> {
    let limits = first(
        data,
        &["rate_limit", "rate_limits", "rateLimit", "rateLimits"],
    )
    .filter(|l| l.is_object())
    .ok_or("no weekly window")?;
    let windows = [
        ["primary_window", "primaryWindow", "primary"],
        ["secondary_window", "secondaryWindow", "secondary"],
    ];
    let mut weekly: Option<(f64, Window)> = None;
    for keys in windows {
        let Some(found) = first(limits, &keys)
            .filter(|w| w.is_object())
            .and_then(|w| codex_window(w, now))
        else {
            continue;
        };
        if weekly.is_none_or(|(length, _)| found.0 > length) {
            weekly = Some(found);
        }
    }
    let (length, window) = weekly.ok_or("no weekly window")?;
    if (length - WEEK_SECONDS as f64).abs() > 1. {
        return Err("no weekly window");
    }
    valid_window(window.used_percent, window.resets_at, now, WEEK_SECONDS)
}

pub fn target_priorities(
    pool: &[&AuthFile],
    windows: &HashMap<String, Window>,
) -> HashMap<String, i32> {
    let mut accounts: Vec<&AuthFile> = pool.to_vec();
    accounts.sort_by(|a, b| a.name.cmp(&b.name));
    let current: Vec<i32> = accounts.iter().map(|a| a.priority).collect();
    let mut order = accounts.clone();
    order.sort_by(|a, b| {
        let (wa, wb) = (&windows[&a.name], &windows[&b.name]);
        (wa.exhausted, wa.resets_at, &a.name).cmp(&(wb.exhausted, wb.resets_at, &b.name))
    });
    let mut distinct = current.clone();
    distinct.sort_unstable();
    distinct.dedup();
    let values: Vec<i32> = if distinct.len() == current.len() {
        distinct.into_iter().rev().collect()
    } else {
        let top = current.iter().copied().max().unwrap_or(0);
        let count = accounts.len() as i32;
        let highest = top.saturating_add(count - 1);
        (0..count).map(|step| highest - step).collect()
    };
    order
        .iter()
        .zip(values)
        .map(|(a, v)| (a.name.clone(), v))
        .collect()
}

pub trait PriorityWriter {
    async fn set_priority(&self, name: &str, priority: i32) -> Result<(), ApiError>;
}

#[derive(Debug, PartialEq)]
pub enum ApplyError {
    Rejected(u16),
    RolledBack(String),
    RollbackFailed(String, Vec<String>),
}

pub async fn apply_priorities(
    writer: &impl PriorityWriter,
    changed: &[(&str, i32)],
    targets: &HashMap<String, i32>,
) -> Result<(), ApplyError> {
    let mut failure = None;
    for (name, _) in changed {
        match writer.set_priority(name, targets[*name]).await {
            Ok(()) => {}
            Err(ApiError::Rejected(code)) => return Err(ApplyError::Rejected(code)),
            Err(error) => {
                failure = Some(error.to_string());
                break;
            }
        }
    }
    let Some(failure) = failure else {
        return Ok(());
    };
    let mut unrestored = Vec::new();
    for (name, old) in changed {
        match writer.set_priority(name, *old).await {
            Ok(()) => {}
            Err(ApiError::Rejected(code)) => return Err(ApplyError::Rejected(code)),
            Err(_) => unrestored.push(name.to_string()),
        }
    }
    if unrestored.is_empty() {
        Err(ApplyError::RolledBack(failure))
    } else {
        Err(ApplyError::RollbackFailed(failure, unrestored))
    }
}

pub enum Plan<'a> {
    Skip,
    Incomplete(String),
    Apply {
        changed: Vec<(&'a str, i32)>,
        targets: HashMap<String, i32>,
    },
}

pub fn plan<'a, E: std::fmt::Display>(
    provider: Provider,
    files: &'a [AuthFile],
    usage: &HashMap<String, Result<Window, E>>,
) -> Plan<'a> {
    let pool: Vec<&AuthFile> = files
        .iter()
        .filter(|f| !f.disabled && f.provider == provider.name())
        .collect();
    if pool.len() < 2 {
        return Plan::Skip;
    }
    let mut windows = HashMap::new();
    for account in &pool {
        match usage.get(&account.name) {
            Some(Ok(window)) => {
                windows.insert(account.name.clone(), *window);
            }
            Some(Err(reason)) => return Plan::Incomplete(format!("{} ({reason})", account.label)),
            None => return Plan::Incomplete(account.label.clone()),
        }
    }
    let targets = target_priorities(&pool, &windows);
    let changed = pool
        .iter()
        .filter(|a| targets[&a.name] != a.priority)
        .map(|a| (a.name.as_str(), a.priority))
        .collect();
    Plan::Apply { changed, targets }
}

fn valid_window(
    used: f64,
    reset: DateTime<Utc>,
    now: DateTime<Utc>,
    seconds: i64,
) -> Result<Window, &'static str> {
    if !used.is_finite()
        || !(0. ..=100.).contains(&used)
        || reset <= now
        || reset > now + Duration::seconds(seconds)
    {
        return Err("window unknown or expired");
    }
    Ok(Window {
        used_percent: used,
        resets_at: reset,
        exhausted: used >= 100.,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::json;

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, 0).unwrap()
    }

    fn account(name: &str, provider: &str, priority: i32) -> AuthFile {
        AuthFile {
            name: name.into(),
            label: name.into(),
            provider: provider.into(),
            priority,
            disabled: false,
            auth_index: Some(format!("idx-{name}")),
            account_id: None,
            status: super::super::api::AuthStatus::Active,
            unavailable: false,
            next_retry: None,
        }
    }

    fn window(hours: i64, exhausted: bool) -> Window {
        Window {
            used_percent: 10.0,
            resets_at: now() + Duration::hours(hours),
            exhausted,
        }
    }

    #[test]
    fn claude_weekly_reads_window_and_defaults_unused_reset() {
        let data =
            json!({"seven_day": {"utilization": 42.5, "resets_at": "2026-12-15T08:00:00+00:00"}});
        let w = claude_weekly(&data, now()).unwrap();
        assert_eq!(w.used_percent, 42.5);
        assert_eq!(
            w.resets_at,
            Utc.with_ymd_and_hms(2026, 12, 15, 8, 0, 0).unwrap()
        );
        assert!(!w.exhausted);
        assert!(
            claude_weekly(
                &json!({"seven_day":{"utilization":0,"resets_at":null}}),
                now()
            )
            .is_err()
        );
        assert!(claude_weekly(&json!({"seven_day": {"utilization": true}}), now()).is_err());
        assert!(claude_weekly(&json!({}), now()).is_err());
    }

    #[test]
    fn codex_weekly_takes_longest_window_in_either_case() {
        let data = json!({"rate_limit": {
            "primary_window": {"used_percent": 80, "limit_window_seconds": 18000, "reset_after_seconds": 60},
            "secondary_window": {"used_percent": 30, "limit_window_seconds": 604800, "reset_at": (now()+Duration::days(2)).timestamp()}
        }});
        let w = codex_weekly(&data, now()).unwrap();
        assert_eq!(w.used_percent, 30.0);
        assert_eq!(w.resets_at, now() + Duration::days(2));
        let camel = json!({"rateLimits": {"limitReached": true,
            "primary": {"usedPercent": 5, "windowMinutes": 10080, "resetAfterSeconds": 3600}}});
        let w = codex_weekly(&camel, now()).unwrap();
        assert_eq!(w.resets_at, now() + Duration::hours(1));
        assert!(!w.exhausted);
        let short = json!({"rate_limit": {"primary_window": {"used_percent": 1, "limit_window_seconds": 18000, "reset_at": 5}}});
        assert!(codex_weekly(&short, now()).is_err());
    }

    #[test]
    fn codex_headers_need_account_id() {
        let mut a = account("c", "codex", 1);
        assert!(Provider::Codex.usage_headers(&a).is_err());
        a.account_id = Some("acct".into());
        let headers = Provider::Codex.usage_headers(&a).unwrap();
        assert!(headers.contains(&("chatgpt-account-id", "acct".into())));
    }

    #[test]
    fn distinct_priorities_reorder_same_set() {
        let (a, b, c) = (
            account("a", "claude", 10),
            account("b", "claude", 20),
            account("c", "claude", 30),
        );
        let windows = HashMap::from([
            ("a".into(), window(5, false)),
            ("b".into(), window(1, true)),
            ("c".into(), window(2, false)),
        ]);
        let targets = target_priorities(&[&a, &b, &c], &windows);
        assert_eq!(
            targets,
            HashMap::from([("c".into(), 30), ("a".into(), 20), ("b".into(), 10)])
        );
    }

    #[test]
    fn tied_priorities_get_tiers_above_max() {
        let (a, b, c) = (
            account("a", "claude", 5),
            account("b", "claude", 5),
            account("c", "claude", 3),
        );
        let windows = HashMap::from([
            ("a".into(), window(3, false)),
            ("b".into(), window(3, false)),
            ("c".into(), window(1, false)),
        ]);
        let targets = target_priorities(&[&a, &b, &c], &windows);
        assert_eq!(
            targets,
            HashMap::from([("c".into(), 7), ("a".into(), 6), ("b".into(), 5)])
        );
    }

    #[test]
    fn priorities_at_limit_stay_in_reset_order() {
        let a = account("a", "claude", i32::MAX);
        let b = account("b", "claude", i32::MAX);
        let windows = HashMap::from([
            ("a".into(), window(1, false)),
            ("b".into(), window(2, false)),
        ]);
        let targets = target_priorities(&[&a, &b], &windows);
        assert_eq!(targets["a"], i32::MAX);
        assert_eq!(targets["b"], i32::MAX - 1);
    }

    #[test]
    fn plan_skips_small_and_incomplete_pools() {
        let files = vec![
            account("a", "claude", 1),
            account("b", "claude", 2),
            account("x", "codex", 1),
        ];
        let usage = HashMap::from([
            ("a".to_string(), Ok(window(1, false))),
            ("b".to_string(), Err("HTTP 500".to_string())),
        ]);
        assert!(
            matches!(plan(Provider::Claude, &files, &usage), Plan::Incomplete(reason) if reason.contains("HTTP 500"))
        );
        assert!(matches!(plan(Provider::Codex, &files, &usage), Plan::Skip));
        let usage: HashMap<String, Result<Window, String>> = HashMap::from([
            ("a".to_string(), Ok(window(1, false))),
            ("b".to_string(), Ok(window(2, false))),
        ]);
        let Plan::Apply { changed, targets } = plan(Provider::Claude, &files, &usage) else {
            panic!()
        };
        assert_eq!(changed, vec![("a", 1), ("b", 2)]);
        assert_eq!(targets, HashMap::from([("a".into(), 2), ("b".into(), 1)]));
    }

    struct Fake {
        fail_on: Vec<usize>,
        calls: RefCell<Vec<(String, i32)>>,
    }

    impl PriorityWriter for Fake {
        async fn set_priority(&self, name: &str, priority: i32) -> Result<(), ApiError> {
            let index = self.calls.borrow().len();
            self.calls.borrow_mut().push((name.into(), priority));
            if self.fail_on.contains(&index) {
                Err(ApiError::Status(500))
            } else {
                Ok(())
            }
        }
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn failed_batch_restores_every_old_priority() {
        let fake = Fake {
            fail_on: vec![1],
            calls: RefCell::default(),
        };
        let targets = HashMap::from([("a".into(), 2), ("b".into(), 1)]);
        let result = block_on(apply_priorities(&fake, &[("a", 1), ("b", 2)], &targets));
        assert!(matches!(result, Err(ApplyError::RolledBack(_))));
        let calls = fake.calls.into_inner();
        assert_eq!(calls[2..], [("a".into(), 1), ("b".into(), 2)]);
    }

    #[test]
    fn failed_restore_is_reported() {
        let fake = Fake {
            fail_on: vec![0, 2],
            calls: RefCell::default(),
        };
        let targets = HashMap::from([("a".into(), 2), ("b".into(), 1)]);
        let result = block_on(apply_priorities(&fake, &[("a", 1), ("b", 2)], &targets));
        assert_eq!(
            result,
            Err(ApplyError::RollbackFailed(
                "HTTP 500".into(),
                vec!["b".into()]
            ))
        );
    }
}
