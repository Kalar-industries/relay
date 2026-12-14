use gpui::{prelude::*, *};

use crate::ui::*;
use crate::worker::{
    Account, Availability, Check, Command, Cooldown, Credit, DisabledReason, Edit, Endpoint, Kind,
    ModelAccess, Provider, ProviderGroup, short_time,
};
use crate::{Filter, Relay, Snapshot};
use chrono::{DateTime, Utc};
use std::cmp::Reverse;

impl Filter {
    const OPTIONS: [(Self, &'static str); 7] = [
        (Self::All, "All"),
        (Self::Claude, "Claude"),
        (Self::Codex, "Codex"),
        (Self::ApiKey, "API key"),
        (Self::Disabled, "Disabled"),
        (Self::Cooldown, "Cooldown"),
        (Self::Issues, "Issues"),
    ];

    fn empty(self, state: &Snapshot, now: DateTime<Utc>) -> &'static str {
        match self {
            Self::All => "Sign in with Claude or Codex, or add an API provider.",
            Self::Claude => "No Claude accounts or API providers.",
            Self::Codex => "No Codex accounts.",
            Self::ApiKey => "No API providers. Select Add API provider to add one.",
            Self::Disabled => "No disabled accounts or providers.",
            Self::Cooldown if !state.running || !state.activity.fresh(now) => {
                "Cooldowns unavailable. Relay needs current activity."
            }
            Self::Cooldown => "No active cooldowns reported.",
            Self::Issues => "No issues found.",
        }
    }
}

enum ModelAction {
    OAuth(Command),
    Api(Edit),
}

