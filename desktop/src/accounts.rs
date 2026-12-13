use gpui::{prelude::*, *};

use crate::ui::{
    INK, LINE, MUTED, RED, SOFT, Tone, VIOLET, WHITE, bold, button, chip, fact, glyph, label,
    meter, notice, panel, row, section, segment, stack,
};
use crate::worker::{
    Account, Availability, Check, Command, Edit, Endpoint, Provider, ProviderGroup, short_time,
};
use crate::{Filter, Page, Relay};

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

    fn has_issue(&self) -> bool {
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
            Entry::Api(g) if g.issue.is_some() => ("Needs attention".into(), Tone::Bad),
            Entry::Api(g) if !g.enabled => ("Disabled".into(), Tone::Quiet),
            Entry::Api(_) => ("Enabled".into(), Tone::Good),
        }
    }
}

fn provider_title(name: &str) -> String {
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
            .border_color(rgb(LINE))
            .child(
                row()
                    .justify_center()
                    .size(px(36.))
                    .flex_shrink_0()
                    .bg(rgb(0xf1eeff))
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
            .child(
                row()
                    .id("auto")
                    .flex_shrink_0()
                    .w(px(42.))
                    .h(px(24.))
                    .px(px(3.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgba(0))
                    .bg(rgb(if auto { VIOLET } else { 0xbabac9 }))
                    .when(auto, |d| d.justify_end())
                    .child(div().size(px(16.)).bg(rgb(WHITE)).rounded_full())
                    .when(!enabled, |d| d.opacity(0.5))
                    .when(enabled, |d| {
                        d.tab_index(0)
                            .focus(|d| d.border_color(rgb(INK)))
                            .cursor_pointer()
                            .on_click(
                                cx.listener(move |v, _, _, cx| {
                                    v.send(Command::Automatic(!auto), cx)
                                }),
                            )
                    }),
            )
    }

    pub fn summary_view(&self, cx: &Context<Self>) -> Div {
        let entries = self.entries();
        let issues: Vec<&Entry> = entries.iter().filter(|e| e.has_issue()).collect();
        panel()
            .child(
                row()
                    .flex_wrap()
                    .p(px(18.))
                    .child(bold("Accounts", 16., INK))
                    .child(chip(
                        format!("{} OAuth", self.state.accounts.len()),
                        Tone::Brand,
                    ))
                    .child(chip(
                        format!("{} API providers", self.state.providers.len()),
                        Tone::Quiet,
                    ))
                    .child(chip(
                        format!("{} issues", issues.len()),
                        if issues.is_empty() {
                            Tone::Good
                        } else {
                            Tone::Bad
                        },
                    ))
                    .child(div().flex_1())
                    .child(button(
                        "open-accounts",
                        "Open Accounts",
                        "Accounts",
                        true,
                        |v, window, cx| v.navigate(Page::Accounts, window, cx),
                        cx,
                    )),
            )
            .when(!self.state.running, |d| {
                d.child(section().child(label(
                    "Start the proxy to load OAuth accounts and check their health.",
                    13.,
                    MUTED,
                )))
            })
            .children(issues.into_iter().take(4).map(|entry| {
                let (status, tone) = entry.status();
                row()
                    .px(px(18.))
                    .py(px(11.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(
                        label(entry.name().to_string(), 13., INK)
                            .flex_1()
                            .truncate(),
                    )
                    .child(chip(status, tone))
            }))
    }

    pub fn accounts_view(&self, cx: &Context<Self>) -> Div {
        let entries = self.entries();
        let issues = entries.iter().filter(|e| e.has_issue()).count();
        let disabled = self
            .state
            .accounts
            .iter()
            .filter(|a| a.availability == Availability::Disabled)
            .count()
            + self.state.providers.iter().filter(|g| !g.enabled).count();
        let keys: usize = self.state.providers.iter().map(|g| g.keys.len()).sum();
        let can_login = self.state.running && !self.state.busy;
        let shown: Vec<(usize, &Entry)> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| self.filter == Filter::All || e.has_issue())
            .collect();
        panel()
            .child(
                row()
                    .flex_wrap()
                    .p(px(18.))
                    .child(bold("All accounts", 16., INK))
                    .child(button("check-all","Check all accounts","",can_login,|v,_,cx|v.send(Command::CheckAccounts(None),cx),cx))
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
                    "OAuth accounts load while the proxy runs. Start the proxy to see them and their usage.",
                    13.,
                    MUTED,
                )))
            })
            .when(shown.is_empty(), |d| {
                d.child(
                    stack()
                        .border_t_1()
                        .border_color(rgb(LINE))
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

    fn entry_header(
        &self,
        index: usize,
        entry: &Entry,
        sub: String,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let key = entry.key();
        let open = self.expanded.contains(&key);
        let (status, tone) = entry.status();
        let badge = match entry {
            Entry::OAuth(_) => chip("OAuth", Tone::Brand),
            Entry::Api(_) => chip("API key", Tone::Warn),
        };
        row()
            .id(("entry", index))
            .px(px(18.))
            .py(px(12.))
            .tab_index(0)
            .cursor_pointer()
            .border_1()
            .border_color(rgba(0))
            .hover(|d| d.bg(rgb(SOFT)))
            .focus(|d| d.border_color(rgb(VIOLET)))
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
            .on_click(cx.listener(move |v, _, _, cx| v.toggle(&key, cx)))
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
            .border_color(rgb(LINE))
            .child(self.entry_header(index, entry, sub, cx))
            .when(open, |d| {
                d.child(
                    stack()
                        .bg(rgb(SOFT))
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
                        .child(self.oauth_controls(index,a,cx)),
                )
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
        let enabled = g.enabled;
        stack()
            .border_t_1()
            .border_color(rgb(LINE))
            .child(self.entry_header(index, entry, sub, cx))
            .when(open, |d| {
                d.child(
                    stack()
                        .bg(rgb(SOFT))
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
                                if g.enabled {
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
                            stack().gap(px(6.)).children(g.keys.iter().enumerate().map(
                                |(k, key)| {
                                    let id = key.id.clone();
                                    stack().gap(px(6.))
                                    .when_some(self.state.key_index(&key.id),|d,auth_index| {
                                        let selected=auth_index.clone();
                                        d.child(self.request_strip(&auth_index)).child(button(("api-check",index*100+k),"Check key","",self.state.running&&!self.state.busy&&g.enabled,move|v,_,cx|v.send(Command::CheckAccounts(Some(selected.clone())),cx),cx)).when_some(self.state.checks.get(&auth_index),|d,n|d.child(label(n.clone(),12.,MUTED)))
                                    })
                                    .child(row()
                                        .child(
                                            label(key.masked.clone(), 13., INK)
                                                .font_family("Menlo"),
                                        )
                                        .when(key.ignored_flag, |d| {
                                            d.child(label(
                                                "disabled flag is ignored by the proxy",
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
                                            move |v, _, cx| {
                                                v.send(Command::CopyApiKey(id.clone()), cx)
                                            },
                                            cx,
                                        )))
                                },
                            )),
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
                                    ("enable", index),
                                    if enabled { "Disable" } else { "Enable" },
                                    "",
                                    editable,
                                    {
                                        let group = g.id.clone();
                                        move |v, _, cx| {
                                            let revision = v.state.revision;
                                            v.send_edit(
                                                Edit::SetEnabled {
                                                    group: group.clone(),
                                                    enabled: !enabled,
                                                },
                                                revision,
                                                cx,
                                            );
                                        }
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
                                ))
                                .when(self.state.running, |d| {
                                    d.child(
                                        notice(crate::worker::STOP_TO_SAVE, Tone::Warn)
                                            .py(px(6.)),
                                    )
                                }),
                        ),
                )
            })
    }
}
