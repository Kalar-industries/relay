use gpui::{prelude::*, *};

use crate::ui::*;
use crate::worker::{
    Account, Availability, Check, Command, DisabledReason, Edit, Endpoint, Provider, ProviderGroup,
    short_time,
};
use crate::{Filter, Relay};
use chrono::Utc;

pub enum Entry<'a> {
    OAuth(&'a Account),
    Api(&'a ProviderGroup),
}

impl Entry<'_> {
    fn key(&self) -> String {
        match self {
            Entry::OAuth(a) => format!("oauth:{}", a.name),
            Entry::Api(g) => format!("api:{}", g.id),
        }
    }

    pub fn indices(&self, state: &crate::Snapshot) -> Vec<String> {
        match self {
            Entry::OAuth(a) => vec![a.index.clone()],
            Entry::Api(g) => g
                .keys
                .iter()
                .filter_map(|k| state.key_index(&k.id))
                .collect(),
        }
    }

    pub fn has_issue(&self, state: &crate::Snapshot) -> bool {
        if self
            .indices(state)
            .iter()
            .filter_map(|id| state.bound(id))
            .any(|a| a.active(Utc::now()).next().is_some())
        {
            return true;
        }
        match self {
            Entry::OAuth(a) => a.health.has_issue(),
            Entry::Api(g) => g.issue.is_some(),
        }
    }

    fn name(&self) -> &str {
        match self {
            Entry::OAuth(a) => &a.label,
            Entry::Api(g) => &g.name,
        }
    }

    fn status(&self) -> (String, Tone) {
        match self {
            Entry::OAuth(a) => {
                let headline = a.health.headline(a.availability);
                let tone = match (a.availability, a.health.auth, a.health.quota) {
                    (Availability::Disabled, _, _) => Tone::Quiet,
                    (_, Check::Failed(_), _) => Tone::Bad,
                    (_, _, Check::Failed(_)) => Tone::Warn,
                    (_, _, Check::Ok) => Tone::Good,
                    _ => Tone::Quiet,
                };
                (headline, tone)
            }
            Entry::Api(g) if !g.enabled() => ("Disabled".into(), Tone::Quiet),
            Entry::Api(g) if g.issue.is_some() => ("Needs attention".into(), Tone::Bad),
            Entry::Api(_) => ("Enabled".into(), Tone::Good),
        }
    }
}

pub fn provider_title(name: &str) -> String {
    match Provider::parse(name) {
        Some(Provider::Claude) => "Claude".into(),
        Some(Provider::Codex) => "Codex".into(),
        None if name.is_empty() => "Unknown provider".into(),
        None => name.into(),
    }
}

fn endpoint_text(endpoint: &Endpoint) -> String {
    match endpoint {
        Endpoint::Default => "Anthropic default (https://api.anthropic.com)".into(),
        Endpoint::Url(url) => url.clone(),
        Endpoint::Unsafe(Some(url), error) => format!("{url}. Blocked: {error}"),
        Endpoint::Unsafe(None, error) => format!("Blocked: {error}"),
    }
}

