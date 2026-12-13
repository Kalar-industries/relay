use gpui::{prelude::*, *};

use crate::Relay;

pub const INK: u32 = 0x202034;
pub const MUTED: u32 = 0x69697e;
pub const LINE: u32 = 0xe6e6ef;
pub const VIOLET: u32 = 0x6246db;
pub const WHITE: u32 = 0xffffff;
pub const RED: u32 = 0xb33340;
pub const SOFT: u32 = 0xf8f8fc;

#[derive(Clone, Copy)]
pub enum Tone {
    Good,
    Bad,
    Warn,
    Quiet,
    Brand,
}

impl Tone {
    fn colors(self) -> (u32, u32) {
        match self {
            Tone::Good => (0x17704a, 0xe3f6ec),
            Tone::Bad => (0xa62b3a, 0xfde8ea),
            Tone::Warn => (0x8a5300, 0xfff1d9),
            Tone::Quiet => (0x55556a, 0xededf3),
            Tone::Brand => (VIOLET, 0xeeeaff),
        }
    }
}

pub fn row() -> Div {
    div().flex().items_center().gap(px(10.))
}

pub fn stack() -> Div {
    div().flex().flex_col()
}

pub fn label(text: impl Into<SharedString>, size: f32, color: u32) -> Div {
    div()
        .text_size(px(size))
        .text_color(rgb(color))
        .child(text.into())
}

pub fn bold(text: impl Into<SharedString>, size: f32, color: u32) -> Div {
    label(text, size, color).font_weight(FontWeight::SEMIBOLD)
}

pub fn panel() -> Div {
    stack()
        .flex_shrink_0()
        .rounded(px(15.))
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(WHITE))
        .overflow_hidden()
}

pub fn section() -> Div {
    stack()
        .px(px(18.))
        .py(px(14.))
        .gap(px(10.))
        .border_t_1()
        .border_color(rgb(LINE))
}

pub fn chip(text: impl Into<SharedString>, tone: Tone) -> Div {
    let (fg, bg) = tone.colors();
    div()
        .flex_shrink_0()
        .px(px(8.))
        .py(px(3.))
        .rounded_full()
        .bg(rgb(bg))
        .child(bold(text, 11., fg))
}

pub fn notice(text: impl Into<SharedString>, tone: Tone) -> Div {
    let (fg, bg) = tone.colors();
    div()
        .flex_shrink_0()
        .px(px(14.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(rgb(bg))
        .child(label(text, 13., fg))
}

pub fn fact(name: &'static str, value: impl IntoElement) -> Div {
    row()
        .items_start()
        .child(label(name, 12., MUTED).w(px(110.)).flex_shrink_0())
        .child(div().flex_1().min_w_0().child(value))
}

pub fn glyph(name: &str, color: u32) -> Svg {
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
        "plus" => "M12 5v14M5 12h14",
        "open" => "M14 4h6v6M20 4l-9 9M18 14v6H4V6h6",
        "down" => "M6 9l6 6 6-6",
        "up" => "M6 15l6-6 6 6",
        _ => "M3 12h4l3-8 4 16 3-8h4",
    };
    svg().data(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" d="{path}"/></svg>"#).as_bytes()).size(px(17.)).flex_shrink_0().text_color(rgb(color))
}

pub fn button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    icon: &str,
    enabled: bool,
    action: impl Fn(&mut Relay, &mut Window, &mut Context<Relay>) + 'static,
    cx: &Context<Relay>,
) -> Stateful<Div> {
    let text = title.into();
    row()
        .id(id)
        .flex_shrink_0()
        .gap(px(7.))
        .justify_center()
        .h(px(33.))
        .min_w(px(33.))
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
        .when(!enabled, |d| d.opacity(0.45))
        .when(enabled, |d| {
            d.tab_index(0)
                .cursor_pointer()
                .hover(|d| d.bg(rgb(0xf1efff)))
                .focus(|d| d.border_color(rgb(VIOLET)).bg(rgb(0xf1efff)))
                .on_click(cx.listener(move |v, _, window, cx| action(v, window, cx)))
        })
}

pub fn filled(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    color: u32,
    enabled: bool,
    action: impl Fn(&mut Relay, &mut Window, &mut Context<Relay>) + 'static,
    cx: &Context<Relay>,
) -> Stateful<Div> {
    row()
        .id(id)
        .flex_shrink_0()
        .justify_center()
        .h(px(33.))
        .px(px(14.))
        .rounded(px(8.))
        .border_2()
        .border_color(rgb(color))
        .bg(rgb(color))
        .child(bold(title, 13., WHITE))
        .when(!enabled, |d| d.opacity(0.45))
        .when(enabled, |d| {
            d.tab_index(0)
                .cursor_pointer()
                .hover(|d| d.opacity(0.9))
                .focus(|d| d.border_color(rgb(INK)))
                .on_click(cx.listener(move |v, _, window, cx| action(v, window, cx)))
        })
}

pub fn segment(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    active: bool,
    action: impl Fn(&mut Relay, &mut Window, &mut Context<Relay>) + 'static,
    cx: &Context<Relay>,
) -> Stateful<Div> {
    row()
        .id(id)
        .flex_shrink_0()
        .h(px(28.))
        .px(px(11.))
        .rounded(px(7.))
        .tab_index(0)
        .cursor_pointer()
        .border_1()
        .border_color(rgb(if active { VIOLET } else { LINE }))
        .bg(rgb(if active { 0xeeeaff } else { WHITE }))
        .focus(|d| d.border_color(rgb(VIOLET)))
        .child(bold(title, 12., if active { VIOLET } else { INK }))
        .on_click(cx.listener(move |v, _, window, cx| action(v, window, cx)))
}

pub fn meter(percent: f64) -> Div {
    div()
        .w(px(70.))
        .h(px(5.))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(LINE))
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(rgb(if percent >= 100. { 0xc84b56 } else { VIOLET }))
                .w(relative((percent / 100.).clamp(0., 1.) as f32)),
        )
}
