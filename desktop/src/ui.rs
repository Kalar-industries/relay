use gpui::{prelude::*, *};

use crate::Relay;

use crate::worker::Theme;

thread_local! {
    static DARK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn apply_theme(theme: Theme, appearance: WindowAppearance) {
    DARK.set(match theme {
        Theme::System => matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
        Theme::Dark => true,
        Theme::Light => false,
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Swatch(u32, u32);

pub fn paint(s: Swatch) -> Rgba {
    rgb(if DARK.get() { s.1 } else { s.0 })
}

pub const INK: Swatch = Swatch(0x202034, 0xf2f1fc);
pub const MUTED: Swatch = Swatch(0x656579, 0xb1b0c7);
pub const LINE: Swatch = Swatch(0xe4e4ed, 0x3b3c4d);
pub const VIOLET: Swatch = Swatch(0x6044d5, 0xb5a4ff);
pub const SURFACE: Swatch = Swatch(0xffffff, 0x20212c);
pub const RED: Swatch = Swatch(0xb33340, 0xff8c9b);
pub const SOFT: Swatch = Swatch(0xf7f7fb, 0x181922);
pub const CARD_HOVER: Swatch = Swatch(0xf1efff, 0x302e45);
pub const ACCENT_BG: Swatch = Swatch(0xeeeaff, 0x373152);
pub const GREEN: Swatch = Swatch(0x168057, 0x54d9a6);
pub const AMBER: Swatch = Swatch(0x905100, 0xf5bb60);
pub const TRACK: Swatch = Swatch(0xcacbd7, 0x545568);
pub const KNOB: Swatch = Swatch(0xffffff, 0xffffff);
pub const BRAND: Swatch = Swatch(0x6044d5, 0x7455dc);
pub const CLAUDE: Swatch = Swatch(0xb84620, 0xff966f);
pub const GEMINI: Swatch = Swatch(0x1a73e8, 0x6ea8fe);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Good,
    Bad,
    Warn,
    Quiet,
    Accent,
}

impl Tone {
    fn colors(self) -> (Swatch, Swatch) {
        match self {
            Tone::Good => (Swatch(0x17704a, 0x80e7b7), Swatch(0xe3f6ec, 0x163e32)),
            Tone::Bad => (RED, Swatch(0xfde8ea, 0x4b2635)),
            Tone::Warn => (AMBER, Swatch(0xfff1d9, 0x48351e)),
            Tone::Quiet => (MUTED, Swatch(0xededf3, 0x30313f)),
            Tone::Accent => (VIOLET, ACCENT_BG),
        }
    }
}

pub fn row() -> Div {
    div().flex().items_center().gap(px(10.))
}

pub fn stack() -> Div {
    div().flex().flex_col()
}

pub fn label(text: impl Into<SharedString>, size: f32, color: Swatch) -> Div {
    div()
        .text_size(px(size))
        .text_color(paint(color))
        .child(text.into())
}

pub fn bold(text: impl Into<SharedString>, size: f32, color: Swatch) -> Div {
    label(text, size, color).font_weight(FontWeight::SEMIBOLD)
}

pub fn panel() -> Div {
    stack()
        .flex_shrink_0()
        .rounded(px(15.))
        .border_1()
        .border_color(paint(LINE))
        .bg(paint(SURFACE))
        .overflow_hidden()
}

pub fn section() -> Div {
    stack()
        .px(px(18.))
        .py(px(14.))
        .gap(px(10.))
        .border_t_1()
        .border_color(paint(LINE))
}

pub fn chip(text: impl Into<SharedString>, tone: Tone) -> Div {
    let (fg, bg) = tone.colors();
    div()
        .flex_shrink_0()
        .px(px(8.))
        .py(px(3.))
        .rounded_full()
        .bg(paint(bg))
        .child(bold(text, 11., fg))
}

pub fn notice(text: impl Into<SharedString>, tone: Tone) -> Div {
    let (fg, bg) = tone.colors();
    row()
        .flex_shrink_0()
        .px(px(14.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(paint(bg))
        .child(label(text, 13., fg).flex_1().min_w_0())
}

pub fn drawer() -> Div {
    stack()
        .bg(paint(SOFT))
        .px(px(18.))
        .py(px(14.))
        .gap(px(12.))
        .border_t_1()
        .border_color(paint(LINE))
}

pub fn subcard() -> Div {
    stack()
        .bg(paint(SURFACE))
        .rounded(px(10.))
        .border_1()
        .border_color(paint(LINE))
        .px(px(14.))
        .py(px(12.))
        .gap(px(8.))
}

pub fn glyph(name: &str, color: Swatch) -> Svg {
    let path = match name {
        "Overview" => "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z",
        "Accounts" => {
            "M15 21v-2a6 5 0 0 0-12 0v2M13 8a4 4 0 1 1-8 0 4 4 0 1 1 8 0M17 5q6 3 0 6M18 15q4 1 3 6"
        }
        "Live routing" => {
            "M3 5h4v4H3zM17 3h4v4h-4zM17 17h4v4h-4zM7 7c7 0 3-2 10-2M7 7c7 0 3 12 10 12"
        }
        "Settings" => {
            "M3 7h3m4 0h11M3 17h11m4 0h3M10 7a2 2 0 1 1-4 0 2 2 0 0 1 4 0M18 17a2 2 0 1 1-4 0 2 2 0 0 1 4 0"
        }
        "Refresh" => "M20 10a8 8 0 1 0-1 6M20 4v6h-6",
        "copy" => "M9 9h12v12H9zM5 15H3V3h12v2",
        "Start proxy" => "M6 4v16l13-8z",
        "Stop proxy" => "M5 5h14v14H5z",
        "priority" => "M6 20V4m-4 4 4-4 4 4M18 4v16m-4-4 4 4 4-4",
        "Claude" => "M12 2v20M2 12h20M5 5l14 14M5 19 19 5M8 3l8 18M3 8l18 8M16 3 8 21M3 16 21 8",
        "Codex" => "M3 6l7 6-7 6M13 18h8",
        "Gemini" => "M12 2l2.6 7.4L22 12l-7.4 2.6L12 22l-2.6-7.4L2 12l7.4-2.6z",
        "search" => "M16 16l5 5M18 10a8 8 0 1 1-16 0 8 8 0 1 1 16 0",
        "plus" => "M12 5v14M5 12h14",
        "open" => "M14 4h6v6M20 4l-9 9M18 14v6H4V6h6",
        "down" => "M6 9l6 6 6-6",
        "up" => "M6 15l6-6 6 6",
        "key" => "M12 15a4 4 0 1 1-8 0 4 4 0 1 1 8 0M11 12l9-9M17 6l3 3M14 9l2 2",
        _ => "M3 12h4l3-8 4 16 3-8h4",
    };
    svg().data(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" d="{path}"/></svg>"#).as_bytes()).size(px(17.)).flex_shrink_0().text_color(paint(color))
}

pub fn button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    icon: &str,
    enabled: bool,
    action: impl Fn(&mut Relay, &mut Window, &mut Context<Relay>) + 'static,
    cx: &Context<Relay>,
) -> Stateful<Div> {
    styled_button(id, title, icon, false, enabled, action, cx)
}

pub fn danger_button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    enabled: bool,
    action: impl Fn(&mut Relay, &mut Window, &mut Context<Relay>) + 'static,
    cx: &Context<Relay>,
) -> Stateful<Div> {
    styled_button(id, title, "", true, enabled, action, cx)
}

fn styled_button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    icon: &str,
    danger: bool,
    enabled: bool,
    action: impl Fn(&mut Relay, &mut Window, &mut Context<Relay>) + 'static,
    cx: &Context<Relay>,
) -> Stateful<Div> {
    let text = title.into();
    let (ink, wash, ring) = if danger {
        let (fg, bg) = Tone::Bad.colors();
        (fg, bg, fg)
    } else {
        (INK, ACCENT_BG, VIOLET)
    };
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
        .border_color(paint(LINE))
        .bg(paint(SURFACE))
        .when(!icon.is_empty(), |d| {
            d.child(glyph(
                icon,
                match icon {
                    "Claude" => CLAUDE,
                    "Codex" => VIOLET,
                    "Gemini" => GEMINI,
                    _ => INK,
                },
            ))
        })
        .when(!text.is_empty(), |d| d.child(bold(text, 13., ink)))
        .when(!enabled, |d| d.opacity(0.45))
        .when(enabled, |d| {
            d.tab_index(0)
                .cursor_pointer()
                .hover(move |d| d.bg(paint(wash)))
                .focus(move |d| d.border_color(paint(ring)).bg(paint(wash)))
        })
        .on_click(cx.listener(move |v, _, window, cx| {
            cx.stop_propagation();
            if enabled {
                action(v, window, cx);
            }
        }))
}

pub fn filled(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    color: Swatch,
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
        .border_color(paint(color))
        .bg(paint(color))
        .child(bold(title, 13., SURFACE))
        .when(!enabled, |d| d.opacity(0.45))
        .when(enabled, |d| {
            d.tab_index(0)
                .cursor_pointer()
                .hover(|d| d.opacity(0.9))
                .focus(|d| d.border_color(paint(INK)))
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
        .border_color(paint(if active { VIOLET } else { LINE }))
        .bg(paint(if active { ACCENT_BG } else { SURFACE }))
        .focus(|d| d.border_color(paint(VIOLET)))
        .child(bold(title, 12., if active { VIOLET } else { INK }))
        .on_click(cx.listener(move |v, _, window, cx| action(v, window, cx)))
}

pub fn toggle_switch(
    id: impl Into<ElementId>,
    on: bool,
    enabled: bool,
    action: impl Fn(&mut Relay, &mut Window, &mut Context<Relay>) + 'static,
    cx: &Context<Relay>,
) -> Stateful<Div> {
    row()
        .id(id)
        .flex_shrink_0()
        .w(px(40.))
        .h(px(23.))
        .px(px(3.))
        .rounded_full()
        .border_1()
        .border_color(rgba(0))
        .bg(paint(if on { BRAND } else { TRACK }))
        .when(on, |d| d.justify_end())
        .child(div().size(px(15.)).bg(paint(KNOB)).rounded_full())
        .when(!enabled, |d| d.opacity(0.55))
        .when(enabled, |d| {
            d.tab_index(0)
                .cursor_pointer()
                .focus(|d| d.border_color(paint(INK)))
        })
        .on_click(cx.listener(move |v, _, window, cx| {
            cx.stop_propagation();
            if enabled {
                action(v, window, cx);
            }
        }))
}

pub fn settings_link(id: impl Into<ElementId>, cx: &Context<Relay>) -> Stateful<Div> {
    button(
        id,
        "Settings",
        "Settings",
        true,
        |v, w, cx| v.navigate(crate::Page::Settings, w, cx),
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::{GREEN, INK, RED, SURFACE, TRACK, Theme, WindowAppearance, apply_theme, paint};

    #[test]
    fn system_follows_appearance_and_overrides_keep_status_colors_distinct() {
        apply_theme(Theme::System, WindowAppearance::Light);
        let light = paint(SURFACE);
        apply_theme(Theme::System, WindowAppearance::VibrantDark);
        let dark = paint(SURFACE);
        assert_ne!(light, dark);
        for (theme, appearance, expected) in [
            (Theme::Light, WindowAppearance::Dark, light),
            (Theme::Dark, WindowAppearance::Light, dark),
        ] {
            apply_theme(theme, appearance);
            assert_eq!(paint(SURFACE), expected);
            assert!(paint(GREEN).g > paint(GREEN).r);
            assert!(paint(RED).r > paint(RED).g);
            assert_ne!(paint(GREEN), paint(TRACK));
            assert_ne!(paint(RED), paint(TRACK));
            assert_ne!(paint(INK), expected);
        }
    }
}
