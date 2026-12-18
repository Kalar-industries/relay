use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};

use crate::accounts::{Entry, ResetState};
use crate::worker::{Account, Availability, Provider, QuotaPoint, Snapshot};

const WEEK: Duration = Duration::days(7);
const EMPTY: f64 = 0.001;
const MIN_BURN: f64 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PaceSource {
    Recent,
    CycleAvg,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BurnPace {
    pub per_hour: f64,
    pub source: PaceSource,
}

/// A span of the next 7 days, as fractions of that week.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub start_frac: f32,
    pub end_frac: f32,
    pub blocked: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RestockTick {
    pub at: DateTime<Utc>,
    pub frac: f32,
    pub label: String,
    pub ends_gap: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    OutNow {
        back_at: DateTime<Utc>,
        restock_account: String,
    },
    GapAhead {
        out_at: DateTime<Utc>,
        back_at: DateTime<Utc>,
        restock_account: String,
        within_week: bool,
    },
    Covered {
        next_restock_at: DateTime<Utc>,
        next_restock_account: String,
        sustainable_per_hour: f64,
    },
    Idle {
        next_restock_at: DateTime<Utc>,
        next_restock_account: String,
    },
    Unchecked,
}

/// The weekly quota of every usable account of one provider pool, forecast as
/// one stack that Relay drains in fill-first order.
#[derive(Clone, Debug, PartialEq)]
pub struct Runway {
    pub provider: Provider,
    pub pool: String,
    pub stacked_count: usize,
    pub known_count: usize,
    pub unknown_count: usize,
    pub total_remaining_pct: f64,
    pub banked_resets: i64,
    pub pace: Option<BurnPace>,
    pub outcome: Outcome,
    pub segments: Vec<Segment>,
    pub ticks: Vec<RestockTick>,
    pub click_key: Option<String>,
}

#[derive(Clone, Copy)]
struct Weekly {
    used_percent: f64,
    resets_at: DateTime<Utc>,
}

struct Member<'a> {
    account: &'a Account,
    weekly: Option<Weekly>,
}

pub fn forecast(state: &Snapshot, now: DateTime<Utc>) -> Vec<Runway> {
    if !state.running {
        return Vec::new();
    }
    stacks(state, now)
        .into_iter()
        .map(|(provider, pool, members)| Runway::new(state, provider, pool, &members, now))
        .collect()
}

fn stacks(state: &Snapshot, now: DateTime<Utc>) -> Vec<(Provider, String, Vec<Member<'_>>)> {
    let weekly = |used_percent: f64, resets_at: DateTime<Utc>| {
        (resets_at > now && used_percent.is_finite()).then_some(Weekly {
            used_percent,
            resets_at,
        })
    };
    let mut stacks = Vec::new();
    for provider in Provider::ALL {
        let accounts: Vec<_> = state
            .accounts
            .iter()
            .filter(|a| {
                a.provider == provider.name()
                    && a.availability == Availability::Enabled
                    && !a.health.auth.failed()
            })
            .collect();
        if accounts.is_empty() {
            continue;
        }
        let pools: Vec<Option<&str>> = match provider {
            Provider::Antigravity => {
                let mut names: Vec<_> = Vec::new();
                for s in accounts.iter().flat_map(|a| &a.additional.scoped) {
                    if !names.contains(&Some(s.name.as_str())) {
                        names.push(Some(s.name.as_str()));
                    }
                }
                if names.is_empty() { vec![None] } else { names }
            }
            Provider::Claude | Provider::Codex => vec![Some("")],
        };
        for pool in pools {
            let members = accounts
                .iter()
                .map(|&account| Member {
                    account,
                    weekly: match (provider, pool) {
                        (_, None) => None,
                        (Provider::Antigravity, Some(name)) => account
                            .additional
                            .scoped
                            .iter()
                            .find(|s| s.name == name)
                            .and_then(|s| weekly(s.window.used_percent, s.window.resets_at)),
                        (_, Some(_)) => account
                            .health
                            .usage
                            .as_ref()
                            .and_then(|u| weekly(u.used_percent, u.resets_at)),
                    },
                })
                .collect();
            stacks.push((provider, pool.unwrap_or_default().to_owned(), members));
        }
    }
    stacks
}

