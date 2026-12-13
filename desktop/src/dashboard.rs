use crate::{
    Relay,
    ui::*,
    worker::{Account, Availability, Command, Provider, forecast, short_time},
};
use gpui::{prelude::*, *};

impl Relay {
    pub fn activity_view(&self) -> Div {
        let activity = &self.state.activity;
        let routes = activity.samples.iter().rev().take(8).map(|sample| {
            let time = chrono::DateTime::parse_from_rfc3339(&sample.at)
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%H:%M:%S")
                        .to_string()
                })
                .unwrap_or_else(|_| "Unknown".into());
            row()
                .child(label(time, 12., MUTED).font_family("Menlo"))
                .child(
                    label(self.state.route_name(&sample.auth_index), 13., INK)
                        .flex_1()
                        .truncate(),
                )
                .child(label(sample.model.clone(), 12., VIOLET).flex_1().truncate())
                .child(if sample.failed {
                    chip("Failed", Tone::Bad)
                } else {
                    chip("Success", Tone::Good)
                })
        });
        panel().child(
            section()
                .child(
                    row()
                        .flex_wrap()
                        .child(bold("Live routing", 16., INK))
                        .child(div().flex_1())
                        .child(label(activity.stats(None), 12., MUTED)),
                )
                .child(label(activity.scope(), 12., MUTED))
                .child(label(
                    "Completed attempts including retries · local time · updates every 5 seconds",
                    12.,
                    MUTED,
                ))
                .when_some(self.state.activity_error.clone(), |d, e| {
                    d.child(label(e, 12., RED))
                })
                .when(activity.samples.is_empty(), |d| {
                    d.child(label("No completed requests yet.", 13., MUTED))
                })
                .children(routes),
        )
    }

    fn quota_row(&self, account: &Account, recent: bool, next: bool) -> Div {
        let now = chrono::Utc::now();
        let disabled = account.availability == Availability::Disabled;
        let available = self
            .state
            .credits
            .get(&account.index)
            .filter(|c| c.known && c.identity == account.identity)
            .map(|c| {
                c.credits
                    .iter()
                    .fold(0i64, |n, c| n.saturating_add(c.count))
            });
        let heading = row()
            .child(bold(account.label.clone(), 13., INK).flex_1().truncate())
            .when(recent, |d| d.child(chip("Last used", Tone::Brand)))
            .when(next, |d| d.child(chip("Likely next", Tone::Quiet)))
            .when(disabled, |d| d.child(chip("Disabled", Tone::Quiet)))
            .when(!disabled, |d| {
                d.child(match available {
                    Some(0) => chip("0 usable resets", Tone::Quiet),
                    Some(1) => chip("1 reset", Tone::Good),
                    Some(n) => chip(
                        format!("{n} resets"),
                        if n > 0 { Tone::Good } else { Tone::Quiet },
                    ),
                    None => chip("Resets unknown", Tone::Quiet),
                })
            });
        let result = stack().gap(px(6.)).child(heading);
        if disabled {
            return result;
        }
        let (Some(u), Some(at)) = (&account.health.usage, account.checked_at) else {
            return result.child(label(account.health.quota_text(), 12., MUTED));
        };
        if u.resets_at <= now {
            return result.child(label("Reset reached. Refresh to check quota.", 12., MUTED));
        }
        let left = ((100. - u.used_percent) / 100.).clamp(0., 1.) as f32;
        let color = if left < 0.1 {
            RED
        } else if left < 0.25 {
            0xc78726
        } else {
            VIOLET
        };
        result
            .child(
                div().rounded_full().bg(rgb(LINE)).h(px(5.)).w_full().child(
                    div()
                        .rounded_full()
                        .bg(rgb(color))
                        .h_full()
                        .w(relative(left)),
                ),
            )
            .child(label(forecast(u.used_percent, u.resets_at, at), 12., INK))
            .child(label(
                format!(
                    "Resets {} · checked {}",
                    short_time(u.resets_at),
                    short_time(at)
                ),
                11.,
                MUTED,
            ))
    }

    pub fn provider_summaries(&self) -> Div {
        let oauth = Provider::ALL.into_iter().filter_map(|provider| {
            let accounts: Vec<_> = self
                .state
                .accounts
                .iter()
                .filter(|a| a.provider == provider.name())
                .collect();
            if accounts.is_empty() {
                return None;
            }
            let next = accounts
                .iter()
                .filter(|a| a.availability == Availability::Enabled && !a.health.has_issue())
                .max_by_key(|a| a.priority)
                .map(|a| &a.index);
            let recent = self
                .state
                .activity
                .samples
                .iter()
                .rev()
                .find(|s| accounts.iter().any(|a| a.index == s.auth_index))
                .map(|s| &s.auth_index);
            let title = crate::accounts::provider_title(provider.name());
            let heading =
                row()
                    .child(bold(title, 16., INK))
                    .child(label("Weekly quota", 12., MUTED));
            Some(
                panel()
                    .child(heading.px(px(18.)).py(px(12.)))
                    .children(accounts.iter().map(|a| {
                        section().child(self.quota_row(
                            a,
                            recent == Some(&a.index),
                            next == Some(&a.index),
                        ))
                    })),
            )
        });
        let api = self.state.providers.iter().map(|group| {
            let indices: Vec<_> = group
                .keys
                .iter()
                .filter_map(|k| self.state.key_index(&k.id))
                .collect();
            let recent = self
                .state
                .activity
                .samples
                .iter()
                .rev()
                .find(|s| indices.contains(&s.auth_index));
            let status = if !group.enabled {
                "Disabled".into()
            } else if let Some(s) = recent {
                format!("Last used {}", self.state.route_name(&s.auth_index))
            } else {
                "No recent requests".into()
            };
            panel().child(
                section()
                    .child(
                        row()
                            .child(bold(group.name.clone(), 15., INK).flex_1().truncate())
                            .child(chip("API key", Tone::Quiet)),
                    )
                    .child(label(status, 13., INK))
                    .child(label(
                        "Weekly quota and resets unavailable for API keys.",
                        12.,
                        MUTED,
                    )),
            )
        });
        stack().gap(px(12.)).children(oauth).children(api)
    }

    pub fn request_strip(&self, index: &str) -> Div {
        let recent = self.state.activity.recent(index);
        let recent: Vec<_> = recent.into_iter().rev().take(24).collect();
        stack()
            .gap(px(5.))
            .child(row().gap(px(3.)).w_full().children((0..24).map(|i| {
                let color = match recent.get(23 - i) {
                    Some(s) if s.failed => RED,
                    Some(_) => 0x239b68,
                    None => LINE,
                };
                div().flex_1().h(px(9.)).rounded(px(2.)).bg(rgb(color))
            })))
            .child(label(
                "Latest 24 attempts · green success · red failure · gray empty",
                11.,
                MUTED,
            ))
            .child(label(self.state.activity.stats(Some(index)), 12., MUTED))
            .child(label(self.state.activity.scope(), 11., MUTED))
    }

    pub fn oauth_controls(&self, index: usize, a: &Account, cx: &Context<Self>) -> Div {
        let enabled = self.state.running && !self.state.busy && !a.identity.is_empty();
        let mut controls = row().flex_wrap().gap(px(6.));
        for (i, title, action, value) in [
            (0, "Edit label", "label", "".to_string()),
            (
                1,
                if a.availability == Availability::Disabled {
                    "Enable"
                } else {
                    "Disable"
                },
                "enabled",
                (a.availability == Availability::Enabled).to_string(),
            ),
            (2, "Delete", "delete", a.name.clone()),
        ] {
            let account = a.clone();
            let title = title.to_string();
            let button_title = title.clone();
            controls=controls.child(button(("oauth-action",index*10+i),button_title,"",enabled,move|v,window,cx|{
                let command=Command::AccountAction{index:account.index.clone(),identity:account.identity.clone(),action:action.into(),value:value.clone()};
                let detail=if action=="delete"{"Deletes only this Relay sign-in. This cannot be undone. Sign in again to restore access."}else{"Changes only this Relay sign-in."};
                v.open_action(format!("{title}: {}",account.label),detail.into(),account.name.clone(),command,window,cx);
            },cx));
        }
        if let Some(provider) = Provider::parse(&a.provider) {
            let account = a.clone();
            controls=controls.child(button(("relink",index),"Relink","",enabled,move|v,w,cx|v.open_action(format!("Relink {}",account.label),"The browser will ask you to sign in. Use this same provider account. A different account creates another sign-in.".into(),account.name.clone(),Command::Login(provider),w,cx),cx));
        }
        let check_index = a.index.clone();
        controls = controls.child(button(
            ("oauth-check", index),
            "Check quota / health",
            "",
            enabled && a.availability == Availability::Enabled,
            move |v, _, cx| v.send(Command::CheckAccounts(Some(check_index.clone())), cx),
            cx,
        ));
        let mut content = stack()
            .gap(px(9.))
            .child(self.request_strip(&a.index))
            .child(controls)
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
        if let Some(credits) = self.state.credits.get(&a.index).filter(|c| c.known) {
            content = content.child(label(
                format!(
                    "Usable reset credits: {}",
                    credits
                        .credits
                        .iter()
                        .fold(0_i64, |sum, c| sum.saturating_add(c.count))
                ),
                13.,
                INK,
            ));
            for (i, credit) in credits.credits.iter().enumerate() {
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
                    ("redeem", index * 100 + i),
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
            content=content.child(button(("usage-page",index),"Open official Usage page","",enabled,move|v,w,cx|v.open_action(format!("Usage page for {}",account.label),"Opens claude.ai/settings/usage. Verify the browser is signed into this account before using a reset. No Relay credentials are sent to the browser.".into(),account.name.clone(),Command::OpenUsage{index:account.index.clone(),identity:account.identity.clone()},w,cx),cx));
        }
        content
    }
}
