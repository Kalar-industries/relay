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

#[derive(Clone, Debug, PartialEq)]
pub struct NamedWindow {
    pub name: String,
    pub window: Window,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupWindow {
    pub label: String,
    pub used_percent: f64,
    pub resets_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuotaGroup {
    pub name: String,
    pub windows: Vec<GroupWindow>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AdditionalWindows {
    pub five_hour: Option<Window>,
    pub scoped: Vec<NamedWindow>,
    pub groups: Vec<QuotaGroup>,
}

const CLAUDE_SCOPED: [(&str, &str); 6] = [
    ("seven_day_opus", "Opus"),
    ("seven_day_sonnet", "Sonnet"),
    ("seven_day_fable", "Fable"),
    ("seven_day_oauth_apps", "OAuth apps"),
    ("seven_day_cowork", "Cowork"),
    ("seven_day_omelette", "Omelette"),
];

const WEEKLY: &str = "Weekly";

const ANTIGRAVITY_SPANS: [(&str, &str, i64); 2] =
    [("weekly", WEEKLY, WEEK_SECONDS), ("5h", "5h", 18000)];

const ANTIGRAVITY_GROUPS: [(&str, &str); 2] = [
    ("Gemini Models", "Gemini"),
    ("Claude and GPT models", "Claude & GPT"),
];

const CLOCK_SKEW_SECONDS: i64 = 600;

const CODEX_WINDOWS: [[&str; 3]; 2] = [
    ["primary_window", "primaryWindow", "primary"],
    ["secondary_window", "secondaryWindow", "secondary"],
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
    Antigravity,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Claude, Provider::Codex, Provider::Antigravity];

    pub fn parse(name: &str) -> Option<Provider> {
        match name {
            "claude" => Some(Provider::Claude),
            "codex" => Some(Provider::Codex),
            "antigravity" => Some(Provider::Antigravity),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
            Provider::Antigravity => "antigravity",
        }
    }

    pub fn has_weekly_quota(self) -> bool {
        !matches!(self, Self::Antigravity)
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
            Provider::Antigravity => Ok(vec![bearer]),
        }
    }

    pub fn additional_windows(self, data: &Value, now: DateTime<Utc>) -> AdditionalWindows {
        match self {
            Self::Claude => AdditionalWindows {
                five_hour: claude_window(data, "five_hour", "session", now),
                scoped: claude_scoped(data, now),
                groups: Vec::new(),
            },
            Self::Codex => AdditionalWindows {
                five_hour: codex_five_hour(data, now).ok(),
                scoped: codex_scoped(data, now),
                groups: Vec::new(),
            },
            Self::Antigravity => {
                let groups = antigravity_groups(data, now);
                AdditionalWindows {
                    five_hour: None,
                    scoped: antigravity_weekly(&groups)
                        .map(|(group, window)| NamedWindow {
                            name: ANTIGRAVITY_GROUPS
                                .iter()
                                .find(|(long, _)| *long == group)
                                .map_or(group, |(_, short)| short)
                                .to_owned(),
                            window,
                        })
                        .collect(),
                    groups,
                }
            }
        }
    }

    pub fn weekly(self, data: &Value, now: DateTime<Utc>) -> Result<Option<Window>, &'static str> {
        match self {
            Provider::Claude => claude_weekly(data, now).map(Some),
            Provider::Codex => codex_weekly(data, now).map(Some),
            Provider::Antigravity => Ok(antigravity_weekly(&antigravity_groups(data, now))
                .map(|(_, window)| window)
                .min_by(|a, b| {
                    a.resets_at
                        .cmp(&b.resets_at)
                        .then(b.used_percent.total_cmp(&a.used_percent))
                })),
        }
    }
}

