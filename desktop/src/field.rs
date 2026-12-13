use gpui::{prelude::*, *};

use crate::Relay;
use crate::ui::{INK, LINE, MUTED, SURFACE, VIOLET, label, paint, row};

const SHOWN_TAIL: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldId {
    Search,
    Name,
    Url,
    Key(usize),
    Confirm,
    Model,
    Alias,
    Exclude,
}

impl FieldId {
    fn element(self) -> ElementId {
        match self {
            FieldId::Search => "field-search".into(),
            FieldId::Name => "field-name".into(),
            FieldId::Url => "field-url".into(),
            FieldId::Key(index) => ("field-key", index).into(),
            FieldId::Confirm => "field-confirm".into(),
            FieldId::Model => "field-model".into(),
            FieldId::Alias => "field-alias".into(),
            FieldId::Exclude => "field-exclude".into(),
        }
    }
}

pub enum Key {
    Submit,
    Handled,
    Ignored,
}

pub struct Buffer {
    text: String,
    max: usize,
}

impl Buffer {
    pub fn insert(&mut self, text: &str) {
        let room = self.max.saturating_sub(self.text.chars().count());
        self.text
            .extend(text.chars().filter(|c| !c.is_control()).take(room));
    }

    pub fn clear(&mut self) {
        self.text.clear();
    }

    pub fn key(&mut self, stroke: &Keystroke, paste: impl FnOnce() -> Option<String>) -> Key {
        let platform = stroke.modifiers.platform;
        match stroke.key.as_str() {
            "enter" => Key::Submit,
            "escape" | "tab" => Key::Ignored,
            "backspace" if platform => {
                self.clear();
                Key::Handled
            }
            "backspace" => {
                self.text.pop();
                Key::Handled
            }
            "v" if platform => {
                if let Some(text) = paste() {
                    self.insert(text.trim());
                }
                Key::Handled
            }
            _ if platform || stroke.modifiers.control => Key::Ignored,
            _ => match &stroke.key_char {
                Some(typed) => {
                    self.insert(typed);
                    Key::Handled
                }
                None => Key::Ignored,
            },
        }
    }
}

pub struct TextField {
    buffer: Buffer,
    pub focus: FocusHandle,
    placeholder: SharedString,
    secret: bool,
}

impl TextField {
    pub fn new(cx: &mut App, placeholder: impl Into<SharedString>, max: usize) -> TextField {
        TextField {
            buffer: Buffer {
                text: String::new(),
                max,
            },
            focus: cx.focus_handle().tab_stop(true),
            placeholder: placeholder.into(),
            secret: false,
        }
    }

    pub fn secret(cx: &mut App, placeholder: impl Into<SharedString>) -> TextField {
        TextField {
            secret: true,
            ..TextField::new(cx, placeholder, 4096)
        }
    }

    pub fn with_text(mut self, text: &str) -> TextField {
        self.buffer.insert(text);
        self
    }

    pub fn text(&self) -> &str {
        &self.buffer.text
    }

    pub fn insert(&mut self, text: &str) {
        self.buffer.insert(text);
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    fn shown(&self, focused: bool) -> (SharedString, crate::ui::Swatch) {
        let text = &self.buffer.text;
        if text.is_empty() {
            return (self.placeholder.clone(), MUTED);
        }
        let count = text.chars().count();
        if self.secret {
            return ("•".repeat(count.min(32)).into(), INK);
        }
        if focused && count > SHOWN_TAIL {
            let tail: String = text.chars().skip(count - SHOWN_TAIL).collect();
            return (format!("…{tail}").into(), INK);
        }
        (text.clone().into(), INK)
    }

    pub fn render(&self, id: FieldId, window: &Window, cx: &Context<Relay>) -> Stateful<Div> {
        let focused = self.focus.is_focused(window);
        let (text, color) = self.shown(focused);
        row()
            .id(id.element())
            .track_focus(&self.focus)
            .gap(px(1.))
            .h(px(32.))
            .min_w(px(80.))
            .px(px(10.))
            .rounded(px(7.))
            .border_1()
            .border_color(paint(if focused { VIOLET } else { LINE }))
            .bg(paint(SURFACE))
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .child(
                label(text, 13., color)
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .when(self.secret && !self.buffer.text.is_empty(), |d| {
                        d.font_family("Menlo")
                    }),
            )
            .when(focused, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .w(px(1.5))
                        .h(px(16.))
                        .bg(paint(VIOLET)),
                )
            })
            .on_key_down(cx.listener(move |v, event: &KeyDownEvent, window, cx| {
                v.field_key(id, event, window, cx)
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _, window, cx| {
                    cx.stop_propagation();
                    v.focus_field(id, window, cx)
                }),
            )
    }
}

impl Relay {
    pub fn focus_field(&mut self, id: FieldId, window: &mut Window, cx: &mut Context<Relay>) {
        if let Some(field) = self.field_mut(id) {
            field.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn field_key(
        &mut self,
        id: FieldId,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Relay>,
    ) {
        let clipboard = cx.read_from_clipboard().and_then(|item| item.text());
        let Some(field) = self.field_mut(id) else {
            return;
        };
        match field.buffer.key(&event.keystroke, || clipboard) {
            Key::Submit => {
                cx.stop_propagation();
                self.submit(id, window, cx);
            }
            Key::Handled => cx.stop_propagation(),
            Key::Ignored => {}
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui::Keystroke;

    use super::{Buffer, Key};

    fn field(max: usize) -> Buffer {
        Buffer {
            text: String::new(),
            max,
        }
    }

    fn stroke(text: &'static str) -> Keystroke {
        Keystroke::parse(text).unwrap()
    }

    #[test]
    fn typing_paste_and_limits() {
        let mut f = field(10);
        f.insert("ab\ncd\u{7}");
        assert_eq!(f.text, "abcd");
        assert!(matches!(
            f.key(&stroke("cmd-v"), || Some("  0123456789  ".into())),
            Key::Handled
        ));
        assert_eq!(f.text, "abcd012345");
        assert!(matches!(f.key(&stroke("backspace"), || None), Key::Handled));
        assert_eq!(f.text, "abcd01234");
        assert!(matches!(f.key(&stroke("enter"), || None), Key::Submit));
        assert!(matches!(f.key(&stroke("escape"), || None), Key::Ignored));
        assert!(matches!(
            f.key(&stroke("cmd-backspace"), || None),
            Key::Handled
        ));
        assert!(f.text.is_empty());
    }
}
