mod worker;
use gpui::{prelude::*, *};
use std::{sync::mpsc::Sender, time::Duration};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, menu::MenuEvent};
use worker::{Command, Snapshot};

actions!(
    relay,
    [Quit, Hide, ToggleProxy, Refresh, Overview, Accounts, Models]
);
const INK: u32 = 0x202034;
const MUTED: u32 = 0x69697e;
const LINE: u32 = 0xe6e6ef;
const VIOLET: u32 = 0x6246db;
const WHITE: u32 = 0xffffff;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Overview,
    Accounts,
    Models,
}
impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Accounts => "Accounts",
            Self::Models => "Models",
        }
    }
}
struct Relay {
    state: Snapshot,
    send: Sender<Command>,
    page: Page,
    focus: FocusHandle,
    query: String,
    notice: Option<String>,
    _tray: Option<TrayIcon>,
}
fn row() -> Div {
    div().flex().items_center().gap(px(10.))
}
fn stack() -> Div {
    div().flex().flex_col()
}
fn label(text: impl Into<SharedString>, size: f32, color: u32) -> Div {
    div()
        .text_size(px(size))
        .text_color(rgb(color))
        .child(text.into())
}
fn bold(text: impl Into<SharedString>, size: f32, color: u32) -> Div {
    label(text, size, color).font_weight(FontWeight::SEMIBOLD)
}
fn panel() -> Div {
    stack()
        .flex_shrink_0()
        .rounded(px(15.))
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(WHITE))
        .overflow_hidden()
}
fn glyph(name: &str, color: u32) -> Svg {
    let path = match name {
        "Overview" => "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z",
        "Accounts" => {
            "M15 21v-2a6 5 0 0 0-12 0v2M13 8a4 4 0 1 1-8 0 4 4 0 1 1 8 0M17 5q6 3 0 6M18 15q4 1 3 6"
        }
        "Models" => "M12 2 2 7l10 5 10-5zM2 12l10 5 10-5M2 17l10 5 10-5",
        "Refresh" => "M20 10a8 8 0 1 0-1 6M20 4v6h-6",
        "copy" => "M9 9h12v12H9zM5 15H3V3h12v2",
        "Start proxy" => "M6 4v16l13-8z",
        "Stop proxy" => "M5 5h14v14H5z",
        "priority" => "M6 20V4m-4 4 4-4 4 4M18 4v16m-4-4 4 4 4-4",
        "Claude" => "M12 2v20M2 12h20M5 5l14 14M5 19 19 5M8 3l8 18M3 8l18 8M16 3 8 21M3 16 21 8",
        "Codex" => "M3 6l7 6-7 6M13 18h8",
        "search" => "M16 16l5 5M18 10a8 8 0 1 1-16 0 8 8 0 1 1 16 0",
        _ => "M3 12h4l3-8 4 16 3-8h4",
    };
    svg().data(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" d="{path}"/></svg>"#).as_bytes()).size(px(17.)).text_color(rgb(color))
}
fn brand() -> Div {
    row()
        .gap(px(3.))
        .justify_center()
        .size(px(34.))
        .rounded(px(10.))
        .bg(rgb(VIOLET))
        .children([11., 21., 15.].map(|h| div().w(px(4.)).h(px(h)).rounded_full().bg(rgb(WHITE))))
}
fn wave() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |bounds, _, window, _| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            for i in 0..68 {
                let t = i as f32 / 67.;
                for j in 0..19 {
                    let k = j as f32 / 18.;
                    let y = 0.48
                        + 0.20 * (t * 7.6 + k * 2.6).sin()
                        + 0.14 * (t * 11. - k).sin()
                        + (k - 0.5) * 0.42;
                    let radius = px(0.85 + t * 0.62);
                    let origin = bounds.origin + point(px(t * w), px(y * h));
                    let tint = if j < 6 {
                        0xc6bcff00
                    } else if j < 12 {
                        0xffffff00
                    } else {
                        0xffc2dc00
                    };
                    window.paint_quad(
                        fill(
                            Bounds::new(origin, size(radius * 2., radius * 2.)),
                            rgba(tint + (t.sqrt() * 202.) as u32),
                        )
                        .corner_radii(radius),
                    );
                }
            }
        },
    )
    .absolute()
    .right_0()
    .top_0()
    .w(relative(0.52))
    .h_full()
}
fn button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    icon: &str,
    enabled: bool,
    action: impl Fn(&mut Relay, &mut Context<Relay>) + 'static,
    cx: &Context<Relay>,
) -> Stateful<Div> {
    let text = title.into();
    row()
        .id(id)
        .gap(px(7.))
        .justify_center()
        .h(px(35.))
        .min_w(px(34.))
        .px(px(11.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(WHITE))
        .when(!icon.is_empty(), |d| {
            d.child(glyph(
                icon,
                match icon {
                    "Claude" => 0xd56639,
                    "Codex" => VIOLET,
                    _ => INK,
                },
            ))
        })
        .when(!text.is_empty(), |d| d.child(bold(text, 13., INK)))
        .when(!enabled, |d| d.opacity(0.5))
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|d| d.bg(rgb(0xf1efff)))
                .on_click(cx.listener(move |v, _, _, cx| action(v, cx)))
        })
}
impl Relay {
    fn navigate(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        self.notice = None;
        cx.notify();
    }
    fn toggle_proxy(&mut self, cx: &mut Context<Self>) {
        if !self.state.busy {
            self.send(
                if self.state.running {
                    Command::Stop
                } else {
                    Command::Start
                },
                cx,
            );
        }
    }
    fn send(&mut self, c: Command, cx: &mut Context<Self>) {
        self.notice = None;
        if self.send.send(c).is_ok() {
            self.state.busy = true;
        } else {
            self.state.error = true;
            self.state.message = "Relay worker stopped. Reopen Relay.".into();
        }
        cx.notify();
    }
    fn sidebar(&self, cx: &Context<Self>) -> Div {
        stack()
            .w(px(205.))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(0xf6f6fb))
            .border_r_1()
            .border_color(rgb(LINE))
            .px(px(14.))
            .pt(px(56.))
            .pb(px(22.))
            .gap(px(5.))
            .child(
                row()
                    .pl(px(10.))
                    .mb(px(29.))
                    .child(brand())
                    .child(bold("Relay", 23., INK)),
            )
            .children([Page::Overview, Page::Accounts, Page::Models].map(|p| {
                let active = p == self.page;
                let color = if active { VIOLET } else { MUTED };
                row()
                    .id(p.title())
                    .px(px(13.))
                    .h(px(41.))
                    .rounded(px(9.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(rgb(0xeae6ff)))
                    .when(!active, |d| d.hover(|d| d.bg(rgb(0xededf5))))
                    .child(glyph(p.title(), color))
                    .child(bold(p.title(), 14., color))
                    .on_click(cx.listener(move |v, _, _, cx| v.navigate(p, cx)))
            }))
            .child(div().flex_1())
            .child(row().px(px(10.)).child(glyph("status", MUTED)).child(label(
                "Local only",
                13.,
                MUTED,
            )))
    }
    fn hero(&self, cx: &Context<Self>) -> Div {
        let on = self.state.running;
        let port = if self.state.port == 0 {
            worker::PORT
        } else {
            self.state.port
        };
        let endpoint = format!("http://127.0.0.1:{port}/v1");
        let title = if on { "Stop proxy" } else { "Start proxy" };
        stack()
            .relative()
            .overflow_hidden()
            .flex_shrink_0()
            .bg(rgb(0x5036bb))
            .rounded(px(16.))
            .p(px(24.))
            .gap(px(11.))
            .child(wave())
            .child(
                row().child(bold("Local proxy", 21., WHITE)).child(
                    row()
                        .gap(px(6.))
                        .bg(rgba(0xffffff25))
                        .rounded_full()
                        .px(px(10.))
                        .py(px(4.))
                        .child(div().size(px(7.)).rounded_full().bg(rgb(if on {
                            0x78f3bb
                        } else {
                            0xd8d1fb
                        })))
                        .child(bold(if on { "Running" } else { "Stopped" }, 12., WHITE)),
                ),
            )
            .child(
                row()
                    .id("endpoint")
                    .cursor_pointer()
                    .child(label(endpoint.clone(), 14., 0xeeeaff).font_family("Menlo"))
                    .child(glyph("copy", WHITE))
                    .on_click(cx.listener(move |v, _, _, cx| v.copy(&endpoint, cx))),
            )
            .child(
                row()
                    .mt(px(11.))
                    .child(button(
                        "service",
                        title,
                        title,
                        !self.state.busy,
                        Relay::toggle_proxy,
                        cx,
                    ))
                    .child(button(
                        "key",
                        "Copy client key",
                        "copy",
                        on && !self.state.busy,
                        |v, cx| v.send(Command::CopyClientKey, cx),
                        cx,
                    )),
            )
    }
    fn copy(&mut self, value: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(value.into()));
        self.notice = Some(format!("Copied {value}"));
        cx.notify();
    }
    fn priority(&self, cx: &Context<Self>) -> Div {
        let auto = self.state.automatic;
        let enabled = self.state.running && !self.state.busy;
        row()
            .p(px(19.))
            .flex_shrink_0()
            .rounded(px(14.))
            .border_1()
            .border_color(rgb(LINE))
            .child(
                row()
                    .justify_center()
                    .size(px(36.))
                    .bg(rgb(0xf1eeff))
                    .rounded(px(10.))
                    .child(glyph("priority", VIOLET)),
            )
            .child(
                stack()
                    .flex_1()
                    .gap(px(4.))
                    .child(bold("Automatic priority", 15., INK))
                    .child(label(
                        if auto {
                            "Use available accounts with the earliest weekly reset first."
                        } else {
                            "Enable to rank accounts by weekly reset. Higher priorities go first."
                        },
                        13.,
                        MUTED,
                    )),
            )
            .child(
                row()
                    .id("auto")
                    .w(px(42.))
                    .h(px(24.))
                    .px(px(3.))
                    .rounded_full()
                    .bg(rgb(if auto { VIOLET } else { 0xbabac9 }))
                    .when(auto, |d| d.justify_end())
                    .child(div().size(px(18.)).bg(rgb(WHITE)).rounded_full())
                    .when(!enabled, |d| d.opacity(0.5))
                    .when(enabled, |d| {
                        d.cursor_pointer().on_click(
                            cx.listener(move |v, _, _, cx| v.send(Command::Automatic(!auto), cx)),
                        )
                    }),
            )
    }
    fn api_keys(&self, cx: &Context<Self>) -> Div {
        let keys = &self.state.api_keys;
        let empty = self
            .state
            .api_keys_error
            .clone()
            .unwrap_or_else(|| "No provider API keys in the Relay configuration.".into());
        panel()
            .child(
                row()
                    .p(px(18.))
                    .child(bold("API accounts", 16., INK))
                    .child(label(keys.len().to_string(), 14., MUTED)),
            )
            .when(keys.is_empty(), |d| {
                d.child(
                    label(
                        empty,
                        14.,
                        if self.state.api_keys_error.is_some() {
                            0xb33340
                        } else {
                            MUTED
                        },
                    )
                    .px(px(18.))
                    .py(px(15.))
                    .border_t_1()
                    .border_color(rgb(LINE)),
                )
            })
            .children(keys.iter().enumerate().map(|(i, key)| {
                let id = key.id.clone();
                let provider = if key.disabled {
                    format!("{} · Disabled", key.provider)
                } else {
                    key.provider.to_string()
                };
                row()
                    .px(px(18.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(
                        stack()
                            .flex_1()
                            .min_w_0()
                            .gap(px(5.))
                            .child(bold(key.name.clone(), 14., INK).truncate())
                            .child(label(provider, 12., MUTED)),
                    )
                    .child(label(key.masked.clone(), 13., MUTED).font_family("Menlo"))
                    .child(button(
                        ("api-key", i),
                        "Copy key",
                        "copy",
                        !self.state.busy,
                        move |v, cx| v.send(Command::CopyApiKey(id.clone()), cx),
                        cx,
                    ))
            }))
    }
    fn accounts(&self, cx: &Context<Self>) -> Div {
        let enabled = self.state.running && !self.state.busy;
        let manual = enabled && !self.state.automatic;
        let mut list = panel().child(
            row()
                .p(px(18.))
                .child(bold("Linked accounts", 16., INK))
                .child(label(self.state.accounts.len().to_string(), 14., MUTED))
                .child(div().flex_1())
                .children(["Claude", "Codex"].map(|provider| {
                    button(
                        provider,
                        format!("Add {provider}"),
                        provider,
                        enabled,
                        move |v, cx| v.send(Command::Login(provider.to_lowercase()), cx),
                        cx,
                    )
                })),
        );
        if self.state.accounts.is_empty() {
            let hint = if !self.state.running {
                "Start the proxy to load accounts and sign in."
            } else {
                "Add a Claude or Codex account to get started."
            };
            list = list.child(
                stack()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .py(px(29.))
                    .items_center()
                    .gap(px(8.))
                    .child(glyph("Accounts", MUTED))
                    .child(label(hint, 14., MUTED)),
            );
        }
        for (i, a) in self.state.accounts.iter().enumerate() {
            let priority = a.priority;
            let provider = if a.disabled {
                format!("{} · Disabled", a.provider)
            } else {
                a.provider.clone()
            };
            let usage = a
                .used
                .map(|n| format!("{n:.0}% used"))
                .unwrap_or_else(|| "Usage unavailable".into());
            list = list.child(
                row()
                    .px(px(18.))
                    .py(px(15.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(
                        stack()
                            .flex_1()
                            .min_w_0()
                            .gap(px(5.))
                            .child(
                                bold(
                                    if a.label.is_empty() {
                                        a.name.clone()
                                    } else {
                                        a.label.clone()
                                    },
                                    14.,
                                    INK,
                                )
                                .truncate(),
                            )
                            .child(label(provider, 12., MUTED)),
                    )
                    .child(
                        stack()
                            .w(px(160.))
                            .gap(px(5.))
                            .child(row().child(label(usage, 13., INK)).when_some(
                                a.used,
                                |d, percent| {
                                    d.child(
                                        div()
                                            .w(px(59.))
                                            .h(px(5.))
                                            .rounded_full()
                                            .bg(rgb(LINE))
                                            .child(
                                                div()
                                                    .h_full()
                                                    .rounded_full()
                                                    .bg(rgb(if percent >= 100. {
                                                        0xc84b56
                                                    } else {
                                                        VIOLET
                                                    }))
                                                    .w(relative(
                                                        (percent / 100.).clamp(0., 1.) as f32
                                                    )),
                                            ),
                                    )
                                },
                            ))
                            .child(
                                label(
                                    a.reset
                                        .clone()
                                        .map(|s| format!("Resets {s}"))
                                        .unwrap_or_default(),
                                    12.,
                                    MUTED,
                                )
                                .truncate(),
                            ),
                    )
                    .child(
                        stack()
                            .items_center()
                            .gap(px(4.))
                            .child(label("Priority", 12., MUTED))
                            .child(row().children([-1, 0, 1].map(|delta| {
                                if delta == 0 {
                                    return bold(priority.to_string(), 14., INK).into_any_element();
                                }
                                let name = a.name.clone();
                                button(
                                    (if delta < 0 { "down" } else { "up" }, i),
                                    if delta < 0 { "−" } else { "+" },
                                    "",
                                    manual && !a.disabled && priority.checked_add(delta).is_some(),
                                    move |v, cx| {
                                        v.send(
                                            Command::SetPriority(
                                                name.clone(),
                                                priority.saturating_add(delta),
                                            ),
                                            cx,
                                        )
                                    },
                                    cx,
                                )
                                .into_any_element()
                            }))),
                    ),
            );
        }
        list
    }
    fn models(&self, cx: &Context<Self>) -> Div {
        let search = self.query.to_lowercase();
        let ids = self
            .state
            .models
            .iter()
            .filter(|id| id.to_lowercase().contains(&search))
            .collect::<Vec<_>>();
        let empty = if !self.state.running {
            "Start the proxy to load models."
        } else if self.state.models.is_empty() {
            "Link an account to load available models."
        } else {
            "No matching models."
        };
        panel()
            .child(
                row()
                    .p(px(18.))
                    .child(glyph("search", MUTED))
                    .child(
                        label(
                            if search.is_empty() {
                                "Type to filter models".into()
                            } else {
                                self.query.clone()
                            },
                            14.,
                            if search.is_empty() { MUTED } else { INK },
                        )
                        .flex_1()
                        .truncate(),
                    )
                    .child(label(format!("{} models", ids.len()), 13., MUTED)),
            )
            .when(ids.is_empty(), |d| {
                d.child(label(empty, 14., MUTED).p(px(18.)))
            })
            .children(ids.into_iter().enumerate().map(|(i, id)| {
                let value = id.clone();
                row()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .px(px(18.))
                    .py(px(10.))
                    .child(label(id.clone(), 14., INK).flex_1().truncate())
                    .child(button(
                        ("copy", i),
                        "Copy",
                        "copy",
                        true,
                        move |v, cx| v.copy(&value, cx),
                        cx,
                    ))
            }))
    }
}
impl Render for Relay {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = self.notice.as_ref().unwrap_or(&self.state.message);
        let show_message = !message.is_empty()
            && (self.state.error
                || self.page != Page::Overview
                || !(message == "Stopped" || message.starts_with("Running on ")));
        div()
            .size_full()
            .flex()
            .bg(rgb(WHITE))
            .text_color(rgb(INK))
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &ToggleProxy, _, cx| v.toggle_proxy(cx)))
            .on_action(cx.listener(|v, _: &Refresh, _, cx| {
                if v.state.running && !v.state.busy {
                    v.send(Command::Refresh, cx)
                }
            }))
            .on_action(cx.listener(|v, _: &Overview, _, cx| v.navigate(Page::Overview, cx)))
            .on_action(cx.listener(|v, _: &Accounts, _, cx| v.navigate(Page::Accounts, cx)))
            .on_action(cx.listener(|v, _: &Models, _, cx| v.navigate(Page::Models, cx)))
            .on_key_down(cx.listener(|v, event: &KeyDownEvent, _, cx| {
                if v.page != Page::Models {
                    return;
                }
                let key = &event.keystroke;
                match key.key.as_str() {
                    "escape" => v.query.clear(),
                    "backspace" => {
                        v.query.pop();
                    }
                    _ => {
                        if let Some(c) = &key.key_char
                            && !key.modifiers.platform
                            && !key.modifiers.control
                            && v.query.len() < 128
                        {
                            v.query.push_str(c)
                        }
                    }
                }
                cx.notify()
            }))
            .child(self.sidebar(cx))
            .child(
                stack()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pt(px(49.))
                    .child(
                        row()
                            .px(px(32.))
                            .pb(px(21.))
                            .child(bold(self.page.title(), 27., INK))
                            .child(div().flex_1())
                            .child(button(
                                "refresh",
                                if self.state.busy {
                                    "Working…"
                                } else {
                                    "Refresh"
                                },
                                "Refresh",
                                self.state.running && !self.state.busy,
                                |v, cx| v.send(Command::Refresh, cx),
                                cx,
                            )),
                    )
                    .when(show_message, |d| {
                        d.child(
                            label(
                                message.clone(),
                                13.,
                                if self.state.error && self.notice.is_none() {
                                    0xb33340
                                } else {
                                    MUTED
                                },
                            )
                            .px(px(32.))
                            .pb(px(14.)),
                        )
                    })
                    .child(
                        stack()
                            .id(self.page.title().to_lowercase())
                            .overflow_y_scroll()
                            .flex_1()
                            .min_h_0()
                            .px(px(32.))
                            .pb(px(32.))
                            .gap(px(19.))
                            .when(self.page == Page::Overview, |d| d.child(self.hero(cx)))
                            .when(self.page == Page::Accounts, |d| d.child(self.api_keys(cx)))
                            .when(self.page != Page::Models, |d| {
                                d.child(self.priority(cx)).child(self.accounts(cx))
                            })
                            .when(self.page == Page::Models, |d| d.child(self.models(cx))),
                    ),
            )
    }
}
fn tray() -> Option<TrayIcon> {
    use tray_icon::menu::{Menu, MenuItem};
    let menu = Menu::new();
    for (id, title) in [("show", "Show Relay"), ("quit", "Quit Relay")] {
        menu.append(&MenuItem::with_id(id, title, true, None))
            .ok()?;
    }
    let mut pixels = vec![0; 36 * 36 * 4];
    for (x, h) in [(3, 16), (15, 32), (27, 22)] {
        for i in x..x + 6 {
            for y in (36 - h) / 2..(36 + h) / 2 {
                pixels[4 * (36 * y + i) + 3] = 255;
            }
        }
    }
    TrayIconBuilder::new()
        .with_icon_templated(Icon::from_rgba(pixels, 36, 36).ok()?)
        .with_menu(Box::new(menu))
        .build()
        .ok()
}
fn main() {
    let app = gpui_platform::application();
    app.on_reopen(|cx| cx.activate(true));
    app.run(|cx| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-1", Overview, None),
            KeyBinding::new("cmd-2", Accounts, None),
            KeyBinding::new("cmd-3", Models, None),
            KeyBinding::new("cmd-r", Refresh, None),
            KeyBinding::new("cmd-shift-p", ToggleProxy, None),
            KeyBinding::new("cmd-w", Hide, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.set_menus([
            Menu::new("Relay").items([
                MenuItem::action("Hide Relay", Hide),
                MenuItem::action("Quit Relay", Quit),
            ]),
            Menu::new("View").items([
                MenuItem::action("Overview", Overview),
                MenuItem::action("Accounts", Accounts),
                MenuItem::action("Models", Models),
                MenuItem::action("Refresh", Refresh),
            ]),
            Menu::new("Proxy").items([MenuItem::action("Start or Stop Proxy", ToggleProxy)]),
        ]);
        let (send, rx, join) = worker::spawn();
        if std::env::args_os().any(|a| a == "--start-proxy") {
            let _ = send.send(Command::Start);
        }
        let shutdown = send.clone();
        let mut handle = Some(join);
        cx.on_app_quit(move |_| {
            let _ = shutdown.send(Command::Quit);
            if let Some(thread) = handle.take() {
                let _ = thread.join();
            }
            async {}
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(835.), px(530.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Relay".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(21.), px(18.))),
                }),
                ..Default::default()
            },
            move |window, cx| {
                window.on_window_should_close(cx, |_, cx| {
                    cx.hide();
                    false
                });
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    focus.focus(window, cx);
                    cx.spawn(async move |this, cx| {
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_millis(180))
                                .await;
                            if this
                                .update(cx, |v: &mut Relay, cx| {
                                    while let Ok(s) = rx.try_recv() {
                                        v.state = s;
                                        v.notice = None;
                                        cx.notify();
                                    }
                                    while let Ok(event) = MenuEvent::receiver().try_recv() {
                                        match event.id.as_ref() {
                                            "show" => cx.activate(true),
                                            "quit" => cx.quit(),
                                            _ => {}
                                        }
                                    }
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    })
                    .detach();
                    Relay {
                        state: Snapshot::default(),
                        send,
                        page: Page::Overview,
                        focus,
                        query: String::new(),
                        notice: None,
                        _tray: tray(),
                    }
                })
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true)
    });
}