fn antigravity_groups(data: &Value, now: DateTime<Utc>) -> Vec<QuotaGroup> {
    data["groups"]
        .as_array()
        .or_else(|| data["quotaSummary"]["groups"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|group| {
            let name = group["displayName"]
                .as_str()
                .filter(|n| !n.trim().is_empty())?;
            let windows: Vec<_> = group["buckets"]
                .as_array()?
                .iter()
                .filter(|bucket| bucket["disabled"] != true)
                .filter_map(|bucket| antigravity_window(bucket, now))
                .collect();
            (!windows.is_empty()).then(|| QuotaGroup {
                name: name.to_owned(),
                windows,
            })
        })
        .collect()
}

fn antigravity_window(bucket: &Value, now: DateTime<Utc>) -> Option<GroupWindow> {
    let span = first(bucket, &["window", "refreshWindowLabel"])
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (label, seconds) = ANTIGRAVITY_SPANS
        .iter()
        .find(|(key, ..)| *key == span)
        .map(|(_, label, seconds)| ((*label).to_owned(), *seconds))
        .or_else(|| {
            let name = first(bucket, &["displayName", "bucketId"])?.as_str()?;
            Some((name.to_owned(), WEEK_SECONDS))
        })?;
    let reset = bucket.get("resetTime").filter(|r| !r.is_null());
    let remaining = match bucket.get("remainingFraction") {
        Some(fraction) => fraction.as_f64()?,
        None if reset.is_some() => 0.,
        None => return None,
    };
    if !(0. ..=1.).contains(&remaining) {
        return None;
    }
    let used_percent = ((1. - remaining) * 100.).clamp(0., 100.);
    let resets_at = match reset {
        Some(reset) => {
            let reset = parse_iso(reset).ok()?;
            valid_window(used_percent, reset, now, seconds + CLOCK_SKEW_SECONDS).ok()?;
            Some(reset)
        }
        None if used_percent <= 0. => None,
        None => return None,
    };
    Some(GroupWindow {
        label,
        used_percent,
        resets_at,
    })
}

fn antigravity_weekly(groups: &[QuotaGroup]) -> impl Iterator<Item = (&str, Window)> {
    groups.iter().filter_map(|group| {
        let weekly = group.windows.iter().find(|w| w.label == WEEKLY)?;
        Some((
            group.name.as_str(),
            Window {
                used_percent: weekly.used_percent,
                resets_at: weekly.resets_at?,
                exhausted: weekly.used_percent >= 100.,
            },
        ))
    })
}

fn codex_five_hour(data: &Value, now: DateTime<Utc>) -> Result<Window, &'static str> {
    let limits = first(
        data,
        &["rate_limit", "rate_limits", "rateLimit", "rateLimits"],
    )
    .ok_or("no limits")?;
    for keys in CODEX_WINDOWS {
        if let Some((length, w)) = first(limits, &keys).and_then(|w| codex_window(w, now))
            && (length - 18000.).abs() < 1.
        {
            return valid_window(w.used_percent, w.resets_at, now, 18000);
        }
    }
    Err("no 5-hour window")
}

fn codex_scoped(data: &Value, now: DateTime<Utc>) -> Vec<NamedWindow> {
    let named = data["additional_rate_limits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|limit| {
            let name = first(limit, &["limit_name", "name", "metered_feature"])?.as_str()?;
            Some((name, first(limit, &["rate_limit", "rate_limits"])?))
        });
    let review = first(data, &["code_review_rate_limit"]).map(|limits| ("Code review", limits));
    named
        .chain(review)
        .filter(|(name, _)| !name.trim().is_empty())
        .flat_map(|(name, limits)| {
            let windows: Vec<_> = CODEX_WINDOWS
                .iter()
                .filter_map(|keys| codex_window(first(limits, keys)?, now))
                .filter_map(|(length, w)| {
                    let seconds = length.round() as i64;
                    let window = valid_window(w.used_percent, w.resets_at, now, seconds).ok()?;
                    Some((seconds, window))
                })
                .collect();
            let single = windows.len() == 1;
            windows
                .into_iter()
                .map(move |(seconds, window)| NamedWindow {
                    name: if single {
                        name.to_owned()
                    } else {
                        format!("{name} ({})", span(seconds))
                    },
                    window,
                })
        })
        .collect()
}