pub enum Entry<'a> {
    OAuth(&'a Account),
    Api(&'a ProviderGroup),
}

impl Entry<'_> {
    fn key(&self) -> String {
        match self {
            Entry::OAuth(a) => format!("oauth:{}", a.name),
            Entry::Api(g) => format!("api:{}", g.keys.first().map_or(&g.id, |k| &k.id)),
        }
    }

    fn indices(&self, state: &Snapshot) -> Vec<String> {
        match self {
            Entry::OAuth(a) => vec![a.index.clone()],
            Entry::Api(g) => g
                .keys
                .iter()
                .filter_map(|k| state.key_index(&k.id))
                .collect(),
        }
    }

    fn provider(&self) -> Option<Provider> {
        match self {
            Self::OAuth(a) => Provider::parse(&a.provider),
            Self::Api(g) if g.kind == Kind::Claude => Some(Provider::Claude),
            Self::Api(_) => None,
        }
    }

    fn disabled(&self) -> bool {
        match self {
            Self::OAuth(a) => a.availability == Availability::Disabled,
            Self::Api(g) => !g.enabled(),
        }
    }

    fn weekly_bar(&self, now: DateTime<Utc>) -> Option<QuotaBarState> {
        match self {
            Self::OAuth(a) => Some(QuotaBarState::new(
                a,
                a.health
                    .usage
                    .as_ref()
                    .map(|u| (u.used_percent, u.resets_at)),
                now,
            )),
            Self::Api(_) => None,
        }
    }

    fn timer<'a>(&self, state: &'a Snapshot, now: DateTime<Utc>) -> Option<&'a Cooldown> {
        if !state.running || !state.activity.fresh(now) {
            return None;
        }
        self.indices(state)
            .iter()
            .filter_map(|id| state.activity.identity(id))
            .filter(|i| match self {
                Self::OAuth(a) => !a.identity.is_empty() && i.identity == a.identity,
                Self::Api(_) => true,
            })
            .flat_map(|a| a.active(now))
            .min_by_key(|t| t.retry_at)
    }

    pub fn matches(&self, filter: Filter, state: &Snapshot, now: DateTime<Utc>) -> bool {
        match filter {
            Filter::All => true,
            Filter::Claude => self.provider() == Some(Provider::Claude),
            Filter::Codex => self.provider() == Some(Provider::Codex),
            Filter::ApiKey => matches!(self, Self::Api(_)),
            Filter::Disabled => self.disabled(),
            Filter::Cooldown => self.timer(state, now).is_some(),
            Filter::Issues => {
                self.timer(state, now).is_some()
                    || match self {
                        Self::OAuth(a) => a.health.has_issue(),
                        Self::Api(g) => g.issue.is_some(),
                    }
            }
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

#[derive(Clone, Copy, Debug, PartialEq)]
enum QuotaBarState {
    Active {
        used_percent: f64,
        resets_at: DateTime<Utc>,
    },
    Disabled,
    Unknown,
}

impl QuotaBarState {
    fn new(a: &Account, window: Option<(f64, DateTime<Utc>)>, now: DateTime<Utc>) -> Self {
        if a.availability == Availability::Disabled {
            return Self::Disabled;
        }
        window
            .filter(|(used, reset)| {
                Provider::parse(&a.provider).is_some() && *reset > now && used.is_finite()
            })
            .map_or(Self::Unknown, |(used, resets_at)| Self::Active {
                used_percent: used.clamp(0., 100.),
                resets_at,
            })
    }

    fn used(&self) -> Option<f64> {
        match self {
            Self::Active { used_percent, .. } => Some(*used_percent),
            _ => None,
        }
    }

    fn swatch(&self) -> Swatch {
        match self.used() {
            Some(used) if used >= 100. => RED,
            Some(used) if used >= 80. => AMBER,
            _ => VIOLET,
        }
    }

    fn summary(&self) -> String {
        match self {
            Self::Active { used_percent, .. } => format!("{}% used", percent(*used_percent)),
            Self::Disabled => "Disabled".into(),
            Self::Unknown => "—".into(),
        }
    }

    fn detail(&self, now: DateTime<Utc>) -> String {
        match self {
            Self::Active {
                used_percent,
                resets_at,
            } => format!(
                "{}% used · {}",
                percent(*used_percent),
                countdown(*resets_at, now)
            ),
            Self::Disabled => "Disabled".into(),
            Self::Unknown => "Unknown".into(),
        }
    }

    fn track(&self) -> Div {
        div()
            .flex_1()
            .h(px(6.))
            .rounded_full()
            .bg(paint(TRACK))
            .child(
                div()
                    .h_full()
                    .rounded_full()
                    .bg(paint(self.swatch()))
                    .w(relative(self.used().unwrap_or(0.) as f32 / 100.)),
            )
    }
}

#[derive(Debug, PartialEq)]
struct UsageBarRow {
    name: String,
    state: QuotaBarState,
}

impl UsageBarRow {
    fn all(a: &Account, now: DateTime<Utc>) -> Vec<Self> {
        let bar = |name: &str, window| Self {
            name: name.into(),
            state: QuotaBarState::new(a, window, now),
        };
        let weekly = a
            .health
            .usage
            .as_ref()
            .map(|u| (u.used_percent, u.resets_at));
        let five_hour = a
            .additional
            .five_hour
            .map(|w| (w.used_percent, w.resets_at));
        [bar("Weekly", weekly), bar("5h", five_hour)]
            .into_iter()
            .chain(
                a.additional
                    .scoped
                    .iter()
                    .map(|s| bar(&s.name, Some((s.window.used_percent, s.window.resets_at)))),
            )
            .collect()
    }

    fn view(&self, now: DateTime<Utc>) -> Div {
        row()
            .child(
                label(self.name.clone(), 12., MUTED)
                    .w(px(72.))
                    .flex_shrink_0()
                    .truncate(),
            )
            .child(self.state.track())
            .child(
                row()
                    .min_w(px(150.))
                    .flex_shrink_0()
                    .justify_end()
                    .child(label(self.state.detail(now), 12., MUTED).whitespace_nowrap()),
            )
    }
}

fn usage_section(a: &Account, now: DateTime<Utc>) -> Div {
    let reason = match (a.availability, a.health.quota) {
        (Availability::Enabled, Check::Unknown(why)) => Some(why.to_string()),
        _ => None,
    };
    stack()
        .gap(px(6.))
        .children(UsageBarRow::all(a, now).iter().map(|bar| bar.view(now)))
        .when_some(reason, |d, why| d.child(label(why, 12., MUTED)))
}

#[derive(Debug, PartialEq)]
pub enum ResetState<'a> {
    Available {
        total: i64,
        items: Vec<&'a Credit>,
        redeemable: bool,
    },
    NoneAvailable,
    Unknown,
}

impl<'a> ResetState<'a> {
    pub fn new(state: &'a Snapshot, a: &Account, now: DateTime<Utc>) -> Self {
        let Some(credits) = state.credits.get(&a.index).filter(|c| {
            c.known
                && c.identity == a.identity
                && state
                    .bound(&a.index)
                    .is_some_and(|i| i.identity == a.identity && !i.disabled)
        }) else {
            return Self::Unknown;
        };
        let items: Vec<_> = credits.credits.iter().filter(|c| usable(c, now)).collect();
        if items.is_empty() {
            return Self::NoneAvailable;
        }
        Self::Available {
            total: items.iter().fold(0_i64, |n, c| n.saturating_add(c.count)),
            items,
            redeemable: credits.redeemable,
        }
    }
}

fn usable(credit: &Credit, now: DateTime<Utc>) -> bool {
    credit.count > 0
        && (credit.expires.is_empty()
            || credit
                .expires
                .parse::<DateTime<Utc>>()
                .is_ok_and(|t| t > now))
}

fn credit_meta(credit: &Credit) -> String {
    let left = format!("{} left", credit.count);
    match DateTime::parse_from_rfc3339(&credit.expires) {
        Ok(at) => format!("{left} · Expires {}", short_time(at.with_timezone(&Utc))),
        Err(_) if credit.expires.is_empty() => left,
        Err(_) => format!("{left} · Expires {}", credit.expires),
    }
}

fn strip_label(text: &'static str) -> Div {
    label(text, 11., MUTED).w(px(34.)).flex_shrink_0()
}

fn strip_value(text: String) -> Div {
    row()
        .min_w(px(74.))
        .flex_shrink_0()
        .justify_end()
        .child(label(text, 11., MUTED).whitespace_nowrap())
}

fn percent(value: f64) -> String {
    if value > 0. && value < 0.1 {
        "<0.1".into()
    } else if value > 99.9 && value < 100. {
        ">99.9".into()
    } else {
        format!("{value:.1}").trim_end_matches(".0").to_owned()
    }
}

fn countdown(reset: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let minutes = (reset - now).num_minutes();
    if minutes == 0 {
        "<1m".to_owned()
    } else if minutes < 1440 {
        format!("{}h:{:02}m", minutes / 60, minutes % 60)
    } else {
        format!(
            "{}d:{:02}h:{:02}m",
            minutes / 1440,
            minutes / 60 % 24,
            minutes % 60
        )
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

impl Snapshot {
    pub fn needs_attention(&self, now: DateTime<Utc>) -> bool {
        self.entries()
            .iter()
            .any(|entry| entry.matches(Filter::Issues, self, now))
    }

    pub fn entries(&self) -> Vec<Entry<'_>> {
        let mut accounts: Vec<_> = self.accounts.iter().collect();
        accounts.sort_unstable_by_key(|a| {
            (
                &a.provider,
                a.availability == Availability::Disabled,
                Reverse(a.priority),
                &a.name,
            )
        });
        accounts
            .into_iter()
            .map(Entry::OAuth)
            .chain(self.providers.iter().map(Entry::Api))
            .collect()
    }
}

impl Relay {
    pub fn select_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.account_scroll.set_offset(Point::default());
        cx.notify();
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
        let now = Utc::now();
        let entries = self.state.entries();
        let can_login = self.state.running && !self.state.busy;
        let matching = |filter| {
            entries
                .iter()
                .filter(move |e| e.matches(filter, &self.state, now))
        };
        let shown: Vec<_> = matching(self.filter).collect();
        let issues = matching(Filter::Issues).count();
        panel()
            .child(
                row()
                    .flex_wrap()
                    .p(px(18.))
                    .child(bold(
                        if entries.len() == 1 {
                            "1 account".into()
                        } else {
                            format!("{} accounts", entries.len())
                        },
                        16.,
                        INK,
                    ))
                    .child(chip(
                        if issues == 1 {
                            "1 needs attention".into()
                        } else {
                            format!("{issues} need attention")
                        },
                        if issues > 0 { Tone::Warn } else { Tone::Good },
                    ))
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
                    .children(Filter::OPTIONS.map(|(filter, title)| {
                        let count = matching(filter).count();
                        segment(
                            title,
                            format!("{title} {count}"),
                            self.filter == filter,
                            move |v, _, cx| v.select_filter(filter, cx),
                            cx,
                        )
                        .px(px(6.))
                    })),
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
                        .child(label(self.filter.empty(&self.state, now), 14., MUTED)),
                )
            })
            .children(shown.into_iter().map(|entry| {
                let card = match entry {
                    Entry::OAuth(account) => self.oauth_row(entry, account, cx),
                    Entry::Api(group) => self.api_row(entry, group, cx),
                };
                let key = entry.key();
                card.id(key.clone())
                    .tab_index(0)
                    .cursor_pointer()
                    .group("account-card")
                    .hover(|s| s.bg(paint(CARD_HOVER)))
                    .focus(|s| s.border_color(paint(VIOLET)))
                    .on_click(cx.listener(move |v, _, _, cx| v.toggle(&key, cx)))
            }))
    }

    fn entry_header(&self, entry: &Entry, sub: String, cx: &Context<Self>) -> Div {
        let key = entry.key();
        let open = self.expanded.contains(&key);
        let indices = entry.indices(&self.state);
        let now = Utc::now();
        let (status, tone) = if let Some(t) = entry.timer(&self.state, now)
            && !entry.disabled()
        {
            let scope = if !t.account_wide() {
                "Model timer"
            } else if matches!(entry, Entry::Api(g) if g.keys.len() > 1) {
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
                    "enabled",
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
                    "enabled",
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
            .flex_1()
            .min_w_0()
            .child(badge.w(px(64.)).flex().justify_center())
            .when_some(entry.provider(), |d, provider| {
                d.child(match provider {
                    Provider::Claude => glyph("Claude", CLAUDE),
                    Provider::Codex => glyph("Codex", VIOLET),
                })
            })
            .child(
                stack()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(bold(entry.name().to_string(), 14., INK).truncate())
                    .when(!sub.is_empty(), |d| {
                        d.child(label(sub, 12., MUTED).truncate())
                    }),
            )
            .child(chip(status, tone))
            .child(
                glyph(if open { "up" } else { "down" }, MUTED)
                    .group_hover("account-card", |s| s.text_color(paint(VIOLET))),
            );
        stack()
            .px(px(18.))
            .py(px(12.))
            .gap(px(7.))
            .child(row().child(details).child(switch))
            .child(self.request_strip(&indices))
            .when_some(entry.weekly_bar(now), |d, bar| {
                d.child(
                    row()
                        .child(strip_label("Week"))
                        .child(bar.track())
                        .child(strip_value(bar.summary())),
                )
            })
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
                                "Stop the proxy to edit API keys. Live config changes block requests.",
                                12.,
                                MUTED,
                            )
                            .flex_1(),
                        )
                        .child(settings_link("api-settings", cx)),
                )
            })
    }

    fn account_models(&self, entry: &Entry, cx: &Context<Self>) -> Div {
        let key = format!("models:{}", entry.key());
        let open = self.expanded.contains(&key);
        let mut content = stack().gap(px(6.)).child(row().child(button(
            "account-models",
            "Models",
            if open { "up" } else { "down" },
            true,
            move |v, _, cx| v.toggle(&key, cx),
            cx,
        )));
        if !open {
            return content;
        }
        if entry.disabled() {
            return content.child(label("Enable this account to change models.", 12., MUTED));
        }
        match entry {
            Entry::OAuth(a) => {
                let Some(identity) = self
                    .state
                    .bound(&a.index)
                    .filter(|i| i.identity == a.identity && !i.disabled)
                else {
                    return content.child(label(
                        "Refresh to load current model access.",
                        12.,
                        MUTED,
                    ));
                };
                if identity.model_access.is_empty() {
                    return content.child(label(
                        "No editable models. Check provider support and exclusion rules.",
                        12.,
                        MUTED,
                    ));
                }
                content
                    .child(label(
                        "Only this sign-in. Each switch includes its aliases.",
                        12.,
                        MUTED,
                    ))
                    .child(self.model_rows(entry, None, &identity.model_access, cx))
            }
            Entry::Api(g) => {
                if g.issue.is_some() {
                    return content.child(label(
                        "Fix this provider before changing models.",
                        12.,
                        MUTED,
                    ));
                }
                if self.state.running {
                    content = content.child(
                        row()
                            .child(label("Stop the proxy to change API models.", 12., MUTED))
                            .child(settings_link("model-settings", cx)),
                    );
                }
                if g.kind == Kind::OpenAiCompatible {
                    let mut models: Vec<_> = g
                        .models
                        .iter()
                        .map(|m| m.name.clone())
                        .chain(g.disabled_models.iter().cloned())
                        .collect();
                    models.sort();
                    models.dedup();
                    let choices: Vec<_> = models
                        .into_iter()
                        .map(|id| ModelAccess {
                            enabled: !g.disabled_models.contains(&id),
                            id,
                        })
                        .collect();
                    return content
                        .child(label(
                            "All keys in this group share these models and aliases.",
                            12.,
                            MUTED,
                        ))
                        .child(self.model_rows(entry, None, &choices, cx));
                }
                if !g.disabled_models.is_empty() {
                    return content.child(label(
                        "Provider switches control this group. Review the configuration.",
                        12.,
                        MUTED,
                    ));
                }
                for (i, k) in g.keys.iter().enumerate() {
                    if g.keys.len() > 1 {
                        content =
                            content.child(bold(format!("Key {} · {}", i + 1, k.masked), 12., INK));
                    }
                    if k.all_excluded {
                        content =
                            content.child(label("All models excluded for this key.", 12., MUTED));
                        continue;
                    }
                    let known = self
                        .state
                        .known_models
                        .get(&k.id)
                        .map_or(&[][..], Vec::as_slice);
                    content = content.child(
                        self.model_rows(entry, Some(&k.id), &k.access.choices(known), cx)
                            .id(("key-models", i)),
                    );
                }
                content
            }
        }
    }

    fn model_rows(
        &self,
        entry: &Entry,
        key: Option<&String>,
        models: &[ModelAccess],
        cx: &Context<Self>,
    ) -> Div {
        if models.is_empty() {
            return label(
                "No models available. Start the proxy to load the catalog or check the configuration.",
                12.,
                MUTED,
            );
        }
        let revision = self.state.revision;
        stack()
            .gap(px(4.))
            .children(models.iter().enumerate().map(|(i, m)| {
                let model = m.id.clone();
                let enabled = !m.enabled;
                let ready = match entry {
                    Entry::OAuth(_) => !self.state.busy,
                    Entry::Api(_) => self.can_edit(),
                };
                let action = match entry {
                    Entry::OAuth(a) => ModelAction::OAuth(Command::SetModel {
                        index: a.index.clone(),
                        identity: a.identity.clone(),
                        model,
                        enabled,
                    }),
                    Entry::Api(g) => ModelAction::Api(Edit::ToggleModel {
                        group: g.id.clone(),
                        key: key.cloned(),
                        model,
                        enabled,
                    }),
                };
                row()
                    .child(label(m.id.clone(), 13., INK).flex_1().min_w_0().truncate())
                    .child(toggle_switch(
                        ("model", i),
                        m.enabled,
                        ready,
                        move |v, _, cx| match &action {
                            ModelAction::OAuth(command) => v.send(command.clone(), cx),
                            ModelAction::Api(edit) => {
                                v.send_edit(edit.clone(), revision, cx);
                            }
                        },
                        cx,
                    ))
            }))
    }

    fn oauth_row(&self, entry: &Entry, a: &Account, cx: &Context<Self>) -> Div {
        let sub = if entry.provider().is_none() {
            provider_title(&a.provider)
        } else {
            String::new()
        };
        let open = self.expanded.contains(&entry.key());
        let editable =
            self.state.running && !self.state.busy && a.availability == Availability::Enabled;
        let priority = a.priority;
        stack()
            .border_t_1()
            .border_color(paint(LINE))
            .child(self.entry_header(entry, sub, cx))
            .when(open, |d| {
                d.child(
                    stack()
                        .bg(paint(SOFT))
                        .group_hover("account-card", |s| s.bg(paint(CARD_HOVER)))
                        .px(px(18.))
                        .pl(px(92.))
                        .py(px(12.))
                        .gap(px(9.))
                        .child(fact("Usage", usage_section(a, Utc::now())))
                        .child(fact("Resets", self.reset_section(a, cx)))
                        .child(self.account_models(entry, cx))
                        .child(fact("Sign-in", label(a.health.auth_text(), 13., INK)))
                        .when(!self.state.automatic, |d| {
                            d.child(fact(
                                "Priority",
                                row()
                                    .child(button(
                                        "down",
                                        "−",
                                        "",
                                        editable && priority.checked_sub(1).is_some(),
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
                                        "up",
                                        "+",
                                        "",
                                        editable && priority.checked_add(1).is_some(),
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
                                    )),
                            ))
                        })
                        .child(fact("Account file", label(a.name.clone(), 12., MUTED)))
                        .child(self.request_detail(&a.index, cx))
                        .child(self.oauth_controls(a, cx)),
                )
            })
    }

    fn key_detail(&self, group: &ProviderGroup, k: usize, cx: &Context<Self>) -> Div {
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
                ("copy-key", k),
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
                ("api-check", k),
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

    fn api_row(&self, entry: &Entry, g: &ProviderGroup, cx: &Context<Self>) -> Div {
        let keys = match g.keys.len() {
            1 => "1 key".to_string(),
            n => format!("{n} keys"),
        };
        let sub = match g.kind {
            Kind::Claude => keys,
            Kind::OpenAiCompatible => format!("{} · {keys}", g.kind.title()),
        };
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
            .child(self.entry_header(entry, sub, cx))
            .when(open, |d| {
                d.child(
                    stack()
                        .bg(paint(SOFT))
                        .group_hover("account-card", |s| s.bg(paint(CARD_HOVER)))
                        .px(px(18.))
                        .pl(px(92.))
                        .py(px(12.))
                        .gap(px(9.))
                        .child(fact(
                            "Endpoint",
                            label(endpoint_text(&g.endpoint), 13., INK),
                        ))
                        .child(fact(
                            "Health",
                            label(health, 13., if g.issue.is_some() { RED } else { INK }),
                        ))
                        .child(fact(
                            "Keys",
                            stack()
                                .gap(px(12.))
                                .children((0..g.keys.len()).map(|k| self.key_detail(g, k, cx))),
                        ))
                        .child(self.account_models(entry, cx))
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
                                    "edit",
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
                                    "delete",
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
    fn reset_section(&self, a: &Account, cx: &Context<Self>) -> Div {
        if a.availability == Availability::Disabled {
            return label("Unavailable while disabled", 12., MUTED);
        }
        let ready = self.account_ready(a);
        match ResetState::new(&self.state, a, Utc::now()) {
            ResetState::Unknown => label("Unknown · select Check quota / health", 12., MUTED),
            ResetState::NoneAvailable => label("No resets available", 12., MUTED),
            ResetState::Available {
                total,
                items,
                redeemable,
            } => stack()
                .gap(px(8.))
                .child(row().child(chip(format!("{total} available"), Tone::Good)))
                .children(
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(i, credit)| self.reset_row(a, i, credit, ready && redeemable, cx)),
                ),
        }
    }

    fn reset_row(
        &self,
        a: &Account,
        i: usize,
        credit: &Credit,
        ready: bool,
        cx: &Context<Self>,
    ) -> Div {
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
        let text = stack()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(bold(credit.label.clone(), 13., INK))
            .child(label(credit_meta(credit), 12., MUTED));
        let account = a.clone();
        let credit = credit.clone();
        row().child(text).child(button(
            ("redeem", i),
            "Use reset",
            "",
            ready && credit.count > 0,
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
        ))
    }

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
            .child(strip_label("1h"))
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
            .child(strip_value(rate))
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
    use super::{
        Entry, Filter, QuotaBarState, Requests, ResetState, Snapshot, UsageBarRow, Utc, credit_meta,
    };
    use crate::ui::{AMBER, RED, VIOLET};
    use crate::worker::{Account, Availability, Credit};
    use chrono::{DateTime, Duration};
    use serde_json::json;

    fn demo() -> Snapshot {
        let (commands, snapshots, handle) = crate::worker::launch(&crate::Mode::Demo);
        let state = snapshots.recv().unwrap();
        drop(commands);
        handle.join().unwrap();
        state
    }

    fn account<'a>(state: &'a Snapshot, name: &str) -> &'a Account {
        state.accounts.iter().find(|a| a.name == name).unwrap()
    }

    #[test]
    fn usage_rows_show_every_window_in_order_and_expire_each_at_its_own_reset() {
        let now = Utc::now();
        let reset = now + Duration::days(5) + Duration::hours(4) + Duration::minutes(1);
        let active = |used_percent| QuotaBarState::Active {
            used_percent,
            resets_at: reset,
        };
        assert_eq!(active(42.).detail(now), "42% used · 5d:04h:01m");
        assert_eq!(
            active(100.).detail(reset - Duration::seconds(30)),
            "100% used · <1m"
        );
        assert_eq!(
            active(7.).detail(reset - Duration::minutes(61)),
            "7% used · 1h:01m"
        );
        let state = demo();
        let work = account(&state, "claude-work.json");
        let later = now + Duration::hours(4);
        let rows = UsageBarRow::all(work, later);
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Weekly", "5h", "Opus", "Fable"]);
        assert!(rows[0].state.detail(later).starts_with("42% used · "));
        assert_eq!(rows[1].state, QuotaBarState::Unknown);
        assert_eq!(rows[1].state.detail(later), "Unknown");
        assert!(rows[2].state.detail(later).starts_with("63% used · 3d:"));
        assert!(rows[3].state.detail(later).starts_with("12% used · 5d:"));

        let mut sonnet = work.clone();
        let mut extra = sonnet.additional.scoped[0].clone();
        extra.name = "Sonnet".into();
        sonnet.additional.scoped.push(extra);
        let names: Vec<_> = UsageBarRow::all(&sonnet, now)
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["Weekly", "5h", "Opus", "Fable", "Sonnet"]);

        let mut disabled = work.clone();
        disabled.availability = Availability::Disabled;
        assert!(
            UsageBarRow::all(&disabled, now)
                .iter()
                .all(|r| r.state == QuotaBarState::Disabled && r.state.detail(now) == "Disabled")
        );
        let codex = account(&state, "codex-night.json");
        let names: Vec<_> = UsageBarRow::all(codex, now)
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["Weekly", "5h"]);
    }

    #[test]
    fn resets_list_usable_credits_only_for_the_checked_identity() {
        let mut state = demo();
        let now = Utc::now();
        let work = account(&state, "claude-work.json").clone();
        let ResetState::Available {
            total,
            items,
            redeemable,
        } = ResetState::new(&state, &work, now)
        else {
            panic!("demo has a reset");
        };
        assert_eq!((total, items.len(), redeemable), (2, 1, true));
        assert_eq!(items[0].label, "Weekly reset (demo)");
        assert!(credit_meta(items[0]).starts_with("2 left · Expires "));

        let template = items[0].clone();
        let credit = |count, expires: &str| Credit {
            count,
            expires: expires.into(),
            label: "5-hour reset".into(),
            ..template.clone()
        };
        assert_eq!(credit_meta(&credit(1, "")), "1 left");
        assert_eq!(credit_meta(&credit(1, "soon")), "1 left · Expires soon");
        let credits = &mut state.credits.get_mut(&work.index).unwrap().credits;
        credits.push(credit(3, &(now - Duration::hours(1)).to_rfc3339()));
        credits.push(credit(0, ""));
        credits.push(credit(4, ""));
        let ResetState::Available { total, items, .. } = ResetState::new(&state, &work, now) else {
            panic!("usable resets remain");
        };
        assert_eq!(total, 6);
        assert_eq!(items.iter().map(|c| c.count).collect::<Vec<_>>(), [2, 4]);

        let credits = &mut state.credits.get_mut(&work.index).unwrap().credits;
        credits.iter_mut().for_each(|c| c.count = 0);
        assert_eq!(
            ResetState::new(&state, &work, now),
            ResetState::NoneAvailable
        );

        let mut other = work.clone();
        other.identity = "changed".into();
        assert_eq!(ResetState::new(&state, &other, now), ResetState::Unknown);
        state.credits.get_mut(&work.index).unwrap().known = false;
        assert_eq!(ResetState::new(&state, &work, now), ResetState::Unknown);
    }

    #[test]
    fn weekly_bar_shows_used_share_with_warning_tones_and_hides_stale_windows() {
        let now = Utc::now();
        let reset = now + Duration::days(3);
        let state = demo();
        let template = &state.accounts[0];
        let bar = |availability, usage: Option<(f64, DateTime<Utc>)>| {
            let mut account = template.clone();
            account.availability = availability;
            account.health.usage = usage.and_then(|(used, resets_at)| {
                let mut window = template.health.usage.clone()?;
                window.used_percent = used;
                window.resets_at = resets_at;
                Some(window)
            });
            Entry::OAuth(&account).weekly_bar(now).unwrap()
        };
        let normal = bar(Availability::Enabled, Some((23., reset)));
        assert_eq!(
            (normal.summary(), normal.swatch()),
            ("23% used".into(), VIOLET)
        );
        let high = bar(Availability::Enabled, Some((80., reset)));
        assert_eq!((high.summary(), high.swatch()), ("80% used".into(), AMBER));
        let fine = bar(Availability::Enabled, Some((99.95, reset)));
        assert_eq!(
            (fine.summary(), fine.swatch()),
            (">99.9% used".into(), AMBER)
        );
        let exhausted = bar(Availability::Enabled, Some((100., reset)));
        assert_eq!(
            (exhausted.summary(), exhausted.swatch()),
            ("100% used".into(), RED)
        );
        assert_eq!(
            bar(Availability::Enabled, Some((140., reset))).used(),
            Some(100.)
        );
        assert_eq!(
            bar(Availability::Enabled, Some((-5., reset))).used(),
            Some(0.)
        );
        for usage in [Some((40., now)), Some((f64::NAN, reset)), None] {
            assert_eq!(bar(Availability::Enabled, usage), QuotaBarState::Unknown);
        }
        assert_eq!(bar(Availability::Enabled, None).summary(), "—");
        let disabled = bar(Availability::Disabled, Some((40., reset)));
        assert_eq!(
            (disabled.summary(), disabled),
            ("Disabled".into(), QuotaBarState::Disabled)
        );

        for entry in state.entries() {
            assert_eq!(
                entry.weekly_bar(now).is_some(),
                matches!(entry, Entry::OAuth(_))
            );
        }
    }

    #[test]
    fn filters_count_api_groups_once_and_only_codex_sign_ins_as_codex() {
        let mut state = demo();
        state.providers[2].name = "Codex".into();
        let now = Utc::now();
        let entries = state.entries();
        let counts = Filter::OPTIONS.map(|(filter, title)| {
            (
                title,
                entries
                    .iter()
                    .filter(|e| e.matches(filter, &state, now))
                    .count(),
            )
        });
        assert_eq!(
            counts,
            [
                ("All", 11),
                ("Claude", 5),
                ("Codex", 4),
                ("API key", 4),
                ("Disabled", 3),
                ("Cooldown", 2),
                ("Issues", 6),
            ]
        );
        assert!(
            entries
                .iter()
                .filter(|e| e.matches(Filter::Codex, &state, now))
                .all(|e| !e.matches(Filter::ApiKey, &state, now))
        );
    }

    #[test]
    fn account_alert_tracks_cooldowns_and_issues_across_all_providers() {
        let mut state = demo();
        let now = Utc::now();
        state.accounts.clear();
        let issue = state.providers.iter().find_map(|g| g.issue).unwrap();
        state.providers.retain(|g| g.enabled() && g.issue.is_none());
        assert!(state.needs_attention(now));
        assert!(!state.needs_attention(now + Duration::seconds(16)));
        state.providers[0].issue = Some(issue);
        assert!(state.needs_attention(now + Duration::seconds(16)));
    }

    #[test]
    fn cooldowns_cover_credentials_and_individual_key_models_only_while_fresh() {
        let mut state = demo();
        let now = Utc::now();
        let cooling = |s: &Snapshot, at| {
            s.entries()
                .iter()
                .filter(|e| e.matches(Filter::Cooldown, s, at))
                .map(|e| e.name().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            cooling(&state, now),
            ["night@example.com", "Anthropic direct"]
        );
        assert!(cooling(&state, now + Duration::seconds(16)).is_empty());
        let later = now + Duration::minutes(9);
        state.activity.until = later.to_rfc3339();
        assert_eq!(cooling(&state, later), ["night@example.com"]);
        state
            .accounts
            .iter_mut()
            .find(|a| a.name == "codex-night.json")
            .unwrap()
            .identity = "changed".into();
        assert!(cooling(&state, later).is_empty());
        state.running = false;
        state.activity.until = now.to_rfc3339();
        assert!(cooling(&state, now).is_empty());
    }

    #[test]
    fn cards_follow_applied_priorities_and_keep_ids_and_api_order() {
        let mut state = demo();
        state.accounts.reverse();
        for account in &mut state.accounts {
            account.priority = match account.name.as_str() {
                "codex-backup.json" => i32::MAX,
                "claude-work.json" | "codex-night.json" => 5,
                _ => -2,
            };
        }
        let before = state.accounts.clone();
        for automatic in [true, false] {
            state.automatic = automatic;
            let entries = state.entries();
            let keys = entries.iter().map(|e| e.key()).collect::<Vec<_>>();
            assert_eq!(
                &keys[..7],
                [
                    "oauth:claude-work.json",
                    "oauth:claude-lab.json",
                    "oauth:claude-personal.json",
                    "oauth:codex-night.json",
                    "oauth:codex-dev.json",
                    "oauth:codex-team.json",
                    "oauth:codex-backup.json",
                ]
            );
            assert_eq!(
                &keys[7..],
                state
                    .providers
                    .iter()
                    .map(|g| format!("api:{}", g.keys.first().map_or(&g.id, |k| &k.id)))
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(state.accounts, before);
    }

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
