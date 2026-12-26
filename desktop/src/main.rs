mod accounts;
mod charts;
mod dashboard;
mod editor;
mod field;
mod routing;
mod runway;
mod ui;
mod worker;

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::{Arc, mpsc::Sender};
use std::time::Duration;

use gpui::{prelude::*, *};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tray_icon::{
    Icon, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent, menu::MenuEvent,
};

use editor::{Confirm, Editor};
use field::{FieldId, TextField};
use ui::*;
use worker::{Command, Edit, Mode, Snapshot};

actions!(
    relay,
    [
        Quit, Hide, Routing, Settings, Refresh, Overview, Accounts, FocusNext, FocusPrev
    ]
);

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Overview,
    Accounts,
    Routing,
    Settings,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Accounts => "Accounts",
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
    Gemini,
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
    notice: Option<String>,
    filter: Filter,
    account_scroll: ScrollHandle,
    expanded: HashSet<String>,
    editor: Option<Editor>,
    confirm: Option<Confirm>,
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

    fn open_account(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = Filter::All;
        self.expanded.insert(key.to_string());
        self.account_scroll.set_offset(Point::default());
        self.navigate(Page::Accounts, window, cx);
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
    }

    fn field_mut(&mut self, id: FieldId) -> Option<&mut TextField> {
        match id {
            FieldId::Name => self.editor.as_mut().map(|e| &mut e.name),
            FieldId::Url => self.editor.as_mut().map(|e| &mut e.url),
            FieldId::Key(index) => self
                .editor
                .as_mut()
                .and_then(|e| e.keys.get_mut(index))
                .map(|k| &mut k.secret),
            FieldId::Confirm => self.confirm.as_mut().map(|c| &mut c.typed),
        }
    }

    fn submit(&mut self, id: FieldId, cx: &mut Context<Self>) {
        match id {
            FieldId::Name | FieldId::Url | FieldId::Key(_) => self.save_editor(cx),
            FieldId::Confirm => self.confirm_delete(cx),
        }
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_some() || self.confirm.is_some() {
            self.close_forms(window, cx);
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

    fn catalog_card(&self, cx: &Context<Self>) -> Div {
        let heading = row()
            .flex_wrap()
            .px(px(18.))
            .py(px(14.))
            .child(bold("Model catalog", 16., INK))
            .child(div().flex_1())
            .child(button(
                "catalog-check",
                if self.state.catalog_check.is_some() {
                    "Checking…"
                } else {
                    "Check now"
                },
                "",
                self.state.running && !self.state.busy && self.state.catalog_check.is_none(),
                |v, _, cx| v.send(Command::CheckCatalog, cx),
                cx,
            ));
        let Some(catalog) = &self.state.model_catalog else {
            return panel().child(heading).child(section().child(label(
                "No catalog check recorded yet.",
                13.,
                MUTED,
            )));
        };
        let run = &catalog.last_run;
        let outcome = match run.outcome.as_str() {
            "applied" => chip("Applied", Tone::Good),
            "unchanged" => chip("Up to date", Tone::Good),
            "partially_applied" => chip("Partly applied", Tone::Warn),
            "fetch_failed" => chip("Check failed", Tone::Bad),
            "rolled_back" => chip("Rolled back", Tone::Bad),
            _ => chip("Rejected", Tone::Bad),
        };
        let mut body = section().child(row().flex_wrap().child(outcome).when_some(
            run.finished_at.parse().ok(),
            |r, at| {
                r.child(label(
                    format!("Checked {}", worker::short_time(at)),
                    13.,
                    MUTED,
                ))
            },
        ));
        if let Some(core) = &catalog.core_upgrade {
            let target = if core.target.is_empty() {
                "Waiting for release"
            } else {
                &core.target
            };
            body = body.child(notice(
                format!("Core upgrade needed    {} → {target}", core.current),
                Tone::Warn,
            ));
        }
        if let Some(added) = &run.added {
            let ids = added
                .iter()
                .map(|m| m.id.as_str())
                .collect::<std::collections::BTreeSet<_>>();
            if !ids.is_empty() {
                body = body.child(
                    row().child(bold("Added", 13., GREEN)).child(
                        label(ids.into_iter().collect::<Vec<_>>().join(", "), 13., INK)
                            .flex_1()
                            .min_w_0(),
                    ),
                );
            }
        }
        for (id, held) in &catalog.held {
            let reason = match held.reason.as_str() {
                "served_missing" => "Missing from proxy",
                "smoke_failed" => "Test request failed",
                "core_rejected" => "Core rejected catalog",
                _ => "Unknown section",
            };
            body = body.child(
                row()
                    .flex_wrap()
                    .child(bold("Held", 13., AMBER))
                    .child(label(id.clone(), 13., INK))
                    .child(label(reason, 13., MUTED)),
            );
        }
        panel().child(heading).child(body)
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
            "Stopping disconnects clients. Stop before changing API providers or their models."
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
            .child(self.catalog_card(cx))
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
            Page::Overview => vec![self.overview(cx).into_any_element()],
            Page::Routing => vec![self.routing_view(cx).into_any_element()],
            Page::Settings => vec![self.settings_view(cx).into_any_element()],
            Page::Accounts => vec![
                self.priority_card(cx).into_any_element(),
                self.accounts_view(cx).into_any_element(),
            ],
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
            .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &FocusPrev, window, cx| window.focus_prev(cx)))
            .on_key_down(cx.listener(|v, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if key.key == "escape" {
                    v.escape(window, cx);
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
                            .when(self.page == Page::Accounts, |d| {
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

#[derive(Clone, Copy, Debug, PartialEq)]
enum WindowCommand {
    Show,
    Hide(ActivationPolicy),
    Quit,
}

impl WindowCommand {
    fn close(mode: &Mode, has_tray: bool) -> Self {
        match mode {
            Mode::Demo => Self::Quit,
            Mode::Real { .. } if has_tray => Self::Hide(ActivationPolicy::Accessory),
            Mode::Real { .. } => Self::Hide(ActivationPolicy::Regular),
        }
    }

    fn tray_click(event: TrayIconEvent) -> Option<Self> {
        match event {
            TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } => Some(Self::Show),
            _ => None,
        }
    }

    fn apply(self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Show => {
                cx.set_activation_policy(ActivationPolicy::Regular);
                #[cfg(target_os = "macos")]
                {
                    let main_thread = objc2::MainThreadMarker::new()
                        .expect("GPUI window commands run on the main thread");
                    let app = objc2_app_kit::NSApp(main_thread);
                    if app.isHidden() {
                        app.unhideWithoutActivation();
                    }
                    if let Some(main) = app
                        .windows()
                        .iter()
                        .find(|w| w.isMiniaturized() && w.canBecomeMainWindow())
                    {
                        main.deminiaturize(None);
                    }
                }
                cx.activate(true);
                window.activate_window();
            }
            Self::Hide(policy) => {
                cx.hide();
                cx.set_activation_policy(policy);
            }
            Self::Quit => cx.quit(),
        }
    }
}

fn tray(commands: UnboundedSender<WindowCommand>) -> Option<TrayIcon> {
    use tray_icon::menu::{Menu, MenuItem};
    let menu = Menu::new();
    for (id, title) in [("show", "Show Relay"), ("quit", "Quit Relay")] {
        menu.append(&MenuItem::with_id(id, title, true, None))
            .ok()?;
    }
    let click = commands.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let Some(command) = WindowCommand::tray_click(event) {
            let _ = click.send(command);
        }
    }));
    MenuEvent::set_event_handler(Some(Arc::new(move |event| {
        let command = match event.id.as_ref() {
            "show" => WindowCommand::Show,
            "quit" => WindowCommand::Quit,
            _ => return,
        };
        let _ = commands.send(command);
    })));

    const SIDE: usize = 44;
    let mut pixels = vec![0; SIDE * SIDE * 4];
    for (x, h) in [(7, 16), (19, 32), (31, 22)] {
        for i in x..x + 6 {
            for y in (SIDE - h) / 2..(SIDE + h) / 2 {
                pixels[4 * (SIDE * y + i) + 3] = 255;
            }
        }
    }
    let icon = Icon::from_rgba_with_scale(pixels, SIDE as u32, SIDE as u32, 2.0).ok()?;
    TrayIconBuilder::new()
        .with_icon_templated(icon)
        .with_menu_on_left_click(false)
        .with_menu(Box::new(menu))
        .build()
        .ok()
}

fn main() {
    let mode = Mode::from_args(std::env::args_os());
    let demo = mode == Mode::Demo;
    let app = gpui_platform::application();
    let (commands, mut events) = unbounded_channel();
    let reopen = commands.clone();
    app.on_reopen(move |_| {
        let _ = reopen.send(WindowCommand::Show);
    });
    app.run(move |cx| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-1", Overview, None),
            KeyBinding::new("cmd-2", Accounts, None),
            KeyBinding::new("cmd-r", Refresh, None),
            KeyBinding::new("cmd-3", Routing, None),
            KeyBinding::new("cmd-,", Settings, None),
            KeyBinding::new("cmd-w", Hide, None),
            KeyBinding::new("tab", FocusNext, None),
            KeyBinding::new("shift-tab", FocusPrev, None),
        ]);
        if !demo {
            cx.bind_keys([KeyBinding::new("cmd-h", Hide, None)]);
        }
        cx.on_action(|_: &Quit, cx| cx.quit());
        let tray = if demo { None } else { tray(commands.clone()) };
        let close = WindowCommand::close(&mode, tray.is_some());
        let hide = commands.clone();
        cx.on_action(move |_: &Hide, _| {
            let _ = hide.send(close);
        });
        let name = if demo { "Relay Demo" } else { "Relay" };
        cx.set_menus([
            Menu::new(name).items([
                MenuItem::action(format!("Hide {name}"), Hide),
                MenuItem::action(format!("Quit {name}"), Quit),
            ]),
            Menu::new("View").items([
                MenuItem::action("Overview", Overview),
                MenuItem::action("Accounts", Accounts),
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
        let _ = commands.send(WindowCommand::Show);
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
                window.on_window_should_close(cx, move |_, _| {
                    let _ = commands.send(close);
                    false
                });
                window
                    .spawn(cx, async move |cx| {
                        while let Some(command) = events.recv().await {
                            if cx.update(|window, cx| command.apply(window, cx)).is_err() {
                                break;
                            }
                        }
                    })
                    .detach();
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
                        notice: None,
                        filter: Filter::All,
                        account_scroll: ScrollHandle::new(),
                        expanded: HashSet::new(),
                        editor: None,
                        confirm: None,
                        next_request: 0,
                        _tray: tray,
                    }
                })
            },
        )
        .detach_and_log_err(cx);
    });
}