impl Runway {
    fn new(
        state: &Snapshot,
        provider: Provider,
        pool: String,
        members: &[Member],
        now: DateTime<Utc>,
    ) -> Self {
        let known: Vec<_> = members
            .iter()
            .filter_map(|m| Some((m.account, m.weekly?)))
            .collect();
        let windows: Vec<_> = known.iter().map(|&(_, w)| w).collect();
        let pace = recent_pace(state.quota_history.points(), provider, &pool, now)
            .or_else(|| cycle_pace(&windows, now));
        let banked_resets = if provider.has_weekly_quota() {
            members
                .iter()
                .map(|m| match ResetState::new(state, m.account, now) {
                    ResetState::Available { total, .. } => total,
                    _ => 0,
                })
                .fold(0_i64, i64::saturating_add)
        } else {
            0
        };
        let mut runway = Runway {
            provider,
            pool,
            stacked_count: members.len(),
            known_count: known.len(),
            unknown_count: members.len() - known.len(),
            total_remaining_pct: windows.iter().map(|w| remaining(w.used_percent)).sum(),
            banked_resets,
            pace,
            outcome: Outcome::Unchecked,
            segments: Vec::new(),
            ticks: Vec::new(),
            click_key: members
                .iter()
                .find(|m| m.weekly.is_none())
                .map(|m| Entry::OAuth(m.account).key()),
        };
        let mut slots: Vec<_> = known
            .iter()
            .map(|&(a, w)| Slot {
                label: a.label.clone(),
                key: Entry::OAuth(a).key(),
                rem: remaining(w.used_percent),
                next_reset: w.resets_at,
            })
            .collect();
        slots.sort_by(Slot::order);
        let Some(next) = slots.first() else {
            return runway;
        };
        let per_hour = pace.map_or(0., |p| p.per_hour);
        let line = simulate(slots.clone(), per_hour, now);
        let (outcome, click_key) = match line.gap {
            Some(gap) if gap.out_at == now && runway.unknown_count > 0 => {
                return runway;
            }
            Some(gap) if gap.out_at == now => (
                Outcome::OutNow {
                    back_at: gap.back_at,
                    restock_account: gap.label,
                },
                gap.key,
            ),
            Some(gap) => (
                Outcome::GapAhead {
                    out_at: gap.out_at,
                    back_at: gap.back_at,
                    restock_account: gap.label,
                    within_week: gap.out_at < now + WEEK,
                },
                gap.key,
            ),
            None if per_hour <= 0. => (
                Outcome::Idle {
                    next_restock_at: next.next_reset,
                    next_restock_account: next.label.clone(),
                },
                next.key.clone(),
            ),
            None => (
                Outcome::Covered {
                    next_restock_at: next.next_reset,
                    next_restock_account: next.label.clone(),
                    sustainable_per_hour: capacity(&slots, per_hour, now),
                },
                slots
                    .iter()
                    .find(|s| s.rem > EMPTY)
                    .unwrap_or(next)
                    .key
                    .clone(),
            ),
        };
        runway.outcome = outcome;
        runway.click_key = Some(click_key);
        runway.segments = line.segments;
        runway.ticks = line.ticks;
        runway
    }
}

fn remaining(used_percent: f64) -> f64 {
    (100. - used_percent).clamp(0., 100.)
}

fn hours(span: Duration) -> f64 {
    span.num_seconds() as f64 / 3600.
}

