mod accounts;
mod dashboard;
mod editor;
mod field;
mod models;
mod routing;
mod ui;
mod worker;

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::mpsc::Sender;
use std::time::Duration;

use gpui::{prelude::*, *};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, menu::MenuEvent};

use editor::{Confirm, Editor};
use field::{FieldId, TextField};
use models::ModelsDraft;
use ui::*;
use worker::{Command, Edit, Mode, Snapshot};

actions!(
    relay,
    [
        Quit, Hide, Routing, Settings, Refresh, Overview, Accounts, Models, FocusNext, FocusPrev
    ]
);

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Overview,
    Accounts,
    Models,
    Routing,
    Settings,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Accounts => "Accounts",
            Self::Models => "Models",
            Self::Routing => "Live routing",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Claude,
    Codex,
    ApiKey,
    Disabled,
    Cooldown,
    Issues,
}

struct Relay {
    state: Snapshot,
    send: Sender<Command>,
    page: Page,
    feedback_page: Page,
    paused: Option<(Snapshot, chrono::DateTime<chrono::Utc>)>,
    pulse: Option<(chrono::DateTime<chrono::Utc>, std::time::Instant)>,
    focus: FocusHandle,
    search: TextField,
    notice: Option<String>,
    filter: Filter,
    account_scroll: ScrollHandle,
    expanded: HashSet<String>,
    editor: Option<Editor>,
    confirm: Option<Confirm>,
    models: ModelsDraft,
    next_request: u64,
    _tray: Option<TrayIcon>,
}

fn brand() -> Div {
    row()
        .gap(px(3.))
        .justify_center()
        .size(px(34.))
        .rounded(px(10.))
        .bg(paint(BRAND))
        .children([11., 21., 15.].map(|h| div().w(px(4.)).h(px(h)).rounded_full().bg(paint(KNOB))))
}

