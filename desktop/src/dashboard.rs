use crate::{
    Relay,
    accounts::{Entry, ResetState, countdown, percent, provider_glyph, provider_title},
    ui::*,
    worker::{Account, Availability, Check, Provider, Snapshot, short_time},
};
use chrono::{DateTime, Utc};
use gpui::{prelude::*, *};
use std::cmp::Reverse;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Urgency {
    BurnFast,
    Watch,
}

impl Urgency {
    fn tone(urgency: Option<Self>) -> Tone {
        match urgency {
            Some(Urgency::BurnFast) => Tone::Bad,
            Some(Urgency::Watch) => Tone::Warn,
            None => Tone::Quiet,
        }
    }
}

fn classify(remaining_pct: f64, hours_left: f64) -> Option<Urgency> {
    if !remaining_pct.is_finite()
        || !hours_left.is_finite()
        || hours_left <= 0.
        || remaining_pct < 10.
    {
        None
    } else if hours_left <= 24. || (hours_left <= 48. && remaining_pct >= 40.) {
        Some(Urgency::BurnFast)
    } else if hours_left <= 48. || (hours_left <= 72. && remaining_pct >= 50.) {
        Some(Urgency::Watch)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoutingRole {
    ActiveNext,
    Queued(usize),
    Cooldown,
    SignInError,
    Attention,
}

impl RoutingRole {
    fn of(a: &Account, queue: &[&Account], state: &Snapshot, now: DateTime<Utc>) -> Option<Self> {
        match queue.iter().position(|q| q.name == a.name) {
            Some(0) => Some(Self::ActiveNext),
            Some(rank) => Some(Self::Queued(rank + 1)),
            None if a.health.auth.failed() => Some(Self::SignInError),
            None if cooling(state, a, now) => Some(Self::Cooldown),
            None if a.health.has_issue() => Some(Self::Attention),
            None => None,
        }
    }

    fn chip(self) -> Div {
        match self {
            Self::ActiveNext => chip("Active next", Tone::Accent),
            Self::Queued(rank) => chip(format!("Queued #{rank}"), Tone::Quiet),
            Self::Cooldown => chip("Cooldown", Tone::Warn),
            Self::SignInError => chip("Sign-in error", Tone::Bad),
            Self::Attention => chip("Attention", Tone::Bad),
        }
    }
}

fn cooling(state: &Snapshot, a: &Account, now: DateTime<Utc>) -> bool {
    state
        .bound(&a.index)
        .is_some_and(|i| i.active(now).any(|t| t.account_wide()))
}

fn queue(state: &Snapshot, provider: Provider, now: DateTime<Utc>) -> Vec<&Account> {
    let mut queue: Vec<_> = state
        .accounts
        .iter()
        .filter(|a| {
            a.provider == provider.name()
                && a.availability == Availability::Enabled
                && !a.health.has_issue()
                && state.bound(&a.index).is_some()
                && !cooling(state, a, now)
        })
        .collect();
    queue.sort_by_key(|a| (Reverse(a.priority), &a.name));
    queue
}

#[derive(Clone, Debug, PartialEq)]
struct Pool {
    scope: Option<String>,
    remaining_pct: f64,
    resets_at: DateTime<Utc>,
    urgency: Option<Urgency>,
}

impl Pool {
    fn new(
        scope: Option<&str>,
        used_percent: f64,
        resets_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        (resets_at > now && used_percent.is_finite()).then(|| {
            let remaining_pct = (100. - used_percent).clamp(0., 100.);
            Pool {
                scope: scope.map(str::to_owned),
                remaining_pct,
                resets_at,
                urgency: classify(remaining_pct, hours_until(resets_at, now)),
            }
        })
    }

    fn weekly(a: &Account, now: DateTime<Utc>) -> Option<Self> {
        let usage = a.health.usage.as_ref()?;
        Self::new(None, usage.used_percent, usage.resets_at, now)
    }

    fn name(&self) -> &str {
        self.scope.as_deref().unwrap_or("Weekly")
    }

    fn burn_per_hour(&self, now: DateTime<Utc>) -> f64 {
        self.remaining_pct / hours_until(self.resets_at, now).max(0.25)
    }
}

fn hours_until(reset: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    (reset - now).num_seconds() as f64 / 3600.
}

fn watched(a: &Account) -> Option<Provider> {
    Provider::parse(&a.provider).filter(|_| a.availability == Availability::Enabled)
}

#[derive(Clone, Debug, PartialEq)]
struct ExpiringAccount {
    key: String,
    label: String,
    provider: Provider,
    role: Option<RoutingRole>,
    urgency: Urgency,
    driver: Pool,
    others: Vec<Pool>,
}

impl ExpiringAccount {
    fn new(
        a: &Account,
        provider: Provider,
        queue: &[&Account],
        state: &Snapshot,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        let mut pools: Vec<_> = Pool::weekly(a, now)
            .filter(|_| a.additional.groups.is_empty())
            .into_iter()
            .chain(a.additional.scoped.iter().filter_map(|s| {
                Pool::new(
                    Some(&s.name),
                    s.window.used_percent,
                    s.window.resets_at,
                    now,
                )
            }))
            .collect();
        let (position, urgency) = pools
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.urgency.map(|u| (i, u)))
            .min_by_key(|&(i, u)| (u, pools[i].scope.is_some(), pools[i].resets_at))?;
        let driver = pools.remove(position);
        Some(ExpiringAccount {
            key: Entry::OAuth(a).key(),
            label: a.label.clone(),
            provider,
            role: RoutingRole::of(a, queue, state, now),
            urgency,
            driver,
            others: pools,
        })
    }
}

#[derive(Debug, Default, PartialEq)]
struct ExpiringReport {
    items: Vec<ExpiringAccount>,
    soonest_calm: Option<(String, DateTime<Utc>)>,
}

impl ExpiringReport {
    fn build(state: &Snapshot, now: DateTime<Utc>) -> Self {
        if !state.running {
            return Self::default();
        }
        let queues = Provider::ALL.map(|p| (p, queue(state, p, now)));
        let mut items: Vec<_> = state
            .accounts
            .iter()
            .filter_map(|a| {
                let provider = watched(a)?;
                let (_, queue) = queues.iter().find(|(p, _)| *p == provider)?;
                ExpiringAccount::new(a, provider, queue, state, now)
            })
            .collect();
        items.sort_by_cached_key(|i| {
            (
                i.urgency,
                i.driver.resets_at,
                Reverse((i.driver.remaining_pct * 10.).round() as i64),
                i.label.clone(),
            )
        });
        let soonest_calm = items
            .is_empty()
            .then(|| {
                state
                    .accounts
                    .iter()
                    .filter(|a| watched(a).is_some())
                    .filter_map(|a| Some((a, Pool::weekly(a, now)?)))
                    .filter(|(_, w)| w.remaining_pct >= 10.)
                    .min_by_key(|(_, w)| w.resets_at)
                    .map(|(a, w)| (a.label.clone(), w.resets_at))
            })
            .flatten();
        ExpiringReport {
            items,
            soonest_calm,
        }
    }
}

fn account_name(title: &'static str, name: String) -> Div {
    stack()
        .min_w_0()
        .gap(px(2.))
        .child(bold(title, 12., MUTED))
        .child(bold(name, 18., INK).truncate())
}

impl Relay {
    pub fn overview(&self, cx: &Context<Self>) -> Div {
        let now = Utc::now();
        let state = &self.state;
        let summaries = Provider::ALL.into_iter().filter_map(|provider| {
            let accounts: Vec<_> = state
                .accounts
                .iter()
                .filter(|a| a.provider == provider.name())
                .collect();
            if accounts.is_empty() {
                return None;
            }
            let next = queue(state, provider, now).first().copied();
            let last = state
                .activity
                .samples
                .iter()
                .rev()
                .find_map(|s| accounts.iter().copied().find(|a| a.index == s.auth_index));
            let active = accounts
                .iter()
                .filter_map(|a| state.bound(&a.index))
                .flat_map(|i| i.active(now))
                .min_by_key(|t| t.retry_at);
            let mut summary = section().child(
                row()
                    .child(provider_glyph(provider))
                    .child(bold(provider_title(provider.name()), 15., INK))
                    .child(label(format!("{} OAuth", accounts.len()), 12., MUTED))
                    .child(div().flex_1())
                    .when_some(active, |d, t| {
                        d.child(chip(format!("Cooldown · {}", t.remaining(now)), Tone::Warn))
                    }),
            );
            let same = last.zip(next).is_some_and(|(a, b)| a.index == b.index);
            let rows = if same {
                vec![("Last used · Likely next", next)]
            } else {
                vec![("Last used", last), ("Likely next", next)]
            };
            for (title, account) in rows {
                summary = summary.child(
                    row()
                        .child(
                            account_name(
                                title,
                                account.map_or("—", |a| a.label.as_str()).to_owned(),
                            )
                            .flex_1(),
                        )
                        .when_some(account, |d, a| d.child(self.quota_summary(a, now))),
                );
            }
            Some(summary)
        });
        let api_summary = (!state.providers.is_empty()).then(|| {
            let enabled = state.providers.iter().filter(|g| g.enabled()).count();
            let recent_key = state.activity.samples.iter().rev().find(|s| {
                state
                    .activity
                    .identity(&s.auth_index)
                    .is_some_and(|a| a.name.is_empty())
            });
            section()
                .child(row().child(bold("API providers", 15., INK)).child(label(
                    format!("{enabled} enabled"),
                    12.,
                    MUTED,
                )))
                .when_some(recent_key, |d, s| {
                    d.child(account_name("Last used", state.route_name(&s.auth_index)))
                })
        });
        let mut rows = summaries.chain(api_summary);
        let first = rows.next().unwrap_or_else(|| {
            section().child(label(
                if state.running {
                    "Add a sign-in or API provider in Accounts."
                } else {
                    "OAuth accounts load while the proxy runs."
                },
                13.,
                MUTED,
            ))
        });
        stack()
            .flex_shrink_0()
            .gap(px(16.))
            .when(state.error || state.config_error.is_some(), |d| {
                d.child(notice(
                    "Relay needs attention. See Settings for details.",
                    Tone::Bad,
                ))
            })
            .when_some(expiring_panel(&self.state, now, cx), |d, p| d.child(p))
            .child(panel().child(first.border_t_0()).children(rows))
    }

    fn quota_summary(&self, a: &Account, now: DateTime<Utc>) -> Div {
        let quota = a
            .health
            .usage
            .as_ref()
            .filter(|u| u.resets_at > now)
            .map(|u| format!("{:.0}% left", 100. - u.used_percent));
        if !Provider::parse(&a.provider).is_some_and(Provider::has_weekly_quota) {
            let status = match (a.health.auth, quota) {
                (Check::Failed(_), _) => "Sign in again".into(),
                (_, Some(left)) => left,
                (Check::Ok, None) => "Signed in".into(),
                (Check::Unknown(_), None) => "Not checked".into(),
            };
            return row()
                .flex_shrink_0()
                .child(bold(status, 12., VIOLET))
                .child(div().w(px(98.)));
        }
        let quota = quota.unwrap_or_else(|| "Quota unknown".into());
        row().flex_shrink_0().child(bold(quota, 12., VIOLET)).child(
            label(
                match ResetState::new(&self.state, a, now) {
                    ResetState::Unknown => "Resets unknown".into(),
                    ResetState::NoneAvailable => "0 resets".into(),
                    ResetState::Available { total: 1, .. } => "1 reset".into(),
                    ResetState::Available { total, .. } => format!("{total} resets"),
                },
                12.,
                MUTED,
            )
            .w(px(98.)),
        )
    }
}

fn expiring_panel(state: &Snapshot, now: DateTime<Utc>, cx: &Context<Relay>) -> Option<Div> {
    let report = ExpiringReport::build(state, now);
    let title = bold("Expiring soon", 15., INK);
    if report.items.is_empty() {
        let (name, resets_at) = report.soonest_calm?;
        return Some(
            panel().child(
                section().border_t_0().child(
                    row()
                        .flex_wrap()
                        .child(title)
                        .child(chip("All on pace", Tone::Good))
                        .child(div().flex_1())
                        .child(label(
                            format!("Soonest reset · {name} in {}", countdown(resets_at, now)),
                            12.,
                            MUTED,
                        )),
                ),
            ),
        );
    }
    let count = |u| report.items.iter().filter(|i| i.urgency == u).count();
    let (burn, watch) = (count(Urgency::BurnFast), count(Urgency::Watch));
    Some(
        panel().child(
            section()
                .border_t_0()
                .child(
                    row()
                        .flex_wrap()
                        .child(title)
                        .when(burn > 0, |d| {
                            d.child(chip(format!("{burn} burn fast"), Tone::Bad))
                        })
                        .when(watch > 0, |d| {
                            d.child(chip(format!("{watch} watch"), Tone::Warn))
                        })
                        .child(div().flex_1())
                        .child(label("Unused weekly quota before reset", 12., MUTED)),
                )
                .children(
                    report
                        .items
                        .into_iter()
                        .map(|item| expiring_card(item, now, cx)),
                ),
        ),
    )
}

fn expiring_card(item: ExpiringAccount, now: DateTime<Utc>, cx: &Context<Relay>) -> Stateful<Div> {
    let burn = item.urgency == Urgency::BurnFast;
    let driver = &item.driver;
    let left = match &driver.scope {
        None => format!("{}% left", percent(driver.remaining_pct)),
        Some(name) => format!("{name} · {}% left", percent(driver.remaining_pct)),
    };
    let key = item.key.clone();
    stack()
        .id(SharedString::from(item.key))
        .bg(paint(SOFT))
        .rounded(px(10.))
        .border_1()
        .border_color(paint(if burn { RED } else { LINE }))
        .px(px(14.))
        .py(px(12.))
        .gap(px(8.))
        .tab_index(0)
        .cursor_pointer()
        .hover(|s| s.bg(paint(CARD_HOVER)))
        .focus(|s| s.border_color(paint(VIOLET)))
        .on_click(cx.listener(move |v, _, window, cx| v.open_account(&key, window, cx)))
        .child(
            row()
                .flex_wrap()
                .child(provider_glyph(item.provider))
                .child(bold(item.label, 14., INK).truncate())
                .when_some(item.role, |d, role| d.child(role.chip()))
                .child(div().flex_1())
                .child(chip(
                    format!(
                        "{} · {}",
                        if burn { "Burn fast" } else { "Watch" },
                        countdown(driver.resets_at, now)
                    ),
                    Urgency::tone(Some(item.urgency)),
                )),
        )
        .child(
            row()
                .child(
                    div()
                        .flex_1()
                        .h(px(7.))
                        .rounded_full()
                        .bg(paint(if burn { RED } else { AMBER }))
                        .child(div().h_full().rounded_full().bg(paint(TRACK)).w(relative(
                            (1. - driver.remaining_pct / 100.).clamp(0., 1.) as f32,
                        ))),
                )
                .child(
                    row()
                        .flex_shrink_0()
                        .min_w(px(64.))
                        .justify_end()
                        .child(bold(left, 13., INK)),
                ),
        )
        .child(
            row()
                .flex_wrap()
                .child(label(
                    format!(
                        "Resets {} · needs ~{:.1}%/hr",
                        short_time(driver.resets_at),
                        driver.burn_per_hour(now)
                    ),
                    12.,
                    MUTED,
                ))
                .child(div().flex_1())
                .children(item.others.iter().map(|p| {
                    chip(
                        format!("{} {}% left", p.name(), percent(p.remaining_pct)),
                        Urgency::tone(p.urgency),
                    )
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::{ExpiringReport, RoutingRole, Urgency, classify};
    use crate::worker::{Account, Snapshot};
    use chrono::{DateTime, Duration, Utc};

    fn demo() -> Snapshot {
        let (commands, snapshots, handle) = crate::worker::launch(&crate::Mode::Demo);
        let state = snapshots.recv().unwrap();
        drop(commands);
        handle.join().unwrap();
        state
    }

    fn account<'a>(state: &'a mut Snapshot, name: &str) -> &'a mut Account {
        state.accounts.iter_mut().find(|a| a.name == name).unwrap()
    }

    fn weekly(state: &mut Snapshot, name: &str, left: f64, resets_at: DateTime<Utc>) {
        let template = state.accounts[0].health.usage.clone().unwrap();
        let usage = account(state, name).health.usage.get_or_insert(template);
        usage.used_percent = 100. - left;
        usage.resets_at = resets_at;
    }

    fn scoped(state: &mut Snapshot, name: &str, pool: &str, left: f64, resets_at: DateTime<Utc>) {
        let window = &mut account(state, name)
            .additional
            .scoped
            .iter_mut()
            .find(|s| s.name == pool)
            .unwrap()
            .window;
        window.used_percent = 100. - left;
        window.resets_at = resets_at;
    }

    #[test]
    fn urgency_follows_time_and_unused_quota_thresholds() {
        use Urgency::*;
        let cases = [
            (10., 24., Some(BurnFast)),
            (39.9, 24.1, Some(Watch)),
            (40., 48., Some(BurnFast)),
            (10., 48., Some(Watch)),
            (50., 72., Some(Watch)),
            (49.9, 72., None),
            (100., 72.1, None),
            (9.9, 1., None),
            (80., 0., None),
            (80., -3., None),
            (f64::NAN, 10., None),
            (80., f64::INFINITY, None),
        ];
        for (left, hours, expected) in cases {
            assert_eq!(classify(left, hours), expected, "{left}% left in {hours}h");
        }
    }

    #[test]
    fn demo_overview_flags_the_active_claude_and_gemini_pools_to_watch() {
        let state = demo();
        let report = ExpiringReport::build(&state, Utc::now());
        assert_eq!(report.items.len(), 2);
        let work = &report.items[0];
        assert_eq!(work.key, "oauth:claude-work.json");
        assert_eq!(work.urgency, Urgency::Watch);
        assert_eq!(work.role, Some(RoutingRole::ActiveNext));
        assert_eq!(work.driver.scope, None);
        assert_eq!(work.driver.remaining_pct, 58.);
        let others: Vec<_> = work.others.iter().map(|p| p.name()).collect();
        assert_eq!(others, ["Opus", "Fable"]);
        let gemini = &report.items[1];
        assert_eq!(gemini.key, "oauth:antigravity-gemini.json");
        assert_eq!(gemini.urgency, Urgency::Watch);
        assert_eq!(gemini.role, Some(RoutingRole::ActiveNext));
        assert_eq!(gemini.driver.scope.as_deref(), Some("Claude & GPT"));
        assert_eq!(gemini.driver.remaining_pct, 50.);
        let others: Vec<_> = gemini
            .others
            .iter()
            .map(|p| (p.name(), p.remaining_pct))
            .collect();
        assert_eq!(others, [("Gemini", 85.)]);
        assert_eq!(report.soonest_calm, None);
    }

    #[test]
    fn urgent_accounts_sort_by_urgency_then_reset_then_most_left() {
        let now = Utc::now();
        let mut state = demo();
        let in_hours = |h| now + Duration::hours(h);
        account(&mut state, "claude-personal.json").health =
            account(&mut state, "claude-work.json").health.clone();
        weekly(&mut state, "claude-lab.json", 50., in_hours(10));
        weekly(&mut state, "claude-work.json", 70., in_hours(30));
        weekly(&mut state, "codex-team.json", 60., in_hours(30));
        weekly(&mut state, "codex-night.json", 20., in_hours(40));
        weekly(&mut state, "claude-personal.json", 60., in_hours(70));
        weekly(&mut state, "codex-backup.json", 90., in_hours(10));
        weekly(&mut state, "codex-dev.json", 0., in_hours(10));

        let report = ExpiringReport::build(&state, now);
        let seen: Vec<_> = report
            .items
            .iter()
            .map(|i| (i.label.as_str(), i.urgency, i.role))
            .collect();
        use RoutingRole::*;
        use Urgency::*;
        assert_eq!(
            seen,
            [
                ("lab@example.com", BurnFast, Some(SignInError)),
                ("work@example.com", BurnFast, Some(ActiveNext)),
                ("team@example.com", BurnFast, Some(ActiveNext)),
                ("night@example.com", Watch, Some(Cooldown)),
                ("gemini@example.com", Watch, Some(ActiveNext)),
                ("personal@example.com", Watch, Some(Queued(2))),
            ]
        );
        assert_eq!(report.soonest_calm, None);
    }

    #[test]
    fn a_scoped_pool_expiring_soon_drives_the_card_when_weekly_is_calm_or_spent() {
        let now = Utc::now();
        let mut state = demo();
        scoped(
            &mut state,
            "claude-work.json",
            "Fable",
            83.,
            now + Duration::hours(20),
        );
        for weekly_left in [5., 90.] {
            weekly(
                &mut state,
                "claude-work.json",
                weekly_left,
                now + Duration::days(5),
            );
            let report = ExpiringReport::build(&state, now);
            let work = &report.items[0];
            assert_eq!(work.key, "oauth:claude-work.json");
            assert_eq!(work.urgency, Urgency::BurnFast);
            assert_eq!(work.driver.scope.as_deref(), Some("Fable"));
            assert_eq!(work.driver.remaining_pct, 83.);
            let others: Vec<_> = work
                .others
                .iter()
                .map(|p| (p.name(), p.remaining_pct, p.urgency))
                .collect();
            assert_eq!(others, [("Weekly", weekly_left, None), ("Opus", 37., None)]);
        }

        scoped(
            &mut state,
            "claude-work.json",
            "Fable",
            30.,
            now + Duration::hours(40),
        );
        weekly(
            &mut state,
            "claude-work.json",
            30.,
            now + Duration::hours(45),
        );
        let work = &ExpiringReport::build(&state, now).items[0];
        assert_eq!(work.urgency, Urgency::Watch);
        assert_eq!(work.driver.scope, None);
        assert_eq!(work.others[1].urgency, Some(Urgency::Watch));
    }

    #[test]
    fn calm_accounts_report_the_soonest_weekly_reset_and_a_stopped_proxy_reports_nothing() {
        let now = Utc::now();
        let mut state = demo();
        weekly(&mut state, "claude-work.json", 58., now + Duration::days(5));
        let later = now + Duration::days(5);
        weekly(&mut state, "antigravity-gemini.json", 50., later);
        scoped(
            &mut state,
            "antigravity-gemini.json",
            "Claude & GPT",
            50.,
            later,
        );
        let report = ExpiringReport::build(&state, now);
        assert!(report.items.is_empty());
        let (label, resets_at) = report.soonest_calm.unwrap();
        assert_eq!(label, "lab@example.com");
        assert_eq!(
            Some(resets_at),
            state
                .accounts
                .iter()
                .find(|a| a.label == label)
                .and_then(|a| a.health.usage.as_ref())
                .map(|u| u.resets_at)
        );

        state.running = false;
        assert_eq!(
            ExpiringReport::build(&state, now),
            ExpiringReport::default()
        );
    }
}