/// Burn observed in the quota history: per-account increases, plus the usage
/// already spent in a new cycle after a rollover.
fn recent_pace(
    points: &[QuotaPoint],
    provider: Provider,
    pool: &str,
    now: DateTime<Utc>,
) -> Option<BurnPace> {
    let observed = |window: i64| {
        let mut series: BTreeMap<&str, Vec<&QuotaPoint>> = BTreeMap::new();
        for p in points.iter().filter(|p| {
            p.provider == provider.name()
                && p.pool == pool
                && p.at <= now
                && p.at >= now - Duration::hours(window)
        }) {
            series.entry(&p.account).or_default().push(p);
        }
        let mut delta = 0.;
        for samples in series.values_mut() {
            samples.sort_by_key(|p| p.at);
            for pair in samples.windows(2) {
                let (prev, next) = (pair[0], pair[1]);
                let shift = (next.resets_at - prev.resets_at).num_seconds();
                if shift.abs() <= 3600 {
                    delta += (next.used_percent - prev.used_percent).max(0.);
                } else if shift > 3600 {
                    delta += next.used_percent.max(0.);
                }
            }
        }
        let times = series.values().flatten().map(|p| p.at);
        let span = times
            .clone()
            .max()
            .zip(times.min())
            .map_or(0., |(last, first)| hours(last - first));
        (delta, span)
    };
    let (mut delta, mut span) = observed(6);
    if delta < MIN_BURN {
        (delta, span) = observed(24);
    }
    (span >= 0.5 && delta >= MIN_BURN).then(|| BurnPace {
        per_hour: delta / span,
        source: PaceSource::Recent,
    })
}

/// The steepest average burn over the cycles that started most recently. A
/// stack drains one account after another, so the newest cycles show the
/// current pace better than the whole week does.
fn cycle_pace(windows: &[Weekly], now: DateTime<Utc>) -> Option<BurnPace> {
    let spent: Vec<_> = windows
        .iter()
        .filter(|w| w.used_percent > 0.)
        .map(|w| {
            let elapsed = (168. - hours(w.resets_at - now)).clamp(1., 168.);
            (elapsed, w.used_percent)
        })
        .collect();
    spent
        .iter()
        .map(|&(since, _)| {
            let used: f64 = spent
                .iter()
                .filter(|&&(elapsed, _)| elapsed <= since)
                .map(|&(_, used)| used)
                .sum();
            used / since
        })
        .max_by(f64::total_cmp)
        .filter(|&per_hour| per_hour > 0.)
        .map(|per_hour| BurnPace {
            per_hour,
            source: PaceSource::CycleAvg,
        })
}

#[derive(Clone)]
struct Slot {
    label: String,
    key: String,
    rem: f64,
    next_reset: DateTime<Utc>,
}

impl Slot {
    fn order(a: &Slot, b: &Slot) -> std::cmp::Ordering {
        a.next_reset
            .cmp(&b.next_reset)
            .then_with(|| a.label.cmp(&b.label))
    }
}

struct Gap {
    out_at: DateTime<Utc>,
    back_at: DateTime<Utc>,
    label: String,
    key: String,
}

struct Timeline {
    now: DateTime<Utc>,
    gap: Option<Gap>,
    segments: Vec<Segment>,
    ticks: Vec<RestockTick>,
}

impl Timeline {
    fn frac(&self, at: DateTime<Utc>) -> f32 {
        (hours(at - self.now) / hours(WEEK)).clamp(0., 1.) as f32
    }

    fn segment(&mut self, from: DateTime<Utc>, to: DateTime<Utc>, blocked: bool) {
        let (start_frac, end_frac) = (self.frac(from), self.frac(to));
        if end_frac <= start_frac {
            return;
        }
        match self.segments.last_mut() {
            Some(last) if last.blocked == blocked && last.end_frac >= start_frac => {
                last.end_frac = end_frac
            }
            _ => self.segments.push(Segment {
                start_frac,
                end_frac,
                blocked,
            }),
        }
    }

    fn restock(&mut self, slots: &mut [Slot], at: DateTime<Utc>, ends_gap: bool) {
        for slot in slots.iter_mut().filter(|s| s.next_reset == at) {
            if at <= self.now + WEEK {
                self.ticks.push(RestockTick {
                    at,
                    frac: self.frac(at),
                    label: slot.label.clone(),
                    ends_gap,
                });
            }
            slot.rem = 100.;
            slot.next_reset += WEEK;
        }
        slots.sort_by(Slot::order);
    }
}

