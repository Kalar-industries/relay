use crate::{
    Relay,
    accounts::ResetState,
    ui::*,
    worker::{Account, Availability, Command, Provider, short_time},
};
use chrono::{DateTime, Utc};
use gpui::{prelude::*, *};

fn account_name(title: &'static str, name: String) -> Div {
    stack()
        .min_w_0()
        .gap(px(2.))
        .child(bold(title, 12., MUTED))
        .child(bold(name, 18., INK).truncate())
}

impl Relay {
    pub fn overview(&self) -> Div {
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
            .child(panel().child(first.border_t_0()).children(rows))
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

    pub fn account_ready(&self, a: &Account) -> bool {
        self.state.running
            && !self.state.busy
            && self
                .state
                .bound(&a.index)
                .is_some_and(|i| !a.identity.is_empty() && i.identity == a.identity)
    }

    pub fn oauth_controls(&self, a: &Account, cx: &Context<Self>) -> Div {
        let enabled = self.account_ready(a);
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
            })
            .when_some(self.state.checks.get(&a.index), |d, n| {
                d.child(label(n.clone(), 12., MUTED))
            });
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
