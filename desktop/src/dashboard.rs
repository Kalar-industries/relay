use crate::{
    Filter, Page, Relay,
    ui::*,
    worker::{Account, Availability, Command, Credit, Provider, forecast, short_time},
};
use chrono::{DateTime, Utc};
use gpui::{prelude::*, *};

fn usable(credit: &Credit, now: DateTime<Utc>) -> bool {
    credit.count > 0
        && (credit.expires.is_empty()
            || credit
                .expires
                .parse::<DateTime<Utc>>()
                .is_ok_and(|t| t > now))
}

impl Relay {
    pub fn overview(&self, cx: &Context<Self>) -> Div {
        let now = Utc::now();
        let state = &self.state;
        let entries = state.entries();
        let issues = entries
            .iter()
            .filter(|e| e.matches(Filter::Issues, state, now))
            .count();
        let fresh = state.running && state.activity.fresh(now);
        let timers = state
            .activity
            .accounts
            .iter()
            .flat_map(|a| a.active(now))
            .count();
        let known = fresh
            && state
                .activity
                .accounts
                .iter()
                .all(|a| a.cooldowns.is_some());
        let attempts = state
            .activity
            .samples
            .iter()
            .filter(|s| now - s.at < chrono::Duration::seconds(60))
            .count();
        let summaries = Provider::ALL.into_iter().filter_map(|provider| {
            let accounts: Vec<_> = state
                .accounts
                .iter()
                .filter(|a| a.provider == provider.name())
                .collect();
            if accounts.is_empty() {
                return None;
            }
            let next = accounts
                .iter()
                .copied()
                .filter(|a| {
                    a.availability == Availability::Enabled
                        && !a.health.has_issue()
                        && state
                            .bound(&a.index)
                            .is_some_and(|i| !i.active(now).any(|t| t.account_wide()))
                })
                .max_by_key(|a| a.priority);
            let last = state
                .activity
                .samples
                .iter()
                .rev()
                .find_map(|s| accounts.iter().copied().find(|a| a.index == s.auth_index));
            let selected = next.or(last);
            let active = accounts
                .iter()
                .filter_map(|a| state.bound(&a.index))
                .flat_map(|i| i.active(now))
                .min_by_key(|t| t.retry_at);
            let mut summary = section().child(
                row()
                    .child(glyph(
                        &crate::accounts::provider_title(provider.name()),
                        VIOLET,
                    ))
                    .child(bold(
                        crate::accounts::provider_title(provider.name()),
                        15.,
                        INK,
                    ))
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
                        .child(label(title, 12., MUTED).w(px(if same { 130. } else { 82. })))
                        .child(
                            label(
                                account.map_or("—", |a| a.label.as_str()).to_owned(),
                                13.,
                                INK,
                            )
                            .flex_1()
                            .truncate(),
                        )
                        .when_some(account, |d, a| d.child(self.quota_summary(a, now))),
                );
            }
            if let Some(a) = selected
                && let Some(u) = &a.health.usage
                && let Some(at) = a.checked_at
                && u.resets_at > now
            {
                summary = summary.child(label(
                    format!(
                        "{} · {} · Resets {}",
                        if same {
                            "Weekly"
                        } else if next.is_some() {
                            "Likely next"
                        } else {
                            "Last used"
                        },
                        forecast(u.used_percent, u.resets_at, at),
                        short_time(u.resets_at)
                    ),
                    12.,
                    MUTED,
                ));
            }
            Some(summary)
        });
        let api = state.providers.iter().filter(|g| g.enabled()).count();
        let recent_key = state.activity.samples.iter().rev().find(|s| {
            state
                .activity
                .identity(&s.auth_index)
                .is_some_and(|a| a.name.is_empty())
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
            .child(
                panel()
                    .child(
                        row()
                            .p(px(16.))
                            .flex_wrap()
                            .child(bold(format!("{} accounts", entries.len()), 16., INK))
                            .child(chip(
                                format!("{issues} need attention"),
                                if issues > 0 { Tone::Warn } else { Tone::Good },
                            ))
                            .child(div().flex_1())
                            .child(button(
                                "overview-accounts",
                                if issues > 0 {
                                    "Review issues"
                                } else {
                                    "Accounts"
                                },
                                "Accounts",
                                true,
                                move |v, w, cx| {
                                    let filter = if issues > 0 {
                                        Filter::Issues
                                    } else {
                                        Filter::All
                                    };
                                    v.select_filter(filter, cx);
                                    v.navigate(Page::Accounts, w, cx)
                                },
                                cx,
                            )),
                    )
                    .children(summaries)
                    .when(!state.providers.is_empty(), |d| {
                        d.child(
                            section().child(
                                row()
                                    .child(bold("API providers", 14., INK))
                                    .child(label(format!("{api} enabled"), 12., MUTED))
                                    .when_some(recent_key, |d, s| {
                                        d.child(
                                            label(
                                                format!(
                                                    "Last used · {}",
                                                    state.route_name(&s.auth_index)
                                                ),
                                                12.,
                                                INK,
                                            )
                                            .flex_1()
                                            .truncate(),
                                        )
                                    }),
                            ),
                        )
                    })
                    .when(entries.is_empty(), |d| {
                        d.child(section().child(label(
                            if state.running {
                                "Add a sign-in or API provider in Accounts."
                            } else {
                                "OAuth accounts load while the proxy runs."
                            },
                            13.,
                            MUTED,
                        )))
                    }),
            )
            .child(
                panel().child(
                    row()
                        .flex_wrap()
                        .p(px(16.))
                        .child(bold(
                            if fresh {
                                format!("{attempts} attempts · 60s")
                            } else if state.running {
                                "Activity unavailable".into()
                            } else {
                                "Activity paused".into()
                            },
                            14.,
                            INK,
                        ))
                        .when(state.running, |d| {
                            d.child(chip(
                                if known {
                                    format!("{timers} cooldowns")
                                } else {
                                    "Cooldowns unknown".into()
                                },
                                if known && timers > 0 {
                                    Tone::Warn
                                } else {
                                    Tone::Quiet
                                },
                            ))
                        })
                        .child(div().flex_1())
                        .child(button(
                            "overview-routing",
                            "Live routing",
                            "Live routing",
                            true,
                            |v, w, cx| v.navigate(Page::Routing, w, cx),
                            cx,
                        )),
                ),
            )
    }

    fn quota_summary(&self, a: &Account, now: DateTime<Utc>) -> Div {
        let quota = a
            .health
            .usage
            .as_ref()
            .filter(|u| u.resets_at > now)
            .map_or("Quota unknown".into(), |u| {
                format!("{:.0}% left", 100. - u.used_percent)
            });
        let resets = self
            .state
            .credits
            .get(&a.index)
            .filter(|c| {
                c.known
                    && c.identity == a.identity
                    && self
                        .state
                        .bound(&a.index)
                        .is_some_and(|i| i.identity == a.identity && !i.disabled)
            })
            .map(|c| {
                c.credits
                    .iter()
                    .filter(|r| usable(r, now))
                    .fold(0i64, |n, r| n.saturating_add(r.count))
            });
        row().child(bold(quota, 12., VIOLET)).child(
            label(
                match resets {
                    None => "Resets unknown".into(),
                    Some(1) => "1 reset".into(),
                    Some(n) => format!("{n} resets"),
                },
                12.,
                MUTED,
            )
            .w(px(98.)),
        )
    }
    pub fn oauth_controls(&self, a: &Account, cx: &Context<Self>) -> Div {
        let enabled = self.state.running
            && !self.state.busy
            && self
                .state
                .bound(&a.index)
                .is_some_and(|i| !a.identity.is_empty() && i.identity == a.identity);
        let mut controls = row().flex_wrap().gap(px(6.));
        for (title, action, value) in [
            ("Edit label", "label", "".to_string()),
            ("Delete", "delete", a.name.clone()),
        ] {
            let account = a.clone();
            let detail = if action == "delete" {
                "Delete only this Relay sign-in. Sign in again to restore access."
            } else {
                "Change the label for this Relay sign-in."
            };
            controls = controls.child(button(
                action,
                title,
                "",
                enabled,
                move |v, window, cx| {
                    let command = Command::AccountAction {
                        index: account.index.clone(),
                        identity: account.identity.clone(),
                        action: action.into(),
                        value: value.clone(),
                    };
                    v.open_action(
                        format!("{title} · {}", account.label),
                        detail.into(),
                        account.name.clone(),
                        command,
                        window,
                        cx,
                    );
                },
                cx,
            ));
        }
        if let Some(provider) = Provider::parse(&a.provider) {
            let account = a.clone();
            let detail = "Sign in with this same account in the browser. A different account creates another sign-in.";
            controls = controls.child(button(
                "relink",
                "Relink",
                "",
                enabled,
                move |v, w, cx| {
                    v.open_action(
                        format!("Relink {}", account.label),
                        detail.into(),
                        String::new(),
                        Command::Login(provider),
                        w,
                        cx,
                    )
                },
                cx,
            ));
        }
        let check_index = a.index.clone();
        controls = controls.child(button(
            "oauth-check",
            "Check quota / health",
            "",
            enabled && a.availability == Availability::Enabled,
            move |v, _, cx| v.send(Command::CheckAccounts(Some(check_index.clone())), cx),
            cx,
        ));
        let mut content = stack()
            .gap(px(9.))
            .child(controls)
            .when_some(a.checked_at, |d, at| {
                d.child(label(format!("Checked {}", short_time(at)), 12., MUTED))
                    .when_some(a.health.usage.as_ref(), |d, u| {
                        d.child(label(
                            if u.resets_at > Utc::now() {
                                format!(
                                    "{:.1}% left · {}",
                                    100. - u.used_percent,
                                    forecast(u.used_percent, u.resets_at, at)
                                )
                            } else {
                                "Reset reached. Check quota again.".into()
                            },
                            12.,
                            MUTED,
                        ))
                    })
            })
            .when_some(self.state.checks.get(&a.index), |d, n| {
                d.child(label(n.clone(), 12., MUTED))
            })
            .child(label(
                match a.five_hour {
                    Some(w) if w.resets_at <= chrono::Utc::now() => {
                        "5-hour reset reached; check quota again".into()
                    }
                    Some(w) => format!(
                        "5-hour: {:.1}% remaining · reset {}",
                        100. - w.used_percent,
                        short_time(w.resets_at)
                    ),
                    None => "5-hour quota unknown; select Check quota / health".into(),
                },
                12.,
                MUTED,
            ));
        if let Some(credits) = self
            .state
            .credits
            .get(&a.index)
            .filter(|c| c.known && enabled && c.identity == a.identity)
        {
            content = content.child(label(
                format!(
                    "Usable reset credits: {}",
                    credits
                        .credits
                        .iter()
                        .filter(|c| usable(c, Utc::now()))
                        .fold(0_i64, |sum, c| sum.saturating_add(c.count))
                ),
                13.,
                INK,
            ));
            for (i, credit) in credits
                .credits
                .iter()
                .filter(|c| usable(c, Utc::now()))
                .enumerate()
            {
                let account = a.clone();
                let credit = credit.clone();
                let detail = format!(
                    "Use one {} from grant {} for {} ({})? {} available. Expiry: {}. This changes the provider quota and cannot be undone.",
                    credit.label,
                    credit.id,
                    a.label,
                    a.name,
                    credit.count,
                    if credit.expires.is_empty() {
                        "not reported"
                    } else {
                        &credit.expires
                    }
                );
                content = content.child(button(
                    ("redeem", i),
                    format!("Redeem {}", credit.label),
                    "",
                    enabled
                        && a.availability == Availability::Enabled
                        && credits.redeemable
                        && credit.count > 0,
                    move |v, w, cx| {
                        v.open_action(
                            format!("Confirm reset for {}", account.label),
                            detail.clone(),
                            account.name.clone(),
                            Command::Redeem {
                                index: account.index.clone(),
                                identity: account.identity.clone(),
                                credit: credit.clone(),
                            },
                            w,
                            cx,
                        )
                    },
                    cx,
                ));
            }
        } else {
            content = content.child(label(
                "Provider reset credits unknown. Billing balances are not reset credits.",
                12.,
                MUTED,
            ));
        }
        if a.provider == "claude" {
            let account = a.clone();
            let detail = "Open claude.ai/settings/usage. Verify the account in the browser before using a reset. Relay sends no credentials to the browser.";
            content = content.child(button(
                "usage-page",
                "Open official Usage page",
                "",
                enabled,
                move |v, w, cx| {
                    let command = Command::OpenUsage {
                        index: account.index.clone(),
                        identity: account.identity.clone(),
                    };
                    v.open_action(
                        format!("Usage page for {}", account.label),
                        detail.into(),
                        String::new(),
                        command,
                        w,
                        cx,
                    )
                },
                cx,
            ));
        }
        content
    }
}