impl Relay {
    pub fn entries(&self) -> Vec<Entry<'_>> {
        self.state
            .accounts
            .iter()
            .map(Entry::OAuth)
            .chain(self.state.providers.iter().map(Entry::Api))
            .collect()
    }

    fn toggle(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_string());
        }
        cx.notify();
    }

    pub fn priority_card(&self, cx: &Context<Self>) -> Div {
        let auto = self.state.automatic;
        let enabled = self.state.running && !self.state.busy;
        row()
            .p(px(17.))
            .flex_shrink_0()
            .rounded(px(14.))
            .border_1()
            .border_color(paint(LINE))
            .child(
                row()
                    .justify_center()
                    .size(px(36.))
                    .flex_shrink_0()
                    .bg(paint(ACCENT_BG))
                    .rounded(px(10.))
                    .child(glyph("priority", VIOLET)),
            )
            .child(
                stack()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(bold("Automatic priority", 15., INK))
                    .child(label(
                        if auto {
                            "OAuth accounts with the earliest weekly reset go first."
                        } else {
                            "Off. Set each OAuth account's priority below. Higher goes first."
                        },
                        13.,
                        MUTED,
                    )),
            )
            .child(toggle_switch(
                "auto",
                auto,
                enabled,
                move |v, _, cx| v.send(Command::Automatic(!auto), cx),
                cx,
            ))
    }

    pub fn accounts_view(&self, cx: &Context<Self>) -> Div {
        let entries = self.entries();
        let issues = entries.iter().filter(|e| e.has_issue(&self.state)).count();
        let disabled = self
            .state
            .accounts
            .iter()
            .filter(|a| a.availability == Availability::Disabled)
            .count()
            + self.state.providers.iter().filter(|g| !g.enabled()).count();
        let keys: usize = self.state.providers.iter().map(|g| g.keys.len()).sum();
        let can_login = self.state.running && !self.state.busy;
        let shown: Vec<(usize, &Entry)> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| self.filter == Filter::All || e.has_issue(&self.state))
            .collect();
        panel()
            .child(
                row()
                    .flex_wrap()
                    .p(px(18.))
                    .child(bold("All accounts", 16., INK))
                    .child(label(entries.len().to_string(), 14., MUTED))
                    .child(div().flex_1())
                    .children([Provider::Claude, Provider::Codex].map(|provider| {
                        let title = provider_title(provider.name());
                        button(
                            provider.name(),
                            format!("Add {title}"),
                            &title,
                            can_login,
                            move |v, _, cx| v.send(Command::Login(provider), cx),
                            cx,
                        )
                    }))
                    .child(button(
                        "add-provider",
                        "Add API provider",
                        "plus",
                        !self.state.busy,
                        |v, window, cx| v.open_editor(None, window, cx),
                        cx,
                    )),
            )
            .child(
                row()
                    .flex_wrap()
                    .px(px(18.))
                    .pb(px(14.))
                    .gap(px(6.))
                    .child(segment(
                        "filter-all",
                        format!("All {}", entries.len()),
                        self.filter == Filter::All,
                        |v, _, cx| {
                            v.filter = Filter::All;
                            cx.notify()
                        },
                        cx,
                    ))
                    .child(segment(
                        "filter-issues",
                        format!("Issues {issues}"),
                        self.filter == Filter::Issues,
                        |v, _, cx| {
                            v.filter = Filter::Issues;
                            cx.notify()
                        },
                        cx,
                    ))
                    .child(div().flex_1())
                    .child(label(
                        format!(
                            "{} OAuth · {} API providers ({keys} keys) · {disabled} disabled",
                            self.state.accounts.len(),
                            self.state.providers.len()
                        ),
                        12.,
                        MUTED,
                    )),
            )
            .when_some(self.state.config_error.clone(), |d, error| {
                d.child(section().child(label(error, 13., RED)))
            })
            .when(!self.state.running, |d| {
                d.child(section().child(label(
                    "Start the proxy in Settings to load OAuth accounts and usage.",
                    13.,
                    MUTED,
                )))
            })
            .when(shown.is_empty(), |d| {
                d.child(
                    stack()
                        .border_t_1()
                        .border_color(paint(LINE))
                        .py(px(26.))
                        .items_center()
                        .gap(px(8.))
                        .child(glyph("Accounts", MUTED))
                        .child(label(
                            if self.filter == Filter::Issues {
                                "No issues found."
                            } else {
                                "No accounts yet. Sign in with Claude or Codex, or add an API provider."
                            },
                            14.,
                            MUTED,
                        )),
                )
            })
            .children(shown.into_iter().map(|(index, entry)| match entry {
                Entry::OAuth(account) => self.oauth_row(index, entry, account, cx),
                Entry::Api(group) => self.api_row(index, entry, group, cx),
            }))
    }

    fn entry_header(&self, index: usize, entry: &Entry, sub: String, cx: &Context<Self>) -> Div {
        let key = entry.key();
        let open = self.expanded.contains(&key);
        let indices = entry.indices(&self.state);
        let now = Utc::now();
        let timer = indices
            .iter()
            .filter_map(|id| self.state.bound(id))
            .flat_map(|a| a.active(now))
            .min_by_key(|t| t.retry_at);
        let (status, tone) = if let Some(t) = timer {
            let scope = if !t.account_wide() {
                "Model timer"
            } else if indices.len() > 1 {
                "Key timer"
            } else {
                "All models"
            };
            (format!("{scope} · {}", t.remaining(now)), Tone::Warn)
        } else {
            entry.status()
        };
        let switch = match entry {
            Entry::OAuth(a) => {
                let on = a.availability == Availability::Enabled;
                let id = a.index.clone();
                let identity = a.identity.clone();
                let ready = self
                    .state
                    .bound(&id)
                    .is_some_and(|i| !identity.is_empty() && i.identity == identity);
                toggle_switch(
                    ("enabled", index),
                    on,
                    ready && !self.state.busy,
                    move |v, _, cx| {
                        v.send(
                            Command::AccountAction {
                                index: id.clone(),
                                identity: identity.clone(),
                                action: "enabled".into(),
                                value: on.to_string(),
                            },
                            cx,
                        )
                    },
                    cx,
                )
            }
            Entry::Api(g) => {
                let revision = self.state.revision;
                let group = g.id.clone();
                let edit = match g.disabled {
                    Some(DisabledReason::AllExcluded { can_enable }) => {
                        can_enable.then_some(Edit::EnableExcluded { group })
                    }
                    _ => Some(Edit::SetEnabled {
                        group,
                        enabled: !g.enabled(),
                    }),
                };
                toggle_switch(
                    ("enabled", index),
                    g.enabled(),
                    self.can_edit() && edit.is_some(),
                    move |v, _, cx| {
                        if let Some(edit) = &edit {
                            v.send_edit(edit.clone(), revision, cx);
                        }
                    },
                    cx,
                )
            }
        };
        let badge = match entry {
            Entry::OAuth(_) => chip("OAuth", Tone::Brand),
            Entry::Api(_) => chip("API key", Tone::Warn),
        };
        let details = row()
            .id(("entry", index))
            .flex_1()
            .min_w_0()
            .tab_index(0)
            .cursor_pointer()
            .border_1()
            .border_color(rgba(0))
            .hover(|d| d.bg(paint(SOFT)))
            .focus(|d| d.border_color(paint(VIOLET)))
            .child(badge.w(px(64.)).flex().justify_center())
            .child(
                stack()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(bold(entry.name().to_string(), 14., INK).truncate())
                    .child(label(sub, 12., MUTED).truncate()),
            )
            .child(chip(status, tone))
            .child(glyph(if open { "up" } else { "down" }, MUTED))
            .on_click(cx.listener(move |v, _, _, cx| v.toggle(&key, cx)));
        stack()
            .px(px(18.))
            .py(px(12.))
            .gap(px(7.))
            .child(row().child(details).child(switch))
            .child(self.request_strip(&indices))
            .when_some(
                match entry {
                    Entry::Api(g) => g.disabled,
                    _ => None,
                },
                |d, reason| match reason {
                    DisabledReason::AllExcluded { can_enable } => d.child(label(
                        if can_enable {
                            "All models excluded. Enabling removes * from this key’s exclusions."
                        } else {
                            "All models excluded. Review the rules in the configuration."
                        },
                        12.,
                        MUTED,
                    )),
                    _ => d,
                },
            )
            .when(self.state.running && matches!(entry, Entry::Api(_)), |d| {
                d.child(
                    row()
                        .child(
                            label(
                                "API settings are locked while running. Stop the proxy to edit.",
                                12.,
                                MUTED,
                            )
                            .flex_1(),
                        )
                        .child(settings_link(("api-settings", index), cx)),
                )
            })
    }

    fn oauth_row(&self, index: usize, entry: &Entry, a: &Account, cx: &Context<Self>) -> Div {
        let usage = a.health.usage.as_ref();
        let mut sub = format!("{} · priority {}", provider_title(&a.provider), a.priority);
        if let Some(usage) = usage {
            sub.push_str(&format!(" · {:.0}% used", usage.used_percent));
        }
        let open = self.expanded.contains(&entry.key());
        let manual = self.state.running && !self.state.busy && !self.state.automatic;
        let priority = a.priority;
        stack()
            .border_t_1()
            .border_color(paint(LINE))
            .child(self.entry_header(index, entry, sub, cx))
            .when(open, |d| {
                d.child(
                    stack()
                        .bg(paint(SOFT))
                        .px(px(18.))
                        .pl(px(92.))
                        .py(px(12.))
                        .gap(px(9.))
                        .child(fact(
                            "Availability",
                            label(
                                match a.availability {
                                    Availability::Enabled => "Enabled",
                                    Availability::Disabled => {
                                        "Disabled. The proxy skips this account and Relay does not check it."
                                    }
                                },
                                13.,
                                INK,
                            ),
                        ))
                        .child(fact("Sign-in", label(a.health.auth_text(), 13., INK)))
                        .child(fact(
                            "Weekly usage",
                            row()
                                .child(label(a.health.quota_text(), 13., INK))
                                .when_some(usage, |d, u| d.child(meter(u.used_percent))),
                        ))
                        .when_some(usage, |d, u| {
                            d.child(fact(
                                "Resets",
                                label(short_time(u.resets_at), 13., INK),
                            ))
                        })
                        .child(fact(
                            "Priority",
                            row()
                                .child(button(
                                    ("down", index),
                                    "−",
                                    "",
                                    manual
                                        && a.availability == Availability::Enabled
                                        && priority.checked_sub(1).is_some(),
                                    {
                                        let name = a.name.clone();
                                        move |v, _, cx| {
                                            v.send(
                                                Command::SetPriority(
                                                    name.clone(),
                                                    priority.saturating_sub(1),
                                                ),
                                                cx,
                                            )
                                        }
                                    },
                                    cx,
                                ))
                                .child(bold(priority.to_string(), 14., INK))
                                .child(button(
                                    ("up", index),
                                    "+",
                                    "",
                                    manual
                                        && a.availability == Availability::Enabled
                                        && priority.checked_add(1).is_some(),
                                    {
                                        let name = a.name.clone();
                                        move |v, _, cx| {
                                            v.send(
                                                Command::SetPriority(
                                                    name.clone(),
                                                    priority.saturating_add(1),
                                                ),
                                                cx,
                                            )
                                        }
                                    },
                                    cx,
                                ))
                                .when(self.state.automatic, |d| {
                                    d.child(label("Automatic priority sets this.", 12., MUTED))
                                }),
                        ))
                        .child(fact("Account file", label(a.name.clone(), 12., MUTED)))
                        .child(self.request_detail(&a.index,cx))
                        .child(self.oauth_controls(index,a,cx)),
                )
            })
    }

    fn key_detail(&self, index: usize, group: &ProviderGroup, k: usize, cx: &Context<Self>) -> Div {
        let key = &group.keys[k];
        let id = key.id.clone();
        let header = row()
            .child(label(key.masked.clone(), 13., INK).font_family("Menlo"))
            .when(key.ignored_flag, |d| {
                d.child(label(
                    "The proxy ignores this key’s disabled flag.",
                    12.,
                    MUTED,
                ))
            })
            .child(div().flex_1())
            .child(button(
                ("copy-key", index * 100 + k),
                "Copy",
                "copy",
                !self.state.busy && !self.state.demo,
                move |v, _, cx| v.send(Command::CopyApiKey(id.clone()), cx),
                cx,
            ));
        let detail = stack().gap(px(6.)).child(header);
        if key.all_excluded {
            return detail.child(label("Disabled · All models excluded", 12., MUTED));
        }
        let Some(auth_index) = self.state.key_index(&key.id) else {
            return detail.when(group.enabled() && self.state.running, |d| {
                d.child(label("Key activity unavailable", 12., MUTED))
            });
        };
        let selected = auth_index.clone();
        let ready = !self.state.busy && group.enabled() && self.state.bound(&auth_index).is_some();
        detail
            .when(group.keys.len() > 1, |d| {
                d.child(self.request_strip(std::slice::from_ref(&auth_index)))
            })
            .child(self.request_detail(&auth_index, cx))
            .child(button(
                ("api-check", index * 100 + k),
                "Check key",
                "",
                ready,
                move |v, _, cx| v.send(Command::CheckAccounts(Some(selected.clone())), cx),
                cx,
            ))
            .when_some(self.state.checks.get(&auth_index), |d, n| {
                d.child(label(n.clone(), 12., MUTED))
            })
    }

    fn api_row(&self, index: usize, entry: &Entry, g: &ProviderGroup, cx: &Context<Self>) -> Div {
        let keys = match g.keys.len() {
            1 => "1 key".to_string(),
            n => format!("{n} keys"),
        };
        let sub = format!("{} · {keys}", g.kind.title());
        let open = self.expanded.contains(&entry.key());
        let editable = self.can_edit();
        let health = match g.issue {
            Some(issue) => issue.to_string(),
            None => {
                "Check sends GET models to this configured endpoint. No generation request is sent."
                    .into()
            }
        };
        stack()
            .border_t_1()
            .border_color(paint(LINE))
            .child(self.entry_header(index, entry, sub, cx))
            .when(open, |d| {
                d.child(
                    stack()
                        .bg(paint(SOFT))
                        .px(px(18.))
                        .pl(px(92.))
                        .py(px(12.))
                        .gap(px(9.))
                        .child(fact(
                            "Endpoint",
                            label(endpoint_text(&g.endpoint), 13., INK),
                        ))
                        .child(fact(
                            "Availability",
                            label(
                                if g.enabled() {
                                    "Enabled"
                                } else {
                                    "Disabled. The proxy does not use this provider."
                                },
                                13.,
                                INK,
                            ),
                        ))
                        .child(fact(
                            "Health",
                            label(health, 13., if g.issue.is_some() { RED } else { INK }),
                        ))
                        .child(fact(
                            "Keys",
                            stack().gap(px(12.)).children((0..g.keys.len()).map(|k|self.key_detail(index,g,k,cx))),
                        ))
                        .child(fact(
                            "Models",
                            label(
                                match g.models.len() {
                                    0 => "Uses the provider's model names. Add aliases on the Models page.".to_string(),
                                    n => format!("{n} model aliases. Edit them on the Models page."),
                                },
                                13.,
                                INK,
                            ),
                        ))
                        .when(g.headers > 0, |d| {
                            d.child(fact(
                                "Headers",
                                label(
                                    format!("{} custom headers. Values stay hidden.", g.headers),
                                    13.,
                                    INK,
                                ),
                            ))
                        })
                        .child(
                            row()
                                .flex_wrap()
                                .pt(px(4.))
                                .child(button(
                                    ("edit", index),
                                    "Edit",
                                    "",
                                    !self.state.busy,
                                    {
                                        let group = g.clone();
                                        move |v, window, cx| v.open_editor(Some(&group), window, cx)
                                    },
                                    cx,
                                ))
                                .child(button(
                                    ("delete", index),
                                    "Delete…",
                                    "",
                                    editable,
                                    {
                                        let group = g.clone();
                                        move |v, window, cx| v.open_confirm(&group, window, cx)
                                    },
                                    cx,
                                )),
                        ),
                )
            })
    }
}

