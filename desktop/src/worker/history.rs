use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::{Account, Availability, Provider};

const KEEP: Duration = Duration::days(7);
const MAX_POINTS: usize = 2400;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaPoint {
    #[serde(rename = "t", with = "epoch")]
    pub at: DateTime<Utc>,
    #[serde(rename = "p")]
    pub provider: String,
    #[serde(rename = "q", default)]
    pub pool: String,
    #[serde(rename = "a")]
    pub account: String,
    #[serde(rename = "u")]
    pub used_percent: f64,
    #[serde(rename = "r", with = "epoch")]
    pub resets_at: DateTime<Utc>,
}

impl QuotaPoint {
    fn same_series(&self, other: &QuotaPoint) -> bool {
        self.provider == other.provider && self.pool == other.pool && self.account == other.account
    }

    fn repeats(&self, last: &QuotaPoint) -> bool {
        self.at - last.at < Duration::minutes(5)
            && (self.used_percent - last.used_percent).abs() < 0.25
            && (self.resets_at - last.resets_at).abs() < Duration::minutes(10)
    }
}

/// Weekly quota observations, oldest first. Cloning shares the points, so each
/// snapshot sent to the UI stays cheap.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "Vec<QuotaPoint>", into = "Vec<QuotaPoint>")]
pub struct QuotaHistory {
    points: Arc<Vec<QuotaPoint>>,
}

impl From<Vec<QuotaPoint>> for QuotaHistory {
    fn from(mut points: Vec<QuotaPoint>) -> Self {
        points.retain(|p| p.used_percent.is_finite());
        points.sort_by_key(|p| p.at);
        QuotaHistory {
            points: Arc::new(points),
        }
    }
}

impl From<QuotaHistory> for Vec<QuotaPoint> {
    fn from(history: QuotaHistory) -> Self {
        Arc::unwrap_or_clone(history.points)
    }
}

impl QuotaHistory {
    pub fn points(&self) -> &[QuotaPoint] {
        &self.points
    }

    /// Records the weekly windows of every enabled, signed-in account. Returns
    /// whether the history changed.
    pub fn record_accounts(&mut self, accounts: &[Account], now: DateTime<Utc>) -> bool {
        let mut changed = self.prune(now);
        for point in accounts.iter().flat_map(|a| weekly_points(a, now)) {
            changed |= self.record(point);
        }
        if self.points.len() > MAX_POINTS {
            let extra = self.points.len() - MAX_POINTS;
            Arc::make_mut(&mut self.points).drain(..extra);
            changed = true;
        }
        changed
    }

    fn record(&mut self, point: QuotaPoint) -> bool {
        let last = self.points.iter().rev().find(|p| p.same_series(&point));
        if last.is_some_and(|last| point.repeats(last)) {
            return false;
        }
        Arc::make_mut(&mut self.points).push(point);
        true
    }

    fn prune(&mut self, now: DateTime<Utc>) -> bool {
        let stale = |p: &QuotaPoint| p.at < now - KEEP || p.at > now + Duration::minutes(5);
        if !self.points.iter().any(stale) {
            return false;
        }
        Arc::make_mut(&mut self.points).retain(|p| !stale(p));
        true
    }
}

fn weekly_points(a: &Account, now: DateTime<Utc>) -> Vec<QuotaPoint> {
    let Some(provider) = Provider::parse(&a.provider) else {
        return Vec::new();
    };
    if a.availability != Availability::Enabled || a.health.auth.failed() {
        return Vec::new();
    }
    let point = |pool: &str, used_percent: f64, resets_at| QuotaPoint {
        at: now,
        provider: provider.name().to_owned(),
        pool: pool.to_owned(),
        account: a.name.clone(),
        used_percent,
        resets_at,
    };
    let windows: Vec<_> = match provider {
        Provider::Antigravity => a
            .additional
            .scoped
            .iter()
            .map(|s| point(&s.name, s.window.used_percent, s.window.resets_at))
            .collect(),
        Provider::Claude | Provider::Codex => a
            .health
            .usage
            .iter()
            .map(|u| point("", u.used_percent, u.resets_at))
            .collect(),
    };
    windows
        .into_iter()
        .filter(|p| p.used_percent.is_finite())
        .collect()
}