#[cfg(test)]
mod tests {
    use super::{ActivationPolicy, Mode, TrayIconEvent, WindowCommand};
    use tray_icon::{MouseButton, MouseButtonState::*};

    #[test]
    fn close_keeps_a_way_back_to_relay() {
        let real = Mode::Real { start_proxy: true };
        assert_eq!(
            WindowCommand::close(&real, true),
            WindowCommand::Hide(ActivationPolicy::Accessory)
        );
        assert_eq!(
            WindowCommand::close(&real, false),
            WindowCommand::Hide(ActivationPolicy::Regular)
        );
        assert_eq!(
            WindowCommand::close(&Mode::Demo, false),
            WindowCommand::Quit
        );
    }

    #[test]
    fn only_primary_button_release_requests_show() {
        let click = |button, button_state| {
            WindowCommand::tray_click(TrayIconEvent::Click {
                id: tray_icon::TrayIconId::new("relay"),
                position: Default::default(),
                rect: Default::default(),
                button,
                button_state,
            })
        };
        assert_eq!(click(MouseButton::Left, Down), None);
        assert_eq!(click(MouseButton::Left, Up), Some(WindowCommand::Show));
        assert_eq!(click(MouseButton::Right, Down), None);
        assert_eq!(click(MouseButton::Right, Up), None);
    }
}