#[derive(Default)]
struct Requests {
    bins: [Option<bool>; 30],
    total: usize,
    success: usize,
}

impl Requests {
    fn for_keys(
        samples: &[crate::worker::Sample],
        indices: &[String],
        now: chrono::DateTime<Utc>,
    ) -> Self {
        let mut result = Self::default();
        for sample in samples
            .iter()
            .filter(|s| s.at <= now && indices.contains(&s.auth_index))
        {
            let age = (now - sample.at).num_seconds() as usize / 120;
            if age >= 30 {
                continue;
            }
            let bin = &mut result.bins[29 - age];
            *bin = Some(bin.unwrap_or(false) || sample.failed);
            result.total += 1;
            result.success += usize::from(!sample.failed);
        }
        result
    }
}

impl Relay {
    fn request_strip(&self, indices: &[String]) -> Div {
        let now = Utc::now();
        let fresh = self.state.running && self.state.activity.fresh(now);
        let requests = if fresh {
            Requests::for_keys(&self.state.activity.samples, indices, now)
        } else {
            Requests::default()
        };
        let rate = if !fresh {
            "—".into()
        } else if requests.total == 0 {
            "No attempts".into()
        } else {
            format!(
                "{:.0}% · {} req",
                requests.success as f64 * 100. / requests.total as f64,
                requests.total
            )
        };
        row()
            .child(label("1h", 11., MUTED))
            .child(
                row()
                    .gap(px(2.))
                    .flex_1()
                    .children(requests.bins.into_iter().map(|failed| {
                        let tint = match failed {
                            Some(true) => RED,
                            Some(false) => GREEN,
                            None => TRACK,
                        };
                        div().h(px(6.)).flex_1().rounded(px(1.)).bg(paint(tint))
                    })),
            )
            .child(label(rate, 11., MUTED))
    }