mod epoch {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(at: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_i64(at.timestamp())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        let seconds = i64::deserialize(d)?;
        DateTime::from_timestamp(seconds, 0).ok_or_else(|| D::Error::custom("invalid time"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::health::{Check, Health, Usage};
    use crate::worker::priority::{AdditionalWindows, NamedWindow, Window};
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, 0).unwrap()
    }

    fn account(name: &str, provider: &str, used: Option<f64>) -> Account {
        Account {
            index: name.into(),
            identity: String::new(),
            additional: AdditionalWindows::default(),
            checked_at: None,
            name: name.into(),
            label: name.into(),
            provider: provider.into(),
            priority: 0,
            availability: Availability::Enabled,
            health: Health {
                auth: Check::Ok,
                quota: Check::Ok,
                usage: used.map(|used_percent| Usage {
                    used_percent,
                    resets_at: now() + Duration::days(3),
                }),
            },
        }
    }

    fn series(history: &QuotaHistory) -> Vec<(&str, &str, f64)> {
        history
            .points()
            .iter()
            .map(|p| (p.account.as_str(), p.pool.as_str(), p.used_percent))
            .collect()
    }

    #[test]
    fn records_weekly_windows_of_enabled_signed_in_accounts_and_antigravity_pools() {
        let mut gemini = account("agy.json", "antigravity", Some(40.));
        gemini.additional.scoped = ["Gemini", "Claude & GPT"]
            .iter()
            .zip([15., 50.])
            .map(|(name, used)| NamedWindow {
                name: (*name).into(),
                window: Window {
                    used_percent: used,
                    resets_at: now() + Duration::days(2),
                    exhausted: false,
                },
            })
            .collect();
        let mut rejected = account("rejected.json", "claude", Some(10.));
        rejected.health.auth = Check::Failed(super::super::health::AuthFailure::Rejected);
        let mut disabled = account("off.json", "codex", Some(10.));
        disabled.availability = Availability::Disabled;
        let accounts = [
            account("work.json", "claude", Some(42.)),
            account("unchecked.json", "codex", None),
            account("gateway.json", "openai-compatibility", Some(1.)),
            rejected,
            disabled,
            gemini,
        ];
        let mut history = QuotaHistory::default();
        assert!(history.record_accounts(&accounts, now()));
        assert_eq!(
            series(&history),
            [
                ("work.json", "", 42.),
                ("agy.json", "Gemini", 15.),
                ("agy.json", "Claude & GPT", 50.)
            ]
        );
        assert_eq!(history.points()[0].provider, "claude");
        assert_eq!(history.points()[1].provider, "antigravity");
    }

    #[test]
    fn dedupes_only_recent_unchanged_points() {
        let mut history = QuotaHistory::default();
        let mut work = account("work.json", "claude", Some(42.));
        assert!(history.record_accounts(std::slice::from_ref(&work), now()));
        let soon = now() + Duration::minutes(4);
        assert!(!history.record_accounts(std::slice::from_ref(&work), soon));
        work.health.usage.as_mut().unwrap().used_percent = 42.2;
        assert!(!history.record_accounts(std::slice::from_ref(&work), soon));
        work.health.usage.as_mut().unwrap().used_percent = 42.3;
        assert!(history.record_accounts(std::slice::from_ref(&work), soon));
        let later = soon + Duration::minutes(1);
        work.health.usage.as_mut().unwrap().resets_at += Duration::minutes(11);
        assert!(history.record_accounts(std::slice::from_ref(&work), later));
        let much_later = later + Duration::minutes(5);
        assert!(history.record_accounts(std::slice::from_ref(&work), much_later));
        assert_eq!(history.points().len(), 4);
    }

    #[test]
    fn prunes_week_old_points_and_caps_size() {
        let old = |hours: i64, account: &str| QuotaPoint {
            at: now() - Duration::hours(hours),
            provider: "claude".into(),
            pool: String::new(),
            account: account.into(),
            used_percent: 1.,
            resets_at: now(),
        };
        let mut history = QuotaHistory::from(vec![old(24 * 7 + 1, "a"), old(2, "b")]);
        assert!(history.record_accounts(&[], now()));
        assert_eq!(series(&history), [("b", "", 1.)]);
        assert!(!history.record_accounts(&[], now()));

        let many: Vec<_> = (0..MAX_POINTS + 50)
            .map(|i| old(1, &format!("{i}")))
            .collect();
        let mut history = QuotaHistory::from(many);
        assert!(history.record_accounts(&[account("new.json", "claude", Some(3.))], now()));
        assert_eq!(history.points().len(), MAX_POINTS);
        assert_eq!(history.points().last().unwrap().account, "new.json");
    }

    #[test]
    fn round_trips_compactly_and_rejects_garbage() {
        let mut history = QuotaHistory::default();
        history.record_accounts(&[account("work.json", "claude", Some(42.5))], now());
        let raw = serde_json::to_vec(&history).unwrap();
        assert!(raw.len() < 100, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(
            serde_json::from_slice::<QuotaHistory>(&raw).unwrap(),
            history
        );
        assert!(serde_json::from_slice::<QuotaHistory>(br#"{"t":1}"#).is_err());
    }
}
