mod accounts;
mod dashboard;
mod editor;
mod field;
mod models;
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
use ui::{
    INK, LINE, MUTED, RED, Tone, VIOLET, WHITE, bold, button, glyph, label, notice, row, stack,
};
use worker::{Command, Edit, Mode, Snapshot};

actions!(
    relay,
    [
        Quit,
        Hide,
        ToggleProxy,
        Refresh,
        Overview,
        Accounts,
        Models,
        FocusNext,
        FocusPrev
    ]
);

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

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Issues,
}

struct Relay {
    state: Snapshot,
    send: Sender<Command>,
    page: Page,
    focus: FocusHandle,
    search: TextField,
    notice: Option<String>,
    filter: Filter,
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

impl Relay {
    fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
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
        stack()
            .w(px(205.))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(0xf6f6fb))
            .border_r_1()
            .border_color(rgb(LINE))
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
            .children([Page::Overview, Page::Accounts, Page::Models].map(|p| {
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
                    .focus(|d| d.border_color(rgb(VIOLET)))
                    .when(active, |d| d.bg(rgb(0xeae6ff)))
                    .when(!active, |d| d.hover(|d| d.bg(rgb(0xededf5))))
                    .child(glyph(p.title(), color))
                    .child(bold(p.title(), 14., color))
                    .on_click(cx.listener(move |v, _, window, cx| v.navigate(p, window, cx)))
            }))
            .child(div().flex_1())
            .when(!self.state.demo, |d| {
                d.child(
                    button(
                        "open-demo",
                        "Open demo",
                        "open",
                        true,
                        |v, _, cx| v.open_demo(cx),
                        cx,
                    )
                    .mb(px(10.)),
                )
            })
            .child(row().px(px(10.)).child(glyph("status", MUTED)).child(label(
                if self.state.demo {
                    "Demo data only"
                } else {
                    "Local only"
                },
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
                    .child(label(endpoint.clone(), 14., 0xeeeaff).font_family("Menlo"))
                    .when(!self.state.demo, |row| {
                        row.cursor_pointer()
                            .child(glyph("copy", WHITE))
                            .on_click(cx.listener(move |v, _, _, cx| v.copy(&endpoint, cx)))
                    }),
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
                        on && !self.state.busy && !self.state.demo,
                        |v, _, cx| v.send(Command::CopyClientKey, cx),
                        cx,
                    )),
            )
    }

    fn body(&self, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        if self.editor.is_some() {
            return vec![self.editor_view(window, cx).into_any_element()];
        }
        if self.confirm.is_some() {
            return vec![self.confirm_view(window, cx).into_any_element()];
        }
        match self.page {
            Page::Overview => vec![
                self.hero(cx).into_any_element(),
                self.provider_summaries().into_any_element(),
                self.activity_view().into_any_element(),
                self.summary_view(cx).into_any_element(),
            ],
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
            .on_action(cx.listener(|v, _: &ToggleProxy, window, cx| v.toggle_proxy(window, cx)))
            .on_action(cx.listener(|v, _: &Refresh, _, cx| {
                if v.state.running && !v.state.busy {
                    v.send(Command::Refresh, cx)
                }
            }))
            .on_action(cx.listener(|v, _: &Overview, window, cx| {
                v.navigate(Page::Overview, window, cx)
            }))
            .on_action(cx.listener(|v, _: &Accounts, window, cx| {
                v.navigate(Page::Accounts, window, cx)
            }))
            .on_action(cx.listener(|v, _: &Models, window, cx| {
                v.navigate(Page::Models, window, cx)
            }))
            .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &FocusPrev, window, cx| window.focus_prev(cx)))
            .on_key_down(cx.listener(|v, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if key.key == "escape" {
                    return v.escape(window, cx);
                }
                let typing = !key.modifiers.platform && !key.modifiers.control;
                if v.page == Page::Models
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
                            .when(self.page == Page::Overview, |d| {
                                d.child(label(format!("Core {}",self.state.sdk_version),12.,MUTED))
                                .child(button("sdk-update","Check for updates","",!self.state.busy,|v,_,cx|v.send(Command::CheckVersion,cx),cx))
                            })
                            .when(self.page == Page::Accounts, |d| d.child(button("check-all","Check all accounts","",self.state.running && !self.state.busy,|v,_,cx|v.send(Command::CheckAccounts(None),cx),cx)))
                            .child(button(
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
                            )),
                    )
                    .when(self.state.demo, |d| {
                        d.child(
                            notice(
                                "Demo mode. The proxy and accounts are simulated. Changes disappear when you close this window.",
                                Tone::Brand,
                            )
                            .mx(px(32.))
                            .mb(px(12.)),
                        )
                    })
                    .when(show_message, |d| {
                        d.child(
                            label(
                                message.clone(),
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
            KeyBinding::new("cmd-shift-p", ToggleProxy, None),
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
                MenuItem::action("Refresh", Refresh),
            ]),
            Menu::new("Proxy").items([MenuItem::action("Start or Stop Proxy", ToggleProxy)]),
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
                    cx.spawn(async move |this, cx| {
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_millis(180))
                                .await;
                            if this
                                .update(cx, |v: &mut Relay, cx| {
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
                        state: Snapshot::default(),
                        send,
                        page: Page::Overview,
                        focus,
                        search: TextField::new(cx, "Type to filter models", 128),
                        notice: None,
                        filter: Filter::All,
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
