use crate::{
    Relay,
    ui::*,
    worker::{Account, Availability, Command, Provider, forecast, short_time},
};
use gpui::{prelude::*, *};

impl Relay {
    pub fn activity_view(&self, cx: &Context<Self>) -> Div {
        panel().child(section()
            .child(row().flex_wrap().child(bold("Request activity",16.,INK)).child(div().flex_1()).child(label(self.state.activity.stats(None),12.,MUTED)))
            .child(label(self.state.activity.scope(),12.,MUTED))
            .child(label("Completed upstream attempts, including retries. Refreshes every 5 seconds. In-flight requests are not shown.",12.,MUTED))
            .when_some(self.state.activity_error.clone(),|d,e|d.child(label(e,12.,RED)))
            .when(self.state.activity.samples.is_empty(),|d|d.child(label("No completed requests in this process window.",13.,MUTED)))
            .children(self.state.activity.samples.iter().rev().take(8).enumerate().map(|(i,s)|{
                row().id(("route",i)).flex_wrap().child(label(self.state.route_name(&s.auth_index),12.,INK)).child(label(s.model.clone(),12.,VIOLET)).child(chip(if s.failed{"Failed"}else{"Success"},if s.failed{Tone::Bad}else{Tone::Good})).child(label(s.at.clone(),11.,MUTED))
            })))
            .child(section().child(row().flex_wrap().child(label(format!("CLIProxyAPI SDK {}",if self.state.sdk_version.is_empty(){"unknown"}else{&self.state.sdk_version}),12.,MUTED)).child(button("sdk-update","Check stable release","",!self.state.busy,|v,_,cx|v.send(Command::CheckVersion,cx),cx))))
    }

    pub fn provider_summaries(&self) -> Div {
        stack().gap(px(8.)).children(Provider::ALL.into_iter().map(|provider|{
            let accounts:Vec<_>=self.state.accounts.iter().filter(|a|a.provider==provider.name()).collect();
            let enabled=accounts.iter().filter(|a|a.availability==Availability::Enabled).count();
            let reported:Vec<_>=accounts.iter().filter(|a|a.availability==Availability::Enabled).filter_map(|a|a.health.usage.as_ref()).filter(|u|u.resets_at>chrono::Utc::now()).collect();
            let quota=if reported.is_empty(){"Weekly remaining unknown".into()}else{format!("Weekly remaining: average {:.1}% across {}/{} enabled accounts with current data",reported.iter().map(|u|100.-u.used_percent).sum::<f64>()/reported.len() as f64,reported.len(),enabled)};
            let predicted=accounts.iter().filter(|a|a.availability==Availability::Enabled&&!a.health.has_issue()).max_by_key(|a|a.priority).map(|a|a.label.as_str()).unwrap_or("unknown");
            let recent=self.state.activity.samples.iter().rev().find(|s|accounts.iter().any(|a|a.index==s.auth_index)).map(|s|self.state.route_name(&s.auth_index)).unwrap_or_else(||"none in this window".into());
            panel().child(section().child(bold(provider.name(),16.,INK)).child(label(quota,13.,INK)).child(label(format!("Recent actual: {recent}"),13.,INK)).child(label(format!("Predicted next: {predicted} · estimate; model support and session affinity can change routing"),12.,MUTED)).children(accounts.iter().map(|a|{
                let text=match (&a.health.usage,a.checked_at){(Some(u),Some(at))=>format!("{} · {} · reset {} · checked {}",a.label,forecast(u.used_percent,u.resets_at,if u.resets_at<=chrono::Utc::now(){chrono::Utc::now()}else{at}),short_time(u.resets_at),short_time(at)),_=>format!("{} · weekly remaining and pace unknown",a.label)};
                label(text,12.,MUTED)
            })))
        })).children(self.state.providers.iter().map(|group|{
            let indices:Vec<_>=group.keys.iter().filter_map(|k|self.state.key_index(&k.id)).collect();
            let recent=self.state.activity.samples.iter().rev().find(|s|indices.contains(&s.auth_index)).map(|s|self.state.route_name(&s.auth_index)).unwrap_or_else(||"none in this window".into());
            panel().child(section().child(bold(group.name.clone(),16.,INK)).child(label(format!("Recent actual: {recent}"),13.,INK)).child(label(if group.enabled{"Predicted next key unknown. The SDK uses this provider's routing settings."}else{"Disabled. The proxy skips this provider."},12.,MUTED)).child(label("Weekly quota and reset credits unknown for API-key providers.",12.,MUTED)))
        }))
    }

    pub fn request_strip(&self, index: &str) -> Div {
        let recent = self.state.activity.recent(index);
        let recent: Vec<_> = recent.into_iter().rev().take(24).collect();
        stack()
            .gap(px(5.))
            .child(row().gap(px(3.)).children((0..24).map(|i| {
                let color = match recent.get(23 - i) {
                    Some(s) if s.failed => RED,
                    Some(_) => 0x239b68,
                    None => LINE,
                };
                div().w(px(7.)).h(px(18.)).rounded(px(2.)).bg(rgb(color))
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
                    "Provider reset credits: {}",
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
                    enabled && credits.redeemable && credit.count > 0,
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