    fn request_detail(&self, index: &str, cx: &Context<Self>) -> Div {
        let now = Utc::now();
        let activity = &self.state.activity;
        if !activity.fresh(now) {
            return label("Activity and cooldowns unavailable.", 12., MUTED);
        }
        let mut detail = stack()
            .gap(px(5.))
            .child(label(activity.stats(Some(index)), 12., INK))
            .child(label(activity.scope(), 11., MUTED));
        let Some(account) = self.state.bound(index).filter(|a| a.cooldowns.is_some()) else {
            return detail.child(label("Local cooldowns unavailable", 12., MUTED));
        };
        if account.active(now).next().is_none() {
            return detail.child(label("No local cooldowns", 12., MUTED));
        }
        let id = index.to_owned();
        let identity = account.identity.clone();
        let name = self.state.route_name(index);
        detail = detail.children(
            account
                .active(now)
                .map(|c| label(c.detail(now), 12., AMBER)),
        );
        let warning = "Clear all local retry timers for this account. Relay can retry immediately. Provider limits still apply. No reset credit is spent.";
        let action = button(
            SharedString::from(format!("clear-{index}")),
            "Clear local cooldown…",
            "",
            !self.state.busy,
            move |v, w, cx| {
                v.open_action(
                    format!("Clear local cooldown for {name}?"),
                    warning.into(),
                    String::new(),
                    Command::ClearLocal {
                        index: id.clone(),
                        identity: identity.clone(),
                    },
                    w,
                    cx,
                )
            },
            cx,
        );
        detail.child(row().child(action))
    }
}

#[cfg(test)]
mod tests {
    use super::{Requests, Utc};
    use chrono::Duration;
    use serde_json::json;

    #[test]
    fn grouped_history_uses_timestamps_keeps_gaps_and_counts_every_key() {
        let now = Utc::now();
        let sample = |index: &str, age, failed: bool| {
            serde_json::from_value(json!({
                "auth_index":index,"at":(now-Duration::seconds(age)).to_rfc3339(),
                "model":"test","failed":failed,"tokens":10
            }))
            .unwrap()
        };
        let samples = [
            sample("a", 1, false),
            sample("b", 2, true),
            sample("a", 250, false),
            sample("c", 130, true),
            sample("a", 3600, true),
            sample("a", -1, true),
        ];
        let group = Requests::for_keys(&samples, &["a".into(), "b".into()], now);
        assert_eq!((group.success, group.total), (2, 3));
        assert_eq!(&group.bins[27..], &[Some(false), None, Some(true)]);
        let single = Requests::for_keys(&samples, &["a".into()], now);
        assert_eq!(single.bins[29], Some(false));
    }
}
