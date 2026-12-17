use gpui::{prelude::*, *};

use crate::ui::*;
use crate::worker::{
    Account, Availability, Check, Command, Cooldown, Credit, DisabledReason, Edit, Endpoint, Kind,
    ModelAccess, Provider, ProviderGroup, Unknown, short_time,
};
use crate::{Filter, Relay, Snapshot};
use chrono::{DateTime, Utc};
use std::cmp::Reverse;

impl Filter {
    const OPTIONS: [(Self, &'static str); 8] = [
        (Self::All, "All"),
        (Self::Claude, "Claude"),
        (Self::Codex, "Codex"),
        (Self::Gemini, "Gemini"),
        (Self::ApiKey, "API key"),
        (Self::Disabled, "Disabled"),
        (Self::Cooldown, "Cooldown"),
        (Self::Issues, "Issues"),
    ];

    fn empty(self, state: &Snapshot, now: DateTime<Utc>) -> &'static str {
        match self {
            Self::All => "Sign in with Claude, Codex or Gemini, or add an API provider.",
            Self::Claude => "No Claude accounts or API providers.",
            Self::Codex => "No Codex accounts.",
            Self::Gemini => "No Gemini accounts.",
            Self::ApiKey => "No API providers. Select API provider above to add one.",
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

impl ModelAction {
    fn new(entry: &Entry, key: Option<&String>, models: Vec<String>, enabled: bool) -> Self {
        match entry {
            Entry::OAuth(a) => Self::OAuth(Command::SetModels {
                index: a.index.clone(),
                identity: a.identity.clone(),
                models,
                enabled,
            }),
            Entry::Api(g) => Self::Api(Edit::SetModels {
                group: g.id.clone(),
                key: key.cloned(),
                models,
                enabled,
            }),
        }
    }

    fn run(&self, v: &mut Relay, revision: u64, cx: &mut Context<Relay>) {
        match self {
            Self::OAuth(command) => v.send(command.clone(), cx),
            Self::Api(edit) => {
                v.send_edit(edit.clone(), revision, cx);
            }
        }
    }
}

fn switch_targets(models: &[ModelAccess], enabled: bool) -> Vec<String> {
    models
        .iter()
        .filter(|m| m.enabled != enabled)
        .map(|m| m.id.clone())
        .collect()
}

pub enum Entry<'a> {
    OAuth(&'a Account),
    Api(&'a ProviderGroup),
}

impl Entry<'_> {
    pub(crate) fn key(&self) -> String {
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
            Self::OAuth(a)
                if a.health.usage.is_none()
                    && !Provider::parse(&a.provider).is_some_and(Provider::has_weekly_quota) =>
            {
                None
            }
            Self::OAuth(a) => Some(QuotaBarState::new(
                a,
                a.health
                    .usage
                    .as_ref()
                    .map(|u| (u.used_percent, Some(u.resets_at))),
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
            Filter::Gemini => self.provider() == Some(Provider::Antigravity),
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
                    (_, _, Check::Ok) | (_, Check::Ok, Check::Unknown(Unknown::Unsupported)) => {
                        Tone::Good
                    }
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
        resets_at: Option<DateTime<Utc>>,
    },
    Disabled,
    Unknown,
}

impl QuotaBarState {
    fn new(a: &Account, window: Option<(f64, Option<DateTime<Utc>>)>, now: DateTime<Utc>) -> Self {
        if a.availability == Availability::Disabled {
            return Self::Disabled;
        }
        window
            .filter(|(used, reset)| {
                Provider::parse(&a.provider).is_some()
                    && reset.is_none_or(|reset| reset > now)
                    && used.is_finite()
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

    fn reset_summary(&self, now: DateTime<Utc>) -> String {
        match self {
            Self::Active {
                resets_at: Some(reset),
                ..
            } => compact_countdown(*reset, now),
            Self::Active { .. } | Self::Disabled | Self::Unknown => String::new(),
        }
    }

    fn detail(&self, now: DateTime<Utc>) -> (String, Option<String>) {
        match self {
            Self::Active {
                used_percent,
                resets_at,
            } => (
                format!("{}% used", percent(*used_percent)),
                resets_at.map(|reset| countdown(reset, now)),
            ),
            Self::Disabled => ("Disabled".into(), None),
            Self::Unknown => ("Unknown".into(), None),
        }
    }

    fn track(&self, height: f32) -> Div {
        div()
            .flex_1()
            .h(px(height))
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
            .map(|u| (u.used_percent, Some(u.resets_at)));
        let five_hour = a
            .additional
            .five_hour
            .map(|w| (w.used_percent, Some(w.resets_at)));
        [bar("Weekly", weekly), bar("5h", five_hour)]
            .into_iter()
            .chain(a.additional.scoped.iter().map(|s| {
                bar(
                    &s.name,
                    Some((s.window.used_percent, Some(s.window.resets_at))),
                )
            }))
            .collect()
    }

    fn groups(a: &Account, now: DateTime<Utc>) -> Vec<(&str, Vec<Self>)> {
        a.additional
            .groups
            .iter()
            .map(|group| {
                let rows = group
                    .windows
                    .iter()
                    .map(|w| Self {
                        name: w.label.clone(),
                        state: QuotaBarState::new(a, Some((w.used_percent, w.resets_at)), now),
                    })
                    .collect();
                (group.name.as_str(), rows)
            })
            .collect()
    }

    fn view(&self, now: DateTime<Utc>) -> Div {
        let (used, reset) = self.state.detail(now);
        let used = if matches!(self.state, QuotaBarState::Active { .. }) {
            bold(used, 12., INK)
        } else {
            label(used, 12., MUTED)
        };
        row()
            .child(
                label(self.name.clone(), 12., INK)
                    .w(px(76.))
                    .flex_shrink_0()
                    .truncate(),
            )
            .child(self.state.track(7.))
            .child(
                row()
                    .gap(px(4.))
                    .min_w(px(152.))
                    .flex_shrink_0()
                    .justify_end()
                    .child(used.whitespace_nowrap())
                    .when_some(reset, |d, reset| {
                        d.child(label(format!("· {reset}"), 12., MUTED).whitespace_nowrap())
                    }),
            )
    }
}

fn reset_badge(state: Option<&ResetState>) -> (String, Tone) {
    match state {
        None => ("Disabled".into(), Tone::Quiet),
        Some(ResetState::Unknown) => ("Not checked".into(), Tone::Quiet),
        Some(ResetState::NoneAvailable) => ("None".into(), Tone::Quiet),
        Some(ResetState::Available { total, .. }) => (format!("{total} available"), Tone::Good),
    }
}

enum Models {
    Unavailable(&'static str),
    Sets(Vec<ModelSet>),
}

enum Heading {
    Title(String),
    Hint(&'static str),
}

struct ModelSet {
    key: Option<String>,
    heading: Option<Heading>,
    access: Result<Vec<ModelAccess>, &'static str>,
}

impl Models {
    fn single(hint: &'static str, models: Vec<ModelAccess>) -> Self {
        Self::Sets(vec![ModelSet {
            key: None,
            heading: Some(Heading::Hint(hint)),
            access: Ok(models),
        }])
    }

    fn summary(&self) -> Option<(String, Tone)> {
        let Self::Sets(sets) = self else {
            return None;
        };
        let (on, total) = sets
            .iter()
            .filter_map(|s| s.access.as_ref().ok())
            .flatten()
            .fold((0, 0), |(on, total), m| {
                (on + usize::from(m.enabled), total + 1)
            });
        (total > 0).then(|| {
            (
                format!("{on}/{total} enabled"),
                if on < total { Tone::Warn } else { Tone::Quiet },
            )
        })
    }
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

const STRIP_VALUE: f32 = 78.;

fn strip_value(text: String) -> Div {
    row()
        .w(px(STRIP_VALUE))
        .flex_shrink_0()
        .justify_end()
        .child(label(text, 11., MUTED).whitespace_nowrap())
}

pub(crate) fn percent(value: f64) -> String {
    if value > 0. && value < 0.1 {
        "<0.1".into()
    } else if value > 99.9 && value < 100. {
        ">99.9".into()
    } else {
        format!("{value:.1}").trim_end_matches(".0").to_owned()
    }
}

pub(crate) fn countdown(reset: DateTime<Utc>, now: DateTime<Utc>) -> String {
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

fn compact_countdown(reset: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let minutes = (reset - now).num_minutes().max(0);
    let (days, hours, mins) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    match (days, hours, mins) {
        (0, 0, 0) => "<1m left".into(),
        (0, 0, m) => format!("{m}m left"),
        (0, h, 0) => format!("{h}h left"),
        (0, h, m) => format!("{h}h{m}m left"),
        (d, 0, 0) => format!("{d}d left"),
        (d, 0, m) => format!("{d}d{m}m left"),
        (d, h, _) => format!("{d}d{h}h left"),
    }
}

fn provider_short(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude",
        Provider::Codex => "Codex",
        Provider::Antigravity => "Gemini",
    }
}

pub fn provider_glyph(provider: Provider) -> Svg {
    let color = match provider {
        Provider::Claude => CLAUDE,
        Provider::Codex => VIOLET,
        Provider::Antigravity => GEMINI,
    };
    glyph(provider_short(provider), color)
}

pub fn provider_title(name: &str) -> String {
    match Provider::parse(name) {
        Some(Provider::Antigravity) => "Gemini (agy)".into(),
        Some(provider) => provider_short(provider).into(),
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
                Provider::ALL
                    .iter()
                    .position(|p| p.name() == a.provider)
                    .unwrap_or(Provider::ALL.len()),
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
                    .child(
                        row()
                            .gap(px(6.))
                            .child(label("Add", 13., MUTED))
                            .children(Provider::ALL.map(|provider| {
                                let title = provider_short(provider);
                                button(
                                    provider.name(),
                                    title,
                                    title,
                                    can_login,
                                    move |v, _, cx| v.send(Command::Login(provider), cx),
                                    cx,
                                )
                            }))
                            .child(button(
                                "add-provider",
                                "API provider",
                                "key",
                                !self.state.busy,
                                |v, window, cx| v.open_editor(None, window, cx),
                                cx,
                            )),
                    ),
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
                match entry {
                    Entry::OAuth(account) => self.oauth_row(entry, account, cx),
                    Entry::Api(group) => self.api_row(entry, group, cx),
                }
                .id(entry.key())
            }))
    }

    fn account_ready(&self, a: &Account) -> bool {
        self.state.running
            && !self.state.busy
            && self
                .state
                .bound(&a.index)
                .is_some_and(|i| !a.identity.is_empty() && i.identity == a.identity)
    }

    fn entry_header(&self, entry: &Entry, sub: String, cx: &Context<Self>) -> Stateful<Div> {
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
        let icon = match (entry, entry.provider()) {
            (_, Some(provider)) => provider_glyph(provider),
            (Entry::Api(_), None) => glyph("key", MUTED),
            (Entry::OAuth(_), None) => glyph("Accounts", MUTED),
        };
        let weekly = entry.weekly_bar(now);
        let details = row()
            .flex_1()
            .min_w_0()
            .child(icon)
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
            .border_t_1()
            .border_color(paint(LINE))
            .child(row().child(details).child(switch))
            .child(
                self.request_strip(&indices)
                    .when_some(weekly, |d, bar| d.child(strip_value(bar.reset_summary(now)))),
            )
            .when_some(weekly, |d, bar| {
                d.child(
                    row()
                        .child(strip_label("Week"))
                        .child(bar.track(6.))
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
            .id("header")
            .tab_index(0)
            .cursor_pointer()
            .group("account-card")
            .hover(|s| s.bg(paint(CARD_HOVER)))
            .focus(|s| s.border_color(paint(VIOLET)))
            .on_click(cx.listener(move |v, _, _, cx| v.toggle(&key, cx)))
    }

    fn models(&self, entry: &Entry) -> Models {
        if entry.disabled() {
            return Models::Unavailable("Enable this account to change models.");
        }
        match entry {
            Entry::OAuth(a) => match self
                .state
                .bound(&a.index)
                .filter(|i| i.identity == a.identity && !i.disabled)
            {
                None => Models::Unavailable("Refresh to load current model access."),
                Some(i) if i.model_access.is_empty() => Models::Unavailable(
                    "No editable models. Check provider support and exclusion rules.",
                ),
                Some(i) => Models::single(
                    "Only this sign-in. Each switch includes its aliases.",
                    i.model_access.clone(),
                ),
            },
            Entry::Api(g) if g.issue.is_some() => {
                Models::Unavailable("Fix this provider before changing models.")
            }
            Entry::Api(g) if g.kind == Kind::OpenAiCompatible => {
                let mut models: Vec<_> = g
                    .models
                    .iter()
                    .map(|m| m.name.clone())
                    .chain(g.disabled_models.iter().cloned())
                    .collect();
                models.sort();
                models.dedup();
                Models::single(
                    "All keys in this group share these models and aliases.",
                    models
                        .into_iter()
                        .map(|id| ModelAccess {
                            enabled: !g.disabled_models.contains(&id),
                            id,
                        })
                        .collect(),
                )
            }
            Entry::Api(g) if !g.disabled_models.is_empty() => Models::Unavailable(
                "Provider switches control this group. Review the configuration.",
            ),
            Entry::Api(g) => Models::Sets(
                g.keys
                    .iter()
                    .enumerate()
                    .map(|(i, k)| ModelSet {
                        key: Some(k.id.clone()),
                        heading: (g.keys.len() > 1)
                            .then(|| Heading::Title(format!("Key {} · {}", i + 1, k.masked))),
                        access: if k.all_excluded {
                            Err("All models excluded for this key.")
                        } else {
                            let known = self
                                .state
                                .known_models
                                .get(&k.id)
                                .map_or(&[][..], Vec::as_slice);
                            Ok(k.access.choices(known))
                        },
                    })
                    .collect(),
            ),
        }
    }

    fn models_card(&self, entry: &Entry, cx: &Context<Self>) -> Div {
        let key = format!("models:{}", entry.key());
        let open = self.expanded.contains(&key);
        let models = self.models(entry);
        let header = row()
            .id("models-toggle")
            .tab_index(0)
            .cursor_pointer()
            .group("models-toggle")
            .child(bold("Models", 12., INK))
            .when_some(models.summary(), |d, (text, tone)| {
                d.child(chip(text, tone))
            })
            .child(div().flex_1())
            .child(
                glyph(if open { "up" } else { "down" }, MUTED)
                    .group_hover("models-toggle", |s| s.text_color(paint(VIOLET))),
            )
            .on_click(cx.listener(move |v, _, _, cx| v.toggle(&key, cx)));
        let card = subcard().child(header);
        if !open {
            return card;
        }
        let body = stack()
            .gap(px(6.))
            .pt(px(8.))
            .border_t_1()
            .border_color(paint(LINE));
        let body = match models {
            Models::Unavailable(text) => body.child(label(text, 12., MUTED)),
            Models::Sets(sets) => body
                .when(self.state.running && matches!(entry, Entry::Api(_)), |d| {
                    d.child(
                        row()
                            .child(
                                label("Stop the proxy to change API models.", 12., MUTED).flex_1(),
                            )
                            .child(settings_link("model-settings", cx)),
                    )
                })
                .children(sets.into_iter().enumerate().map(|(i, set)| {
                    let heading = set.heading.map(|h| match h {
                        Heading::Title(title) => bold(title, 12., INK),
                        Heading::Hint(hint) => label(hint, 12., MUTED),
                    });
                    let models = stack().id(("key-models", i)).gap(px(6.));
                    match set.access {
                        Ok(list) if !list.is_empty() => models
                            .child(
                                row()
                                    .gap(px(6.))
                                    .child(div().flex_1().min_w_0().children(heading))
                                    .children([true, false].map(|enabled| {
                                        self.bulk_button(entry, set.key.as_ref(), &list, enabled, cx)
                                    })),
                            )
                            .child(self.model_rows(entry, set.key.as_ref(), &list, cx)),
                        Ok(_) => models.children(heading).child(label(
                            "No models available. Start the proxy to load the catalog or check the configuration.",
                            12.,
                            MUTED,
                        )),
                        Err(note) => models.children(heading).child(label(note, 12., MUTED)),
                    }
                })),
        };
        card.child(body)
    }

    fn models_ready(&self, entry: &Entry) -> bool {
        match entry {
            Entry::OAuth(_) => !self.state.busy,
            Entry::Api(_) => self.can_edit(),
        }
    }

    fn bulk_button(
        &self,
        entry: &Entry,
        key: Option<&String>,
        models: &[ModelAccess],
        enabled: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let targets = switch_targets(models, enabled);
        let ready = self.models_ready(entry) && !targets.is_empty();
        let action = ModelAction::new(entry, key, targets, enabled);
        let revision = self.state.revision;
        let (id, title) = if enabled {
            ("enable-all", "Enable all")
        } else {
            ("disable-all", "Disable all")
        };
        button(
            id,
            title,
            "",
            ready,
            move |v, _, cx| action.run(v, revision, cx),
            cx,
        )
    }

    fn model_rows(
        &self,
        entry: &Entry,
        key: Option<&String>,
        models: &[ModelAccess],
        cx: &Context<Self>,
    ) -> Div {
        let revision = self.state.revision;
        let ready = self.models_ready(entry);
        stack()
            .gap(px(4.))
            .children(models.iter().enumerate().map(|(i, m)| {
                let action = ModelAction::new(entry, key, vec![m.id.clone()], !m.enabled);
                row()
                    .child(label(m.id.clone(), 13., INK).flex_1().min_w_0().truncate())
                    .child(toggle_switch(
                        ("model", i),
                        m.enabled,
                        ready,
                        move |v, _, cx| action.run(v, revision, cx),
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
        let ready = self.account_ready(a);
        let quota = entry.provider().is_some_and(Provider::has_weekly_quota);
        let usage = quota || entry.provider() == Some(Provider::Antigravity);
        stack()
            .child(self.entry_header(entry, sub, cx))
            .when(open, |d| {
                d.child(
                    drawer()
                        .when(matches!(a.health.auth, Check::Failed(_)), |d| {
                            d.child(
                                notice(a.health.auth_text(), Tone::Bad).when_some(
                                    relink(a),
                                    |d, relink| {
                                        d.child(button(
                                            "relink-alert",
                                            "Relink",
                                            "",
                                            ready,
                                            relink,
                                            cx,
                                        ))
                                    },
                                ),
                            )
                        })
                        .when_some(self.cooldown_alert(&a.index, cx), |d, alert| d.child(alert))
                        .child(self.usage_card(a, quota, usage, ready, cx))
                        .when(quota, |d| d.child(self.reset_card(a, ready, cx)))
                        .child(self.models_card(entry, cx))
                        .when(!self.state.automatic, |d| {
                            d.child(self.priority_stepper(a, cx))
                        })
                        .child(
                            row()
                                .child(label(a.name.clone(), 11., MUTED).flex_1().min_w_0().truncate())
                                .when_some(relink(a), |d, relink| {
                                    d.child(button("relink", "Relink", "", ready, relink, cx))
                                })
                                .child(button(
                                    "rename",
                                    "Rename",
                                    "",
                                    ready,
                                    account_command(
                                        a,
                                        "Rename",
                                        "label",
                                        String::new(),
                                        "Change the label for this Relay sign-in.",
                                    ),
                                    cx,
                                ))
                                .child(danger_button(
                                    "delete",
                                    "Delete…",
                                    ready,
                                    account_command(
                                        a,
                                        "Delete",
                                        "delete",
                                        a.name.clone(),
                                        "Delete only this Relay sign-in. Sign in again to restore access.",
                                    ),
                                    cx,
                                )),
                        ),
                )
            })
    }

    fn usage_card(
        &self,
        a: &Account,
        quota: bool,
        usage: bool,
        ready: bool,
        cx: &Context<Self>,
    ) -> Div {
        let now = Utc::now();
        let groups = UsageBarRow::groups(a, now);
        let reason = match (quota, a.availability, a.health.quota) {
            (true, Availability::Enabled, Check::Unknown(why)) => Some(why.to_string()),
            (false, Availability::Enabled, _) if usage && groups.is_empty() => {
                Some(match a.checked_at {
                    Some(_) => {
                        "Quota details unavailable. Check again, or Relink if this continues."
                            .into()
                    }
                    None => "Select Check quota to load usage.".into(),
                })
            }
            _ => None,
        };
        let (title, action) = if usage {
            ("Usage", "Check quota")
        } else {
            ("Sign-in", "Check sign-in")
        };
        let index = a.index.clone();
        subcard()
            .child(
                row()
                    .child(bold(title, 12., INK))
                    .child(div().flex_1())
                    .when_some(a.checked_at, |d, at| {
                        d.child(label(format!("Checked {}", short_time(at)), 11., MUTED))
                    })
                    .child(button(
                        "oauth-check",
                        action,
                        "Refresh",
                        ready && a.availability == Availability::Enabled,
                        move |v, _, cx| v.send(Command::CheckAccounts(Some(index.clone())), cx),
                        cx,
                    )),
            )
            .when(quota, |d| {
                d.children(UsageBarRow::all(a, now).iter().map(|bar| bar.view(now)))
            })
            .children(groups.into_iter().map(|(name, rows)| {
                stack()
                    .gap(px(6.))
                    .pt(px(4.))
                    .child(bold(name.to_owned(), 12., MUTED))
                    .children(rows.iter().map(|bar| bar.view(now)))
            }))
            .when_some(reason, |d, why| d.child(label(why, 12., MUTED)))
            .when_some(self.state.checks.get(&a.index), |d, note| {
                d.child(label(note.clone(), 11., MUTED))
            })
    }

    fn reset_card(&self, a: &Account, ready: bool, cx: &Context<Self>) -> Div {
        let state = (a.availability != Availability::Disabled)
            .then(|| ResetState::new(&self.state, a, Utc::now()));
        let (badge, tone) = reset_badge(state.as_ref());
        let header = row()
            .child(bold("Resets", 12., INK))
            .child(chip(badge, tone))
            .child(div().flex_1())
            .when(a.provider == "claude", |d| {
                let command = Command::OpenUsage {
                    index: a.index.clone(),
                    identity: a.identity.clone(),
                };
                d.child(button(
                    "usage-page",
                    "Usage page",
                    "open",
                    ready,
                    move |v, _, cx| v.send(command.clone(), cx),
                    cx,
                ))
            });
        let card = subcard().child(header);
        let note = |text| label(text, 12., MUTED);
        match state {
            None => card.child(note("Unavailable while account is disabled.")),
            Some(ResetState::Unknown) => {
                card.child(note("Select Check quota above to load reset credits."))
            }
            Some(ResetState::NoneAvailable) => {
                card.child(note("No reset credits available on this account."))
            }
            Some(ResetState::Available {
                items, redeemable, ..
            }) => card.children(items.into_iter().enumerate().map(|(i, credit)| {
                self.reset_row(a, i, credit, ready && redeemable, cx)
                    .when(i > 0, |d| {
                        d.pt(px(8.)).border_t_1().border_color(paint(LINE))
                    })
            })),
        }
    }

    fn priority_stepper(&self, a: &Account, cx: &Context<Self>) -> Div {
        let editable =
            self.state.running && !self.state.busy && a.availability == Availability::Enabled;
        let priority = a.priority;
        let step = |id, title, next: Option<i32>| {
            let name = a.name.clone();
            button(
                id,
                title,
                "",
                editable && next.is_some(),
                move |v, _, cx| {
                    if let Some(next) = next {
                        v.send(Command::SetPriority(name.clone(), next), cx)
                    }
                },
                cx,
            )
        };
        subcard().child(
            row()
                .child(
                    stack()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(bold("Priority", 12., INK))
                        .child(label("Higher goes first", 11., MUTED)),
                )
                .child(step("down", "−", priority.checked_sub(1)))
                .child(bold(priority.to_string(), 14., INK))
                .child(step("up", "+", priority.checked_add(1))),
        )
    }

    fn key_detail(&self, group: &ProviderGroup, k: usize, cx: &Context<Self>) -> Div {
        let key = &group.keys[k];
        let id = key.id.clone();
        let index = self.state.key_index(&key.id).filter(|_| !key.all_excluded);
        let ready = !self.state.busy
            && group.enabled()
            && index
                .as_ref()
                .is_some_and(|i| self.state.bound(i).is_some());
        let selected = index.clone();
        stack()
            .gap(px(6.))
            .pt(px(8.))
            .border_t_1()
            .border_color(paint(LINE))
            .child(
                row()
                    .child(
                        label(key.masked.clone(), 13., INK)
                            .font_family("Menlo")
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(button(
                        ("copy-key", k),
                        "Copy",
                        "copy",
                        !self.state.busy && !self.state.demo,
                        move |v, _, cx| v.send(Command::CopyApiKey(id.clone()), cx),
                        cx,
                    ))
                    .child(button(
                        ("api-check", k),
                        "Check key",
                        "",
                        ready,
                        move |v, _, cx| {
                            if let Some(index) = &selected {
                                v.send(Command::CheckAccounts(Some(index.clone())), cx)
                            }
                        },
                        cx,
                    )),
            )
            .when(key.ignored_flag, |d| {
                d.child(label(
                    "The proxy ignores this key’s disabled flag.",
                    12.,
                    MUTED,
                ))
            })
            .when(key.all_excluded, |d| {
                d.child(label("Disabled · All models excluded", 12., MUTED))
            })
            .when_some(index, |d, index| {
                d.when(group.keys.len() > 1, |d| {
                    d.child(self.request_strip(std::slice::from_ref(&index)))
                })
                .when_some(self.cooldown_alert(&index, cx), |d, alert| d.child(alert))
                .when_some(self.state.checks.get(&index), |d, note| {
                    d.child(label(note.clone(), 12., MUTED))
                })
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
        stack()
            .child(self.entry_header(entry, sub, cx))
            .when(open, |d| {
                d.child(
                    drawer()
                        .when_some(g.issue, |d, issue| {
                            d.child(notice(issue.to_string(), Tone::Bad))
                        })
                        .child(
                            subcard()
                                .child(
                                    row().child(bold("Endpoint", 12., INK)).child(
                                        label(endpoint_text(&g.endpoint), 12., MUTED)
                                            .font_family("Menlo")
                                            .flex_1()
                                            .min_w_0()
                                            .truncate(),
                                    ),
                                )
                                .children((0..g.keys.len()).map(|k| self.key_detail(g, k, cx))),
                        )
                        .child(self.models_card(entry, cx))
                        .child(
                            row()
                                .child(
                                    label(
                                        if g.headers > 0 {
                                            format!("{} custom headers (hidden)", g.headers)
                                        } else {
                                            String::new()
                                        },
                                        11.,
                                        MUTED,
                                    )
                                    .flex_1()
                                    .min_w_0()
                                    .truncate(),
                                )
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
                                .child(danger_button(
                                    "delete",
                                    "Delete…",
                                    self.can_edit(),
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

fn account_command(
    a: &Account,
    title: &'static str,
    action: &'static str,
    value: String,
    detail: &'static str,
) -> impl Fn(&mut Relay, &mut Window, &mut Context<Relay>) + 'static {
    let account = a.clone();
    move |v, window, cx| {
        v.open_action(
            format!("{title} · {}", account.label),
            detail.into(),
            account.name.clone(),
            Command::AccountAction {
                index: account.index.clone(),
                identity: account.identity.clone(),
                action: action.into(),
                value: value.clone(),
            },
            window,
            cx,
        )
    }
}

fn relink(a: &Account) -> Option<impl Fn(&mut Relay, &mut Window, &mut Context<Relay>) + 'static> {
    let provider = Provider::parse(&a.provider)?;
    let title = format!("Relink {}", a.label);
    Some(
        move |v: &mut Relay, w: &mut Window, cx: &mut Context<Relay>| {
            v.open_action(
            title.clone(),
            "Sign in with this same account in the browser. A different account creates another sign-in.".into(),
            String::new(),
            Command::Login(provider),
            w,
            cx,
        )
        },
    )
}

#[derive(Default)]
struct Requests {
    bins: [Option<bool>; 30],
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
        }
        result
    }
}

impl Relay {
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
        let requests = if self.state.running && self.state.activity.fresh(now) {
            Requests::for_keys(&self.state.activity.samples, indices, now)
        } else {
            Requests::default()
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
    }

    fn cooldown_alert(&self, index: &str, cx: &Context<Self>) -> Option<Div> {
        let now = Utc::now();
        let account = self.state.bound(index).filter(|a| a.cooldowns.is_some())?;
        let timers: Vec<_> = account.active(now).map(|c| c.detail(now)).collect();
        if timers.is_empty() {
            return None;
        }
        let id = index.to_owned();
        let identity = account.identity.clone();
        let name = self.state.route_name(index);
        let warning = "Clear all local retry timers for this account. Relay can retry immediately. Provider limits still apply. No reset credit is spent.";
        Some(notice(timers.join("\n"), Tone::Warn).child(button(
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
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Entry, Filter, ModelSet, Models, QuotaBarState, Requests, ResetState, Snapshot,
        UsageBarRow, Utc, compact_countdown, credit_meta, reset_badge, switch_targets,
    };
    use crate::ui::{AMBER, RED, Tone, VIOLET};
    use crate::worker::{Account, Availability, Credit, ModelAccess};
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
            resets_at: Some(reset),
        };
        let detail = |used: &str, reset: &str| (used.to_owned(), Some(reset.to_owned()));
        assert_eq!(active(42.).detail(now), detail("42% used", "5d:04h:01m"));
        assert_eq!(
            active(100.).detail(reset - Duration::seconds(30)),
            detail("100% used", "<1m")
        );
        assert_eq!(
            active(7.).detail(reset - Duration::minutes(61)),
            detail("7% used", "1h:01m")
        );
        let state = demo();
        let work = account(&state, "claude-work.json");
        let later = now + Duration::hours(4);
        let rows = UsageBarRow::all(work, later);
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Weekly", "5h", "Opus", "Fable"]);
        let (used, reset) = rows[0].state.detail(later);
        assert_eq!(used, "42% used");
        assert!(reset.is_some());
        assert_eq!(rows[1].state, QuotaBarState::Unknown);
        assert_eq!(rows[1].state.detail(later), ("Unknown".into(), None));
        let (used, reset) = rows[2].state.detail(later);
        assert_eq!(used, "63% used");
        assert!(reset.unwrap().starts_with("3d:"));
        let (used, reset) = rows[3].state.detail(later);
        assert_eq!(used, "12% used");
        assert!(reset.unwrap().starts_with("5d:"));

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
                .all(|r| r.state == QuotaBarState::Disabled
                    && r.state.detail(now) == ("Disabled".into(), None))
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
        assert_eq!(
            reset_badge(Some(&ResetState::new(&state, &work, now))),
            ("2 available".into(), Tone::Good)
        );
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
        assert_eq!(
            reset_badge(Some(&ResetState::NoneAvailable)),
            ("None".into(), Tone::Quiet)
        );
        assert_eq!(
            reset_badge(Some(&ResetState::Unknown)),
            ("Not checked".into(), Tone::Quiet)
        );
        assert_eq!(reset_badge(None), ("Disabled".into(), Tone::Quiet));

        let mut other = work.clone();
        other.identity = "changed".into();
        assert_eq!(ResetState::new(&state, &other, now), ResetState::Unknown);
        state.credits.get_mut(&work.index).unwrap().known = false;
        assert_eq!(ResetState::new(&state, &work, now), ResetState::Unknown);
    }

    #[test]
    fn compact_countdown_keeps_the_two_largest_units() {
        let now = Utc::now();
        let left = |d: i64, h: i64, m: i64| {
            compact_countdown(now + Duration::minutes(d * 1440 + h * 60 + m), now)
        };
        assert_eq!(left(4, 0, 5), "4d5m left");
        assert_eq!(left(4, 5, 0), "4d5h left");
        assert_eq!(left(4, 5, 30), "4d5h left");
        assert_eq!(left(4, 0, 0), "4d left");
        assert_eq!(left(0, 16, 5), "16h5m left");
        assert_eq!(left(0, 16, 0), "16h left");
        assert_eq!(left(0, 0, 45), "45m left");
        assert_eq!(left(0, 0, 0), "<1m left");
        assert_eq!(compact_countdown(now - Duration::hours(2), now), "<1m left");
    }

    #[test]
    fn reset_summary_shows_countdown_only_for_active_windows() {
        let now = Utc::now();
        let active = QuotaBarState::Active {
            used_percent: 57.,
            resets_at: Some(now + Duration::days(6) + Duration::hours(23)),
        };
        assert_eq!(active.reset_summary(now), "6d23h left");
        let fresh = QuotaBarState::Active {
            used_percent: 0.,
            resets_at: None,
        };
        assert_eq!(fresh.reset_summary(now), "");
        assert_eq!(fresh.detail(now), ("0% used".into(), None));
        assert_eq!(QuotaBarState::Unknown.reset_summary(now), "");
        assert_eq!(QuotaBarState::Disabled.reset_summary(now), "");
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
        let mut signed_in = account(&state, "antigravity-gemini.json").clone();
        signed_in.health.usage = None;
        assert_eq!(Entry::OAuth(&signed_in).weekly_bar(now), None);
    }

    #[test]
    fn gemini_usage_groups_show_each_pool_and_fresh_windows_without_countdown() {
        let state = demo();
        let gemini = account(&state, "antigravity-gemini.json");
        let now = Utc::now();
        let groups: Vec<_> = UsageBarRow::groups(gemini, now)
            .into_iter()
            .map(|(name, rows)| {
                let rows: Vec<_> = rows
                    .iter()
                    .map(|r| {
                        let (used, reset) = r.state.detail(now);
                        (r.name.clone(), used, reset.map(|r| r[..2].to_owned()))
                    })
                    .collect();
                (name.to_owned(), rows)
            })
            .collect();
        let row = |name: &str, used: &str, reset: Option<&str>| {
            (name.to_owned(), used.to_owned(), reset.map(str::to_owned))
        };
        assert_eq!(
            groups,
            [
                (
                    "Gemini Models".to_owned(),
                    vec![
                        row("Weekly", "15% used", Some("5d")),
                        row("5h", "0% used", None)
                    ]
                ),
                (
                    "Claude and GPT models".to_owned(),
                    vec![
                        row("Weekly", "50% used", Some("2d")),
                        row("5h", "0% used", None)
                    ]
                ),
            ]
        );
        let week = Entry::OAuth(gemini).weekly_bar(now).unwrap();
        assert_eq!(week.summary(), "50% used");
        assert!(week.reset_summary(now).starts_with("2d1"));
        assert_eq!(gemini.health.headline(gemini.availability), "Ready");
        let mut disabled = gemini.clone();
        disabled.availability = Availability::Disabled;
        assert!(
            UsageBarRow::groups(&disabled, now)
                .iter()
                .flat_map(|(_, rows)| rows)
                .all(|r| r.state == QuotaBarState::Disabled)
        );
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
                ("All", 12),
                ("Claude", 5),
                ("Codex", 4),
                ("Gemini", 1),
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
                &keys[..8],
                [
                    "oauth:claude-work.json",
                    "oauth:claude-lab.json",
                    "oauth:claude-personal.json",
                    "oauth:codex-night.json",
                    "oauth:codex-dev.json",
                    "oauth:codex-team.json",
                    "oauth:codex-backup.json",
                    "oauth:antigravity-gemini.json",
                ]
            );
            assert_eq!(
                &keys[8..],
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
        assert_eq!(&group.bins[27..], &[Some(false), None, Some(true)]);
        assert_eq!(group.bins.iter().flatten().count(), 2);
        let single = Requests::for_keys(&samples, &["a".into()], now);
        assert_eq!(single.bins[29], Some(false));
    }

    #[test]
    fn model_summary_counts_enabled_models_across_listed_sets_only() {
        let access = |enabled: &[bool]| {
            Ok(enabled
                .iter()
                .enumerate()
                .map(|(i, &enabled)| ModelAccess {
                    id: format!("m{i}"),
                    enabled,
                })
                .collect())
        };
        let set = |access| ModelSet {
            key: None,
            heading: None,
            access,
        };
        let models = Models::Sets(vec![
            set(access(&[true, true])),
            set(Err("All models excluded for this key.")),
            set(access(&[true])),
        ]);
        assert_eq!(models.summary(), Some(("3/3 enabled".into(), Tone::Quiet)));
        let models = Models::Sets(vec![set(access(&[true, false, false]))]);
        assert_eq!(models.summary(), Some(("1/3 enabled".into(), Tone::Warn)));
        let empty = Models::Sets(vec![set(access(&[]))]);
        assert_eq!(empty.summary(), None);
        assert_eq!(Models::Unavailable("Refresh").summary(), None);
    }

    #[test]
    fn bulk_switches_target_only_models_that_would_change() {
        let access = |enabled: &[bool]| -> Vec<ModelAccess> {
            enabled
                .iter()
                .enumerate()
                .map(|(i, &enabled)| ModelAccess {
                    id: format!("m{i}"),
                    enabled,
                })
                .collect()
        };
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let all_on = access(&[true, true]);
        assert!(switch_targets(&all_on, true).is_empty());
        assert_eq!(switch_targets(&all_on, false), ids(&["m0", "m1"]));
        let mixed = access(&[true, false, true, false]);
        assert_eq!(switch_targets(&mixed, true), ids(&["m1", "m3"]));
        assert_eq!(switch_targets(&mixed, false), ids(&["m0", "m2"]));
        let all_off = access(&[false, false]);
        assert_eq!(switch_targets(&all_off, true), ids(&["m0", "m1"]));
        assert!(switch_targets(&all_off, false).is_empty());
    }
}