/// Event-driven forecast over 14 days: burn at a steady pace, drain the account
/// that resets soonest first, and refill each account to 100% when it resets.
/// `slots` must be sorted by `Slot::order`.
fn simulate(mut slots: Vec<Slot>, per_hour: f64, now: DateTime<Utc>) -> Timeline {
    let horizon = now + WEEK * 2;
    let mut line = Timeline {
        now,
        gap: None,
        segments: Vec::new(),
        ticks: Vec::new(),
    };
    let mut t = now;
    while t < horizon && !slots.is_empty() {
        let total: f64 = slots.iter().map(|s| s.rem).sum();
        let next = &slots[0];
        let t_next = next.next_reset;
        if total <= EMPTY {
            if line.gap.is_none() {
                line.gap = Some(Gap {
                    out_at: t,
                    back_at: t_next,
                    label: next.label.clone(),
                    key: next.key.clone(),
                });
            }
            line.segment(t, t_next, true);
            t = t_next;
            line.restock(&mut slots, t, true);
            continue;
        }
        let empty_at = Some(total / per_hour)
            .filter(|h| per_hour > 0. && *h < hours(WEEK * 3))
            .map(|h| t + Duration::seconds((h * 3600.).round() as i64))
            .filter(|&at| at < t_next && at < horizon);
        if let Some(empty_at) = empty_at {
            line.segment(t, empty_at, false);
            slots.iter_mut().for_each(|s| s.rem = 0.);
            t = empty_at;
            continue;
        }
        let end = t_next.min(horizon);
        line.segment(t, end, false);
        let mut burn = per_hour * hours(end - t);
        for slot in &mut slots {
            let take = burn.min(slot.rem);
            slot.rem -= take;
            burn -= take;
        }
        t = end;
        if t == t_next {
            line.restock(&mut slots, t, false);
        }
    }
    line
}