impl Relay {
    fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if page != Page::Routing {
            self.paused = None;
        }
        self.page = page;
        self.notice = None;
        self.close_forms(window, cx);
    }

    fn toggle_proxy(&mut self, _: &mut Window, cx: &mut Context<Self>) {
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

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        self.notice = None;
        self.feedback_page = self.page;
        if self.send.send(command).is_ok() {
            self.state.busy = true;
        } else {
            self.state.error = true;
            self.state.message = "Relay worker stopped. Reopen Relay.".into();
        }
        cx.notify();
    }

    fn send_edit(&mut self, edit: Edit, revision: u64, cx: &mut Context<Self>) -> u64 {
        self.next_request += 1;
        let request = self.next_request;
        self.send(
            Command::Edit {
                request,
                revision,
                edit,
            },
            cx,
        );
        request
    }

    fn can_edit(&self) -> bool {
        !self.state.running && !self.state.busy
    }

    fn copy(&mut self, value: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(value.into()));
        self.notice = Some(format!("Copied {value}"));
        cx.notify();
    }

    fn open_demo(&mut self, cx: &mut Context<Self>) {
        if self.state.demo {
            return;
        }
        let launched = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .arg("--demo")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        });
        self.notice = Some(match launched {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
                "Opened Relay Demo in its own window. It uses sample data only.".into()
            }
            Err(e) => format!("Cannot open the demo: {e}"),
        });
        cx.notify();
    }

    fn receive(&mut self, state: Snapshot) {
        if !state.running {
            self.paused = None;
            self.pulse = None;
        }
        if let Some(latest) = state.activity.samples.last()
            && self
                .state
                .activity
                .samples
                .last()
                .is_none_or(|old| latest.at > old.at)
            && (chrono::Utc::now() - latest.at).num_seconds() < 7
        {
            let cutoff = self
                .state
                .activity
                .samples
                .last()
                .map_or(latest.at - chrono::Duration::seconds(1), |s| s.at);
            self.pulse = Some((cutoff, std::time::Instant::now()));
        }
        self.state = state;
        self.notice = None;
        self.settle_edits();
        self.models.sync(&self.state);
    }

    fn field_mut(&mut self, id: FieldId) -> Option<&mut TextField> {
        match id {
            FieldId::Search => Some(&mut self.search),
            FieldId::Name => self.editor.as_mut().map(|e| &mut e.name),
            FieldId::Url => self.editor.as_mut().map(|e| &mut e.url),
            FieldId::Key(index) => self
                .editor
                .as_mut()
                .and_then(|e| e.keys.get_mut(index))
                .map(|k| &mut k.secret),
            FieldId::Confirm => self.confirm.as_mut().map(|c| &mut c.typed),
            FieldId::Model => Some(&mut self.models.name),
            FieldId::Alias => Some(&mut self.models.alias),
            FieldId::Exclude => Some(&mut self.models.exclude),
        }
    }

    fn submit(&mut self, id: FieldId, window: &mut Window, cx: &mut Context<Self>) {
        match id {
            FieldId::Search => {}
            FieldId::Name | FieldId::Url | FieldId::Key(_) => self.save_editor(cx),
            FieldId::Confirm => self.confirm_delete(cx),
            FieldId::Model | FieldId::Alias => self.add_alias(window, cx),
            FieldId::Exclude => self.add_excluded(window, cx),
        }
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_some() || self.confirm.is_some() {
            self.close_forms(window, cx);
        } else if self.page == Page::Models {
            self.search.clear();
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn sidebar(&self, cx: &Context<Self>) -> Div {
        let attention = self.state.needs_attention(chrono::Utc::now());
        stack()
            .w(px(205.))
            .h_full()
            .flex_shrink_0()
            .bg(paint(SOFT))
            .border_r_1()
            .border_color(paint(LINE))
            .px(px(14.))
            .pt(px(56.))
            .pb(px(18.))
            .gap(px(5.))
            .child(
                row()
                    .pl(px(10.))
                    .mb(px(29.))
                    .child(brand())
                    .child(bold("Relay", 23., INK)),
            )
            .children(
                [
                    Page::Overview,
                    Page::Accounts,
                    Page::Models,
                    Page::Routing,
                    Page::Settings,
                ]
                .map(|p| {
                    let active = p == self.page;
                    let color = if active { VIOLET } else { MUTED };
                    row()
                        .id(p.title())
                        .px(px(13.))
                        .h(px(41.))
                        .rounded(px(9.))
                        .cursor_pointer()
                        .tab_index(0)
                        .border_1()
                        .border_color(rgba(0))
                        .focus(|d| d.border_color(paint(VIOLET)))
                        .when(active, |d| d.bg(paint(ACCENT_BG)))
                        .when(!active, |d| d.hover(|d| d.bg(paint(LINE))))
                        .child(glyph(p.title(), color))
                        .child(bold(p.title(), 14., color))
                        .when(p == Page::Accounts && attention, |d| {
                            d.child(div().flex_1())
                                .child(div().size(px(8.)).rounded_full().bg(paint(AMBER)))
                        })
                        .on_click(cx.listener(move |v, _, window, cx| v.navigate(p, window, cx)))
                }),
            )
            .child(div().flex_1())
            .when(self.state.demo, |d| {
                d.child(label("Demo · sample data only", 12., MUTED).px(px(10.)))
            })
            .child(
                row()
                    .px(px(10.))
                    .child(
                        div()
                            .size(px(8.))
                            .rounded_full()
                            .bg(paint(if self.state.running { GREEN } else { TRACK })),
                    )
                    .child(bold(
                        if self.state.running {
                            "Running"
                        } else {
                            "Stopped"
                        },
                        13.,
                        INK,
                    )),
            )
    }

    fn settings_view(&self, cx: &Context<Self>) -> Div {
        use worker::Theme;
        let port = if self.state.port == 0 {
            worker::PORT
        } else {
            self.state.port
        };
        let endpoint = format!("http://127.0.0.1:{port}/v1");
        let on = self.state.running;
        let title = if on { "Stop proxy" } else { "Start proxy" };
        let note = if self.state.demo {
            "Demo changes stay in this window. No port opens and no keys are copied."
        } else if on {
            "Stopping disconnects clients. Stop before changing API providers or models."
        } else {
            "Start the proxy to connect clients and load sign-ins."
        };
        let controls = row()
            .flex_wrap()
            .child(label(endpoint.clone(), 14., INK).font_family("Menlo"))
            .child(div().flex_1())
            .child(button(
                "endpoint",
                "Copy URL",
                "copy",
                !self.state.demo,
                move |v, _, cx| v.copy(&endpoint, cx),
                cx,
            ))
            .child(button(
                "key",
                "Copy client key",
                "copy",
                on && !self.state.busy && !self.state.demo,
                |v, _, cx| v.send(Command::CopyClientKey, cx),
                cx,
            ));
        let connection = panel()
            .child(
                row()
                    .p(px(18.))
                    .child(bold("Local proxy", 16., INK))
                    .child(div().flex_1())
                    .child(button(
                        "service",
                        title,
                        title,
                        !self.state.busy,
                        Relay::toggle_proxy,
                        cx,
                    )),
            )
            .child(
                section()
                    .child(label("Client base URL", 12., MUTED))
                    .child(controls)
                    .child(label(note, 12., MUTED)),
            );
        let themes = [
            (Theme::System, "System"),
            (Theme::Light, "Light"),
            (Theme::Dark, "Dark"),
        ];
        let appearance = row()
            .p(px(18.))
            .flex_wrap()
            .child(bold("Appearance", 16., INK))
            .child(div().flex_1())
            .children(themes.map(|(theme, name)| {
                segment(
                    name,
                    name,
                    self.state.theme == theme,
                    move |v, _, cx| {
                        if !v.state.busy {
                            v.send(Command::Theme(theme), cx)
                        }
                    },
                    cx,
                )
            }));
        let version = if self.state.sdk_version.is_empty() {
            "unknown"
        } else {
            &self.state.sdk_version
        };
        let updates = panel()
            .child(
                row()
                    .flex_wrap()
                    .p(px(18.))
                    .child(bold("Proxy core", 16., INK))
                    .child(label(version.to_owned(), 13., MUTED))
                    .child(div().flex_1())
                    .child(button(
                        "sdk-update",
                        "Check for updates",
                        "",
                        !self.state.busy,
                        |v, _, cx| v.send(Command::CheckVersion, cx),
                        cx,
                    )),
            )
            .when_some(self.state.update_result.clone(), |d, result| {
                d.child(section().child(label(result, 13., INK)))
            });
        stack()
            .gap(px(16.))
            .flex_shrink_0()
            .child(connection)
            .child(panel().child(appearance))
            .child(updates)
            .when(!self.state.demo, |d| {
                d.child(
                    panel().child(
                        row()
                            .p(px(18.))
                            .child(
                                stack()
                                    .flex_1()
                                    .gap(px(4.))
                                    .child(bold("Demo", 16., INK))
                                    .child(label(
                                        "Try Relay with sample accounts in a separate window.",
                                        13.,
                                        MUTED,
                                    )),
                            )
                            .child(button(
                                "open-demo",
                                "Open demo",
                                "open",
                                true,
                                |v, _, cx| v.open_demo(cx),
                                cx,
                            )),
                    ),
                )
            })
            .when_some(self.state.config_error.clone(), |d, e| {
                d.child(notice(e, Tone::Bad))
            })
    }

    fn body(&self, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        if self.editor.is_some() {
            return vec![self.editor_view(window, cx).into_any_element()];
        }
        if self.confirm.is_some() {
            return vec![self.confirm_view(window, cx).into_any_element()];
        }
        match self.page {
            Page::Overview => vec![self.overview().into_any_element()],
            Page::Routing => vec![self.routing_view(cx).into_any_element()],
            Page::Settings => vec![self.settings_view(cx).into_any_element()],
            Page::Accounts => vec![
                self.priority_card(cx).into_any_element(),
                self.accounts_view(cx).into_any_element(),
            ],
            Page::Models => self.models_view(window, cx),
        }
    }
}

impl Render for Relay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        apply_theme(self.state.theme, window.appearance());
        let message = self.notice.as_deref().unwrap_or_else(|| match self.page {
            Page::Overview => "",
            Page::Settings if self.state.error => &self.state.message,
            page if page == self.feedback_page => &self.state.message,
            _ => "",
        });
        let show_message = !matches!(message, "" | "Stopped" | "Running");
        div()
            .size_full()
            .flex()
            .bg(paint(SURFACE))
            .text_color(paint(INK))
            .track_focus(&self.focus)
            .on_action(
                cx.listener(|v, _: &Settings, window, cx| v.navigate(Page::Settings, window, cx)),
            )
            .on_action(
                cx.listener(|v, _: &Routing, window, cx| v.navigate(Page::Routing, window, cx)),
            )
            .on_action(cx.listener(|v, _: &Refresh, _, cx| {
                if v.state.running && !v.state.busy {
                    v.send(Command::Refresh, cx)
                }
            }))
            .on_action(
                cx.listener(|v, _: &Overview, window, cx| v.navigate(Page::Overview, window, cx)),
            )
            .on_action(
                cx.listener(|v, _: &Accounts, window, cx| v.navigate(Page::Accounts, window, cx)),
            )
            .on_action(
                cx.listener(|v, _: &Models, window, cx| v.navigate(Page::Models, window, cx)),
            )
            .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &FocusPrev, window, cx| window.focus_prev(cx)))
            .on_key_down(cx.listener(|v, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if key.key == "escape" {
                    return v.escape(window, cx);
                }
                let typing = !key.modifiers.platform && !key.modifiers.control;
                if v.page == Page::Models
                    && v.models.pane == models::Pane::Clients
                    && v.editor.is_none()
                    && typing
                    && key.key != "enter"
                    && key.key != "space"
                    && let Some(typed) = &key.key_char
                {
                    v.search.insert(typed);
                    v.search.focus.focus(window, cx);
                    cx.notify();
                }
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
                            .pb(px(17.))
                            .child(bold(self.page.title(), 27., INK))
                            .child(div().flex_1())
                            .when(self.page == Page::Accounts, |d| {
                                d.child(button(
                                    "check-all",
                                    "Check all accounts",
                                    "",
                                    self.state.running && !self.state.busy,
                                    |v, _, cx| v.send(Command::CheckAccounts(None), cx),
                                    cx,
                                ))
                            })
                            .when(matches!(self.page, Page::Accounts | Page::Models), |d| {
                                d.child(button(
                                    "refresh",
                                    if self.state.busy {
                                        "Working…"
                                    } else {
                                        "Refresh"
                                    },
                                    "Refresh",
                                    self.state.running && !self.state.busy,
                                    |v, _, cx| v.send(Command::Refresh, cx),
                                    cx,
                                ))
                            }),
                    )
                    .when(show_message, |d| {
                        d.child(
                            label(
                                message.to_owned(),
                                13.,
                                if self.state.error && self.notice.is_none() {
                                    RED
                                } else {
                                    MUTED
                                },
                            )
                            .px(px(32.))
                            .pb(px(12.)),
                        )
                    })
                    .child(
                        stack()
                            .id(self.page.title().to_lowercase())
                            .overflow_y_scroll()
                            .when(
                                self.page == Page::Accounts
                                    && self.editor.is_none()
                                    && self.confirm.is_none(),
                                |d| d.track_scroll(&self.account_scroll),
                            )
                            .flex_1()
                            .min_h_0()
                            .px(px(32.))
                            .pb(px(32.))
                            .gap(px(17.))
                            .children(self.body(window, cx)),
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
    let mode = Mode::from_args(std::env::args_os());
    let demo = mode == Mode::Demo;
    let app = gpui_platform::application();
    app.on_reopen(|cx| cx.activate(true));
    app.run(move |cx| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-1", Overview, None),
            KeyBinding::new("cmd-2", Accounts, None),
            KeyBinding::new("cmd-3", Models, None),
            KeyBinding::new("cmd-r", Refresh, None),
            KeyBinding::new("cmd-4", Routing, None),
            KeyBinding::new("cmd-,", Settings, None),
            KeyBinding::new("cmd-w", Hide, None),
            KeyBinding::new("tab", FocusNext, None),
            KeyBinding::new("shift-tab", FocusPrev, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(move |_: &Hide, cx| if demo { cx.quit() } else { cx.hide() });
        let name = if demo { "Relay Demo" } else { "Relay" };
        cx.set_menus([
            Menu::new(name).items([
                MenuItem::action(format!("Hide {name}"), Hide),
                MenuItem::action(format!("Quit {name}"), Quit),
            ]),
            Menu::new("View").items([
                MenuItem::action("Overview", Overview),
                MenuItem::action("Accounts", Accounts),
                MenuItem::action("Models", Models),
                MenuItem::action("Live routing", Routing),
                MenuItem::action("Settings", Settings),
                MenuItem::action("Refresh", Refresh),
            ]),
        ]);
        let (send, rx, join) = worker::launch(&mode);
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
                    title: Some(name.into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(21.), px(18.))),
                }),
                ..Default::default()
            },
            move |window, cx| {
                window.on_window_should_close(cx, move |_, cx| {
                    if demo {
                        cx.quit();
                    } else {
                        cx.hide();
                    }
                    false
                });
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    focus.focus(window, cx);
                    cx.observe_window_appearance(window, |_, _, cx| cx.notify())
                        .detach();
                    cx.spawn(async move |this, cx| {
                        let mut last_second = 0;
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_millis(180))
                                .await;
                            if this
                                .update(cx, |v: &mut Relay, cx| {
                                    let second = chrono::Utc::now().timestamp();
                                    if second != last_second && v.state.running {
                                        last_second = second;
                                        cx.notify();
                                    }
                                    while let Ok(s) = rx.try_recv() {
                                        v.receive(s);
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
                        state: Snapshot {
                            demo,
                            ..Default::default()
                        },
                        send,
                        page: Page::Overview,
                        feedback_page: Page::Accounts,
                        paused: None,
                        pulse: None,
                        focus,
                        search: TextField::new(cx, "Type to filter models", 128),
                        notice: None,
                        filter: Filter::All,
                        account_scroll: ScrollHandle::new(),
                        expanded: HashSet::new(),
                        editor: None,
                        confirm: None,
                        models: ModelsDraft::new(cx),
                        next_request: 0,
                        _tray: if demo { None } else { tray() },
                    }
                })
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true)
    });
}