fn span(seconds: i64) -> String {
    match seconds {
        WEEK_SECONDS => "weekly".into(),
        s if s % 3600 == 0 => format!("{}h", s / 3600),
        s => format!("{}m", s / 60),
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

fn claude_parse(
    entry: &Value,
    percent: Option<f64>,
    seconds: i64,
    now: DateTime<Utc>,
) -> Option<Window> {
    let reset = parse_iso(entry.get("resets_at")?).ok()?;
    let mut window = valid_window(percent?, reset, now, seconds).ok()?;
    window.exhausted |= !entry["locked_reason"].is_null();
    Some(window)
}

fn limit_percent(entry: &Value) -> Option<f64> {
    number(first(entry, &["percent_precise", "percent"]))
}

fn claude_window(data: &Value, field: &str, kind: &str, now: DateTime<Utc>) -> Option<Window> {
    let seconds = if kind == "session" {
        18000
    } else {
        WEEK_SECONDS
    };
    let direct = &data[field];
    claude_parse(direct, direct["utilization"].as_f64(), seconds, now).or_else(|| {
        data["limits"].as_array()?.iter().find_map(|entry| {
            let scope = &entry["scope"];
            if entry["kind"] != kind || !scope["surface"].is_null() || !scope["model"].is_null() {
                return None;
            }
            claude_parse(entry, limit_percent(entry), seconds, now)
        })
    })
}

fn claude_scoped(data: &Value, now: DateTime<Utc>) -> Vec<NamedWindow> {
    let mut scoped: Vec<NamedWindow> = data["limits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["kind"] == "weekly_scoped"
                && entry["group"] == "weekly"
                && entry["scope"]["surface"].is_null()
        })
        .filter_map(|entry| {
            let name = entry["scope"]["model"]["display_name"]
                .as_str()
                .filter(|name| !name.trim().is_empty())?;
            Some(NamedWindow {
                name: name.to_owned(),
                window: claude_parse(entry, limit_percent(entry), WEEK_SECONDS, now)?,
            })
        })
        .collect();
    for (field, name) in CLAUDE_SCOPED {
        if scoped.iter().any(|w| w.name.eq_ignore_ascii_case(name)) {
            continue;
        }
        let direct = &data[field];
        if let Some(window) =
            claude_parse(direct, direct["utilization"].as_f64(), WEEK_SECONDS, now)
        {
            scoped.push(NamedWindow {
                name: name.into(),
                window,
            });
        }
    }
    scoped
}

pub fn claude_weekly(data: &Value, now: DateTime<Utc>) -> Result<Window, &'static str> {
    claude_window(data, "seven_day", "weekly_all", now).ok_or("no weekly window")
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
        (Some(at), _) if at > 0.0 => Utc
            .timestamp_millis_opt((at * 1000.).round() as i64)
            .single()?,
        (_, Some(after)) if (0.0..=WEEK_SECONDS as f64).contains(&after) => {
            now + Duration::milliseconds((after * 1000.0).round() as i64)
        }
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
    let mut weekly: Option<(f64, Window)> = None;
    for keys in CODEX_WINDOWS {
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
    usage: &HashMap<String, Result<Option<Window>, E>>,
) -> Plan<'a> {
    if !provider.has_weekly_quota() {
        return Plan::Skip;
    }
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
            Some(Ok(Some(window))) => {
                windows.insert(account.name.clone(), *window);
            }
            Some(Ok(None)) => return Plan::Incomplete(account.label.clone()),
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

    fn names(extra: &AdditionalWindows) -> Vec<(&str, f64)> {
        extra
            .scoped
            .iter()
            .map(|w| (w.name.as_str(), w.window.used_percent))
            .collect()
    }

    #[test]
    fn scoped_windows_are_independent_and_use_provider_resets_even_when_inactive() {
        let reset = now() + Duration::minutes(83) + Duration::milliseconds(540);
        let mut body = json!({"five_hour":null,"seven_day":null,"seven_day_opus":null,"limits":[
            {"kind":"session","percent":28,"percent_precise":27.8,"resets_at":reset.to_rfc3339()},
            {"kind":"weekly_all","percent":45,"resets_at":reset.to_rfc3339()},
            {"kind":"weekly_scoped","group":"weekly","scope":{"model":{"id":null,"display_name":"Fable"},"surface":null},"is_active":false,"percent":51,"percent_precise":51.2,"resets_at":reset.to_rfc3339()},
            {"kind":"weekly_scoped","group":"weekly","scope":{"model":{"display_name":"Opus extra"}},"percent":1,"resets_at":reset.to_rfc3339(),"locked_reason":"limit"},
            {"kind":"weekly_scoped","group":"weekly","scope":{"model":{"display_name":"Opus"},"surface":"web"},"percent":2,"resets_at":reset.to_rfc3339()},
            {"kind":"weekly_scoped","group":"weekly","scope":{"model":{"display_name":"Haiku"}},"percent":3,"resets_at":null},
            {"kind":"weekly_scoped","group":"weekly","scope":{"model":{"display_name":""}},"percent":4,"resets_at":reset.to_rfc3339()}
        ],"seven_day_sonnet":{"utilization":7.5,"resets_at":reset.to_rfc3339()},
          "seven_day_fable":{"utilization":99,"resets_at":reset.to_rfc3339()}});
        let provider = Provider::Claude;
        let extra = provider.additional_windows(&body, now());
        assert_eq!(
            names(&extra),
            [("Fable", 51.2), ("Opus extra", 1.), ("Sonnet", 7.5)]
        );
        assert_eq!(extra.scoped[0].window.resets_at, reset);
        assert!(extra.scoped[1].window.exhausted && !extra.scoped[0].window.exhausted);
        assert_eq!(extra.five_hour.unwrap().used_percent, 27.8);
        assert_eq!(
            provider.weekly(&body, now()).unwrap().unwrap().used_percent,
            45.
        );
        assert_eq!(
            provider.additional_windows(&body, reset),
            AdditionalWindows::default()
        );
        body["seven_day_opus"] = json!({"utilization":90.5,"resets_at":reset.to_rfc3339()});
        body["limits"] = Value::Null;
        let extra = provider.additional_windows(&body, now());
        assert_eq!(
            names(&extra),
            [("Opus", 90.5), ("Sonnet", 7.5), ("Fable", 99.)]
        );
        assert!(extra.five_hour.is_none());
        assert!(provider.weekly(&body, now()).is_err());
        for field in ["seven_day_opus", "seven_day_sonnet", "seven_day_fable"] {
            body[field] = json!({"utilization":90.5,"resets_at":null});
        }
        assert_eq!(
            provider.additional_windows(&body, now()),
            AdditionalWindows::default()
        );
        assert_eq!(
            Provider::Codex.additional_windows(&body, now()),
            AdditionalWindows::default()
        );
    }

    #[test]
    fn codex_additional_limits_label_each_window() {
        let at = |hours: i64| (now() + Duration::hours(hours)).timestamp();
        let data = json!({
            "additional_rate_limits": [
                {"limit_name": "GPT-6 Spark", "rate_limit": {
                    "primary_window": {"used_percent": 12, "limit_window_seconds": 18000, "reset_at": at(2)},
                    "secondary_window": {"used_percent": 40, "limit_window_seconds": 604800, "reset_at": at(50)}
                }},
                {"metered_feature": "codex_other", "rate_limit": {
                    "primary_window": {"used_percent": 100, "limit_window_seconds": 604800, "reset_after_seconds": 3600}
                }},
                {"name": "Stale", "rate_limit": {
                    "primary_window": {"used_percent": 5, "limit_window_seconds": 18000, "reset_at": at(-1)}
                }},
                {"rate_limit": {"primary_window": {"used_percent": 5, "limit_window_seconds": 18000, "reset_at": at(1)}}}
            ],
            "code_review_rate_limit": {
                "primary_window": {"used_percent": 3, "limit_window_seconds": 604800, "reset_at": at(30)}
            }
        });
        let extra = Provider::Codex.additional_windows(&data, now());
        assert_eq!(
            names(&extra),
            [
                ("GPT-6 Spark (5h)", 12.),
                ("GPT-6 Spark (weekly)", 40.),
                ("codex_other", 100.),
                ("Code review", 3.)
            ]
        );
        assert!(extra.scoped[2].window.exhausted);
        assert_eq!(extra.scoped[0].window.resets_at.timestamp(), at(2));
        assert_eq!(extra.five_hour, None);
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
            ("a".to_string(), Ok(Some(window(1, false)))),
            ("b".to_string(), Err("HTTP 500".to_string())),
        ]);
        assert!(
            matches!(plan(Provider::Claude, &files, &usage), Plan::Incomplete(reason) if reason.contains("HTTP 500"))
        );
        assert!(matches!(plan(Provider::Codex, &files, &usage), Plan::Skip));
        let usage: HashMap<String, Result<Option<Window>, String>> = HashMap::from([
            ("a".to_string(), Ok(Some(window(1, false)))),
            ("b".to_string(), Ok(Some(window(2, false)))),
        ]);
        let Plan::Apply { changed, targets } = plan(Provider::Claude, &files, &usage) else {
            panic!()
        };
        assert_eq!(changed, vec![("a", 1), ("b", 2)]);
        assert_eq!(targets, HashMap::from([("a".into(), 2), ("b".into(), 1)]));
    }

    #[test]
    fn signed_in_only_providers_never_rebalance() {
        let files = vec![
            account("g1", "antigravity", 1),
            account("g2", "antigravity", 2),
        ];
        let usage: HashMap<String, Result<Option<Window>, String>> =
            HashMap::from([("g1".to_string(), Ok(None)), ("g2".to_string(), Ok(None))]);
        assert!(matches!(
            plan(Provider::Antigravity, &files, &usage),
            Plan::Skip
        ));
        assert_eq!(Provider::Antigravity.weekly(&json!({}), now()), Ok(None));
    }

    fn live_quota() -> Value {
        json!({"groups": [
            {"displayName": "Gemini Models", "description": "Models within this group: Gemini 4 Neon, Gemini 4 Carbon, Gemini 4 Hydrogen", "buckets": [
                {"bucketId": "gemini-weekly", "displayName": "Weekly Limit Remaining", "window": "weekly", "remainingFraction": 0.84, "resetTime": "2026-12-19T18:38:00Z"},
                {"bucketId": "gemini-5h", "displayName": "Five Hour Limit Remaining", "window": "5h", "remainingFraction": 0.91, "resetTime": "2026-12-13T15:38:00Z"}
            ]},
            {"displayName": "Claude and GPT models", "description": "Models within this group: Claude Opus 5.5, Claude Sonnet 5.5", "buckets": [
                {"bucketId": "3p-weekly", "displayName": "Weekly Limit Remaining", "window": "weekly", "remainingFraction": 0.5, "resetTime": "2026-12-16T00:00:00Z"},
                {"bucketId": "3p-5h", "displayName": "Five Hour Limit Remaining", "window": "5h", "remainingFraction": 1}
            ]}
        ]})
    }

    #[test]
    fn antigravity_groups_read_live_quota_summary() {
        let at = |text: &str| Some(DateTime::parse_from_rfc3339(text).unwrap().to_utc());
        let window = |label: &str, used_percent, resets_at| GroupWindow {
            label: label.into(),
            used_percent,
            resets_at,
        };
        let extra = Provider::Antigravity.additional_windows(&live_quota(), now());
        assert_eq!(extra.groups.len(), 2);
        assert_eq!(extra.groups[0].name, "Gemini Models");
        assert_eq!(extra.groups[0].windows[0].label, "Weekly");
        assert!((extra.groups[0].windows[0].used_percent - 16.).abs() < 1e-6);
        assert_eq!(
            extra.groups[0].windows[0].resets_at,
            at("2026-12-19T18:38:00Z")
        );
        assert_eq!(extra.groups[0].windows[1].label, "5h");
        assert!((extra.groups[0].windows[1].used_percent - 9.).abs() < 1e-6);
        assert_eq!(
            extra.groups[0].windows[1].resets_at,
            at("2026-12-13T15:38:00Z")
        );
        assert_eq!(
            extra.groups[1],
            QuotaGroup {
                name: "Claude and GPT models".into(),
                windows: vec![
                    window("Weekly", 50., at("2026-12-16T00:00:00Z")),
                    window("5h", 0., None),
                ],
            }
        );
        assert_eq!(extra.scoped[0].name, "Gemini");
        assert!((extra.scoped[0].window.used_percent - 16.).abs() < 1e-6);
        assert_eq!(extra.scoped[1].name, "Claude & GPT");
        assert_eq!(extra.scoped[1].window.used_percent, 50.);
        assert_eq!(extra.five_hour, None);
        let weekly = Provider::Antigravity
            .weekly(&live_quota(), now())
            .unwrap()
            .unwrap();
        assert_eq!(
            (weekly.used_percent, weekly.resets_at),
            (50., at("2026-12-16T00:00:00Z").unwrap())
        );
        let wrapped = json!({"quotaSummary": {"groups": [
            {"displayName": "Gemini Models", "buckets": [
                {"bucketId": "gemini-weekly", "refreshWindowLabel": "weekly", "remainingFraction": 1, "resetTime": "2026-12-19T18:38:00Z"}
            ]}
        ]}});
        assert_eq!(
            Provider::Antigravity
                .additional_windows(&wrapped, now())
                .groups[0]
                .windows,
            vec![window("Weekly", 0., at("2026-12-19T18:38:00Z"))]
        );
        assert_eq!(
            Provider::Antigravity.weekly(&json!({"email": "user@example.com"}), now()),
            Ok(None)
        );
        assert_eq!(
            Provider::Antigravity.additional_windows(&json!({"email": "user@example.com"}), now()),
            AdditionalWindows::default()
        );
    }

    #[test]
    fn antigravity_buckets_drop_expired_disabled_and_unknown_windows() {
        let reset = |hours: i64| (now() + Duration::hours(hours)).to_rfc3339();
        let data = json!({"quotaSummary": {"groups": [
            {"displayName": "Gemini Models", "buckets": [
                {"refreshWindowLabel": "weekly", "remainingFraction": 0.25, "resetTime": reset(-1)},
                {"refreshWindowLabel": "5h", "remainingFraction": 0.4, "resetTime": reset(6)},
                {"refreshWindowLabel": "weekly", "remainingFraction": 0.9, "disabled": true, "resetTime": reset(5)}
            ]},
            {"displayName": "Claude and GPT models", "buckets": [
                {"refreshWindowLabel": "weekly", "resetTime": reset(30)},
                {"refreshWindowLabel": "5h", "remainingFraction": 0.6},
                {"refreshWindowLabel": "5h", "remainingFraction": 1.5, "resetTime": reset(1)}
            ]},
            {"displayName": " ", "buckets": [{"refreshWindowLabel": "weekly", "remainingFraction": 1}]}
        ]}});
        let extra = Provider::Antigravity.additional_windows(&data, now());
        assert_eq!(extra.groups.len(), 1);
        assert_eq!(extra.groups[0].name, "Claude and GPT models");
        assert_eq!(extra.groups[0].windows.len(), 1);
        assert_eq!(names(&extra), [("Claude & GPT", 100.)]);
        assert!(extra.scoped[0].window.exhausted);
        let weekly = Provider::Antigravity.weekly(&data, now()).unwrap().unwrap();
        assert!(weekly.exhausted);
        let later = live_quota();
        assert!(
            (Provider::Antigravity
                .weekly(&later, now() + Duration::days(4))
                .unwrap()
                .unwrap()
                .used_percent
                - 16.)
                .abs()
                < 1e-6
        );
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
