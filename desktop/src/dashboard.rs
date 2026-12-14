use crate::{
    Relay,
    accounts::ResetState,
    ui::*,
    worker::{Account, Availability, Provider},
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
}