/// The fastest steady burn the stack covers for the whole forecast.
fn capacity(slots: &[Slot], covered: f64, now: DateTime<Utc>) -> f64 {
    let supply: f64 = slots.iter().map(|s| s.rem + 200.).sum();
    let (mut lo, mut hi) = (covered, supply / hours(WEEK * 2) + 0.01);
    for _ in 0..32 {
        let mid = (lo + hi) / 2.;
        if simulate(slots.to_vec(), mid, now).gap.is_none() {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{Check, Health, QuotaHistory};
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, 0).unwrap()
    }

    fn at(h: f64) -> DateTime<Utc> {
        now() + Duration::seconds((h * 3600.).round() as i64)
    }

    fn frac(h: f64) -> f32 {
        (h / 168.) as f32
    }

    fn account(name: &str, provider: &str, weekly: Option<(f64, f64)>) -> Account {
        let mut a = Account {
            index: name.into(),
            identity: String::new(),
            additional: Default::default(),
            checked_at: None,
            name: format!("{name}.json"),
            label: name.into(),
            provider: provider.into(),
            priority: 0,
            availability: Availability::Enabled,
            health: Health {
                auth: Check::Ok,
                quota: Check::Ok,
                usage: None,
            },
        };
        a.health.usage = weekly.map(|(used, resets_in)| crate::worker::Usage {
            used_percent: used,
            resets_at: at(resets_in),
        });
        a
    }

    fn claude(name: &str, used: f64, resets_in: f64) -> Account {
        account(name, "claude", Some((used, resets_in)))
    }

    fn pool(a: &mut Account, name: &str, used: f64, resets_in: f64) {
        a.additional.scoped.push(crate::worker::NamedWindow {
            name: name.into(),
            window: crate::worker::Window {
                used_percent: used,
                resets_at: at(resets_in),
                exhausted: used >= 100.,
            },
        });
    }

    fn point(
        provider: &str,
        pool: &str,
        account: &str,
        ago: f64,
        used: f64,
        resets_in: f64,
    ) -> QuotaPoint {
        QuotaPoint {
            at: at(-ago),
            provider: provider.into(),
            pool: pool.into(),
            account: account.into(),
            used_percent: used,
            resets_at: at(resets_in),
        }
    }

    /// History that shows a steady burn of `per_hour` over the last 5 hours.
    fn burning(provider: &str, pool: &str, per_hour: f64) -> Vec<QuotaPoint> {
        vec![
            point(provider, pool, "observer", 5., 0., 100.),
            point(provider, pool, "observer", 0., 5. * per_hour, 100.),
        ]
    }

    fn state(accounts: Vec<Account>, history: Vec<QuotaPoint>) -> Snapshot {
        Snapshot {
            running: true,
            accounts,
            quota_history: QuotaHistory::from(history),
            ..Snapshot::default()
        }
    }

    fn only(state: &Snapshot) -> Runway {
        let mut runways = forecast(state, now());
        assert_eq!(runways.len(), 1, "{runways:?}");
        runways.remove(0)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn cycle_average_finds_the_steepest_recent_spike_across_stacked_accounts() {
        let runway = only(&state(
            vec![
                claude("fresh", 30., 158.),
                claude("spent", 100., 68.),
                claude("idle", 0., 20.),
            ],
            vec![],
        ));
        assert_eq!(
            runway.pace,
            Some(BurnPace {
                per_hour: 3.,
                source: PaceSource::CycleAvg
            })
        );
        assert_eq!(runway.total_remaining_pct, 170.);

        let calm = only(&state(
            vec![claude("a", 5., 158.), claude("b", 100., 68.)],
            vec![],
        ));
        assert!(close(calm.pace.unwrap().per_hour, 1.05), "{calm:?}");

        let just_reset = only(&state(vec![claude("a", 2., 167.9)], vec![]));
        assert!(close(just_reset.pace.unwrap().per_hour, 2.));
    }

    #[test]
    fn recent_pace_sums_increases_and_rollovers_across_accounts() {
        let history = vec![
            point("claude", "", "a", 2., 10., 50.),
            point("claude", "", "a", 1., 14., 50.),
            point("claude", "", "a", 0.5, 13., 50.2),
            point("claude", "", "a", 0., 15., 50.),
            point("claude", "", "b", 1.5, 90., 1.),
            point("claude", "", "b", 0., 2., 168.),
            point("codex", "", "c", 1., 0., 50.),
            point("codex", "", "c", 0., 90., 50.),
        ];
        let runway = only(&state(vec![claude("a", 15., 50.)], history));
        let pace = runway.pace.unwrap();
        assert_eq!(pace.source, PaceSource::Recent);
        assert!(close(pace.per_hour, (4. + 2. + 2.) / 2.), "{pace:?}");
    }

    #[test]
    fn recent_pace_widens_to_a_day_and_falls_back_to_cycle_average() {
        let slow = vec![
            point("claude", "", "a", 20., 10., 50.),
            point("claude", "", "a", 5., 11., 50.),
            point("claude", "", "a", 0., 12., 50.),
        ];
        let pace = only(&state(vec![claude("a", 12., 50.)], slow))
            .pace
            .unwrap();
        assert_eq!(pace.source, PaceSource::Recent);
        assert!(close(pace.per_hour, 2. / 20.));

        let brief = vec![
            point("claude", "", "a", 0.4, 10., 50.),
            point("claude", "", "a", 0., 20., 50.),
        ];
        let pace = only(&state(vec![claude("a", 20., 50.)], brief))
            .pace
            .unwrap();
        assert_eq!(pace.source, PaceSource::CycleAvg);
        assert!(close(pace.per_hour, 20. / 118.));

        let other_pool = burning("antigravity", "Gemini", 3.);
        let pace = only(&state(vec![claude("a", 20., 50.)], other_pool)).pace;
        assert_eq!(pace.unwrap().source, PaceSource::CycleAvg);
    }

    #[test]
    fn out_now_names_the_first_account_to_restock() {
        let runway = only(&state(
            vec![
                claude("zed", 100., 5.),
                claude("amy", 100., 5.),
                claude("bob", 100., 30.),
            ],
            vec![],
        ));
        assert_eq!(
            runway.outcome,
            Outcome::OutNow {
                back_at: at(5.),
                restock_account: "amy".into()
            }
        );
        assert_eq!(runway.click_key.as_deref(), Some("oauth:amy.json"));
        assert_eq!(runway.total_remaining_pct, 0.);
        assert_eq!(
            runway.segments[0],
            Segment {
                start_frac: 0.,
                end_frac: frac(5.),
                blocked: true
            }
        );
        let ticks: Vec<_> = runway
            .ticks
            .iter()
            .map(|t| (t.label.as_str(), t.ends_gap))
            .collect();
        assert_eq!(&ticks[..2], [("amy", true), ("zed", true)]);
    }

    #[test]
    fn gap_ahead_when_the_stack_runs_dry_before_the_next_restock() {
        let runway = only(&state(
            vec![claude("a", 80., 100.), claude("b", 90., 50.)],
            burning("claude", "", 1.),
        ));
        assert_eq!(
            runway.outcome,
            Outcome::GapAhead {
                out_at: at(30.),
                back_at: at(50.),
                restock_account: "b".into(),
                within_week: true,
            }
        );
        assert_eq!(runway.click_key.as_deref(), Some("oauth:b.json"));
        assert_eq!(
            runway.segments,
            [
                Segment {
                    start_frac: 0.,
                    end_frac: frac(30.),
                    blocked: false
                },
                Segment {
                    start_frac: frac(30.),
                    end_frac: frac(50.),
                    blocked: true
                },
                Segment {
                    start_frac: frac(50.),
                    end_frac: 1.,
                    blocked: false
                },
            ]
        );
        assert_eq!(
            runway.ticks,
            [
                RestockTick {
                    at: at(50.),
                    frac: frac(50.),
                    label: "b".into(),
                    ends_gap: true
                },
                RestockTick {
                    at: at(100.),
                    frac: frac(100.),
                    label: "a".into(),
                    ends_gap: false
                },
            ]
        );
    }

    #[test]
    fn gap_ahead_after_surviving_a_restock() {
        let runway = only(&state(
            vec![claude("a", 70., 20.), claude("b", 100., 140.)],
            burning("claude", "", 1.),
        ));
        assert_eq!(
            runway.outcome,
            Outcome::GapAhead {
                out_at: at(120.),
                back_at: at(140.),
                restock_account: "b".into(),
                within_week: true,
            }
        );
        let blocked: Vec<_> = runway.segments.iter().filter(|s| s.blocked).collect();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].start_frac, frac(120.));
        let ticks: Vec<_> = runway
            .ticks
            .iter()
            .map(|t| (t.label.as_str(), t.ends_gap))
            .collect();
        assert_eq!(ticks, [("a", false), ("b", true)]);

        let late = only(&state(
            vec![claude("a", 0., 24.)],
            burning("claude", "", 0.62),
        ));
        let Outcome::GapAhead {
            out_at,
            within_week,
            ..
        } = late.outcome
        else {
            panic!("{late:?}")
        };
        assert!(!within_week);
        assert!(out_at > at(168.) && out_at < at(192.));
        assert!(late.segments.iter().all(|s| !s.blocked));
    }

    #[test]
    fn covered_survives_two_weeks_of_staggered_restocks() {
        let runway = only(&state(
            vec![claude("a", 50., 30.), claude("b", 20., 100.)],
            burning("claude", "", 0.5),
        ));
        let Outcome::Covered {
            next_restock_at,
            ref next_restock_account,
            sustainable_per_hour,
        } = runway.outcome
        else {
            panic!("{runway:?}")
        };
        assert_eq!(next_restock_at, at(30.));
        assert_eq!(next_restock_account, "a");
        assert!(
            sustainable_per_hour > 0.5 && sustainable_per_hour < 530. / 336.,
            "{sustainable_per_hour}"
        );
        assert_eq!(
            runway.segments,
            [Segment {
                start_frac: 0.,
                end_frac: 1.,
                blocked: false
            }]
        );
        assert!(runway.ticks.iter().all(|t| !t.ends_gap));
        assert_eq!(runway.ticks.len(), 2);
        assert_eq!(runway.click_key.as_deref(), Some("oauth:a.json"));

        let faster = only(&state(
            vec![claude("a", 50., 30.), claude("b", 20., 100.)],
            burning("claude", "", sustainable_per_hour * 1.02),
        ));
        assert!(
            matches!(faster.outcome, Outcome::GapAhead { .. }),
            "{faster:?}"
        );
    }

    #[test]
    fn idle_without_any_burn() {
        let runway = only(&state(
            vec![claude("a", 0., 30.), claude("b", 0., 10.)],
            vec![],
        ));
        assert_eq!(runway.pace, None);
        assert_eq!(
            runway.outcome,
            Outcome::Idle {
                next_restock_at: at(10.),
                next_restock_account: "b".into()
            }
        );
    }

    #[test]
    fn unknown_accounts_never_read_as_out_now() {
        let unchecked = only(&state(vec![account("a", "codex", None)], vec![]));
        assert_eq!(unchecked.outcome, Outcome::Unchecked);
        assert_eq!((unchecked.known_count, unchecked.unknown_count), (0, 1));
        assert_eq!(unchecked.click_key.as_deref(), Some("oauth:a.json"));

        let partial = only(&state(
            vec![claude("spent", 100., 30.), account("new", "claude", None)],
            vec![],
        ));
        assert_eq!(partial.outcome, Outcome::Unchecked);
        assert_eq!(
            (
                partial.stacked_count,
                partial.known_count,
                partial.unknown_count
            ),
            (2, 1, 1)
        );
        assert!(partial.segments.is_empty());

        let expired = only(&state(vec![claude("old", 10., -1.)], vec![]));
        assert_eq!(expired.outcome, Outcome::Unchecked);
    }

    #[test]
    fn disabled_and_rejected_accounts_leave_the_stack() {
        let mut off = claude("off", 10., 30.);
        off.availability = Availability::Disabled;
        let mut rejected = claude("rejected", 10., 30.);
        rejected.health.auth = Check::Failed(crate::worker::AuthFailure::Rejected);
        let runway = only(&state(vec![off, rejected, claude("on", 10., 30.)], vec![]));
        assert_eq!(runway.stacked_count, 1);
        assert_eq!(runway.total_remaining_pct, 90.);
        assert!(forecast(&state(vec![], vec![]), now()).is_empty());
    }

    #[test]
    fn antigravity_pools_forecast_independently() {
        let mut gemini = account("g", "antigravity", Some((50., 60.)));
        pool(&mut gemini, "Gemini", 15., 126.);
        pool(&mut gemini, "Claude & GPT", 50., 60.);
        let mut fresh = account("f", "antigravity", None);
        pool(&mut fresh, "Gemini", 0., 160.);
        let mut history = burning("antigravity", "Claude & GPT", 1.2);
        history.extend(burning("antigravity", "Gemini", 0.4));
        let runways = forecast(&state(vec![gemini, fresh], history), now());
        let seen: Vec<_> = runways
            .iter()
            .map(|r| (r.provider, r.pool.as_str(), r.known_count, r.unknown_count))
            .collect();
        assert_eq!(
            seen,
            [
                (Provider::Antigravity, "Gemini", 2, 0),
                (Provider::Antigravity, "Claude & GPT", 1, 1),
            ]
        );
        assert!(matches!(runways[0].outcome, Outcome::Covered { .. }));
        assert_eq!(runways[0].total_remaining_pct, 185.);
        let Outcome::GapAhead {
            out_at, back_at, ..
        } = &runways[1].outcome
        else {
            panic!("{:?}", runways[1])
        };
        assert_eq!((*out_at, *back_at), (at(50. / 1.2), at(60.)));

        let unchecked = forecast(
            &state(vec![account("n", "antigravity", None)], vec![]),
            now(),
        );
        assert_eq!(unchecked.len(), 1);
        assert_eq!(
            (unchecked[0].pool.as_str(), &unchecked[0].outcome),
            ("", &Outcome::Unchecked)
        );
    }
}
