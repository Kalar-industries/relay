use gpui::{prelude::*, *};

use crate::Relay;
use crate::field::{FieldId, TextField};
use crate::ui::{
    INK, MUTED, RED, Tone, VIOLET, bold, button, filled, label, notice, panel, row, section,
    segment, stack,
};
use crate::worker::{
    Edit, Endpoint, GroupDraft, KeyDraft, Kind, ProviderGroup, STOP_TO_SAVE, Secret,
};

const MAX_NAME: usize = 64;
const MAX_URL: usize = 512;

pub struct KeyRow {
    existing: Option<(String, String)>,
    pub secret: TextField,
    removed: bool,
}

pub struct Editor {
    target: Option<String>,
    title: String,
    kind: Kind,
    pub name: TextField,
    pub url: TextField,
    pub keys: Vec<KeyRow>,
    error: Option<String>,
    revision: u64,
    request: Option<u64>,
}

pub struct Confirm {
    command: Option<crate::worker::Command>,
    title: String,
    detail: String,
    label_edit: bool,
    group: String,
    name: String,
    keys: usize,
    pub typed: TextField,
    revision: u64,
    error: Option<String>,
    request: Option<u64>,
}

impl Confirm {
    fn needs_input(&self) -> bool {
        !matches!(
            self.command,
            Some(
                crate::Command::OpenUsage { .. }
                    | crate::Command::Login(_)
                    | crate::Command::ClearLocal { .. }
            )
        )
    }
}

fn url_placeholder(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => "Blank uses https://api.anthropic.com",
        Kind::OpenAiCompatible => "https://api.example.com/v1",
    }
}

fn name_placeholder(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => "Optional, for example Work",
        Kind::OpenAiCompatible => "Required, for example Local Llama",
    }
}

impl Editor {
    fn draft(&self) -> GroupDraft {
        GroupDraft {
            kind: self.kind,
            name: self.name.text().to_string(),
            base_url: self.url.text().to_string(),
            keys: self
                .keys
                .iter()
                .filter(|k| !k.removed)
                .filter_map(|k| {
                    let typed = k.secret.text().trim();
                    match (&k.existing, typed.is_empty()) {
                        (Some((id, _)), true) => Some(KeyDraft::Keep(id.clone())),
                        (Some((id, _)), false) => {
                            Some(KeyDraft::Replace(id.clone(), Secret::new(typed)))
                        }
                        (None, true) => None,
                        (None, false) => Some(KeyDraft::New(Secret::new(typed))),
                    }
                })
                .collect(),
        }
    }
}

impl Relay {
    pub fn open_editor(
        &mut self,
        group: Option<&ProviderGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = group.map_or(Kind::OpenAiCompatible, |g| g.kind);
        let url = match group.map(|g| &g.endpoint) {
            Some(Endpoint::Url(url)) | Some(Endpoint::Unsafe(Some(url), _)) => url.as_str(),
            _ => "",
        };
        let keys = match group {
            Some(g) => g
                .keys
                .iter()
                .map(|k| KeyRow {
                    existing: Some((k.id.clone(), k.masked.clone())),
                    secret: TextField::secret(
                        cx,
                        format!("Blank keeps {}. Paste to replace.", k.masked),
                    ),
                    removed: false,
                })
                .collect(),
            None => vec![KeyRow {
                existing: None,
                secret: TextField::secret(cx, "Paste an API key"),
                removed: false,
            }],
        };
        let editor = Editor {
            target: group.map(|g| g.id.clone()),
            title: group.map_or("Add API provider".into(), |g| format!("Edit {}", g.name)),
            kind,
            name: TextField::new(cx, name_placeholder(kind), MAX_NAME)
                .with_text(group.map_or("", |g| g.custom_name.as_str())),
            url: TextField::new(cx, url_placeholder(kind), MAX_URL).with_text(url),
            keys,
            error: None,
            revision: self.state.revision,
            request: None,
        };
        editor.name.focus.focus(window, cx);
        self.editor = Some(editor);
        self.confirm = None;
        cx.notify();
    }

    pub fn close_forms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.confirm = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn set_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut().filter(|e| e.target.is_none()) {
            editor.kind = kind;
            let name = editor.name.text().to_string();
            let url = editor.url.text().to_string();
            editor.name = TextField::new(cx, name_placeholder(kind), MAX_NAME).with_text(&name);
            editor.url = TextField::new(cx, url_placeholder(kind), MAX_URL).with_text(&url);
        }
        cx.notify();
    }

    fn add_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let secret = TextField::secret(cx, "Paste an API key");
        secret.focus.focus(window, cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.keys.push(KeyRow {
                existing: None,
                secret,
                removed: false,
            });
        }
        cx.notify();
    }

    fn toggle_key(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(key) = self.editor.as_mut().and_then(|e| e.keys.get_mut(index)) {
            key.removed = !key.removed;
            key.secret.clear();
        }
        cx.notify();
    }

    pub fn save_editor(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() {
            if let Some(editor) = self.editor.as_mut() {
                editor.error = Some(STOP_TO_SAVE.into());
            }
            return cx.notify();
        }
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let edit = Edit::SaveGroup {
            group: editor.target.clone(),
            draft: editor.draft(),
        };
        let revision = editor.revision;
        let request = self.send_edit(edit, revision, cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.request = Some(request);
            editor.error = None;
        }
    }

    pub fn open_confirm(
        &mut self,
        group: &ProviderGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let typed = TextField::new(cx, group.name.clone(), MAX_NAME + 32);
        typed.focus.focus(window, cx);
        self.confirm = Some(Confirm {
            command: None,
            title: format!("Delete {}?", group.name),
            detail: String::new(),
            label_edit: false,
            group: group.id.clone(),
            name: group.name.clone(),
            keys: group.keys.len(),
            typed,
            revision: self.state.revision,
            error: None,
            request: None,
        });
        self.editor = None;
        cx.notify();
    }

    pub fn open_action(
        &mut self,
        title: String,
        detail: String,
        expected: String,
        command: crate::worker::Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label_edit =
            matches!(&command,crate::worker::Command::AccountAction {action,..} if action=="label");
        let typed = TextField::new(
            cx,
            if label_edit {
                "New account label".into()
            } else {
                expected.clone()
            },
            256,
        );
        let confirm = Confirm {
            command: Some(command),
            title,
            detail,
            label_edit,
            group: String::new(),
            name: expected,
            keys: 0,
            typed,
            revision: self.state.revision,
            error: None,
            request: None,
        };
        if confirm.needs_input() {
            confirm.typed.focus.focus(window, cx)
        } else {
            self.focus.focus(window, cx)
        }
        self.confirm = Some(confirm);
        cx.notify();
    }

    pub fn confirm_delete(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.confirm.as_ref() else {
            return;
        };
        if let Some(mut command) = confirm.command.clone() {
            if self.state.busy
                || (confirm.needs_input()
                    && !confirm.label_edit
                    && confirm.typed.text().trim() != confirm.name)
            {
                return;
            }
            if confirm.label_edit
                && let crate::worker::Command::AccountAction { value, .. } = &mut command
            {
                *value = confirm.typed.text().trim().to_string();
            }
            self.confirm = None;
            self.send(command, cx);
            return;
        }
        if confirm.typed.text().trim() != confirm.name || !self.can_edit() {
            return;
        }
        let edit = Edit::Delete {
            group: confirm.group.clone(),
            confirm: confirm.typed.text().to_string(),
        };
        let revision = confirm.revision;
        let request = self.send_edit(edit, revision, cx);
        if let Some(confirm) = self.confirm.as_mut() {
            confirm.request = Some(request);
        }
    }

    pub fn settle_edits(&mut self) {
        let Some(edited) = self.state.edited.clone() else {
            return;
        };
        let mine = |request: Option<u64>| request == Some(edited.request);
        if self.editor.as_ref().is_some_and(|e| mine(e.request)) {
            match edited.result {
                Ok(()) => self.editor = None,
                Err(ref error) => {
                    if let Some(editor) = self.editor.as_mut() {
                        editor.error = Some(error.clone());
                        editor.request = None;
                    }
                }
            }
        }
        if self.confirm.as_ref().is_some_and(|c| mine(c.request)) {
            match edited.result {
                Ok(()) => self.confirm = None,
                Err(ref error) => {
                    if let Some(confirm) = self.confirm.as_mut() {
                        confirm.error = Some(error.clone());
                        confirm.request = None;
                    }
                }
            }
        }
        if mine(self.models.request) {
            self.models.settled(&edited.result, &self.state);
        }
    }

    pub fn editor_view(&self, window: &Window, cx: &Context<Self>) -> Div {
        let Some(editor) = self.editor.as_ref() else {
            return div();
        };
        let adding = editor.target.is_none();
        let can_save = self.can_edit() && editor.request.is_none();
        panel()
            .child(
                row()
                    .p(px(18.))
                    .child(bold(editor.title.clone(), 16., INK).flex_1().truncate())
                    .child(button(
                        "editor-cancel",
                        "Cancel",
                        "",
                        true,
                        |v, window, cx| v.close_forms(window, cx),
                        cx,
                    )),
            )
            .when(self.state.running, |d| {
                d.child(section().child(notice(STOP_TO_SAVE, Tone::Warn)))
            })
            .child(
                section()
                    .child(bold("Type", 12., MUTED))
                    .child(if adding {
                        row()
                            .gap(px(6.))
                            .child(segment(
                                "kind-openai",
                                Kind::OpenAiCompatible.title(),
                                editor.kind == Kind::OpenAiCompatible,
                                |v, _, cx| v.set_kind(Kind::OpenAiCompatible, cx),
                                cx,
                            ))
                            .child(segment(
                                "kind-claude",
                                Kind::Claude.title(),
                                editor.kind == Kind::Claude,
                                |v, _, cx| v.set_kind(Kind::Claude, cx),
                                cx,
                            ))
                    } else {
                        row().child(label(editor.kind.title(), 13., INK))
                    })
                    .child(bold("Name", 12., MUTED))
                    .child(editor.name.render(FieldId::Name, window, cx))
                    .child(bold("Base URL", 12., MUTED))
                    .child(editor.url.render(FieldId::Url, window, cx))
                    .child(label(
                        if adding {
                            "Use https://. Plain http:// works only for 127.0.0.1, ::1 or localhost. No user name, password or ?query."
                        } else {
                            "Changing the domain removes custom headers and needs every key entered again."
                        },
                        12.,
                        MUTED,
                    )),
            )
            .child(
                section()
                    .child(bold("API keys", 12., MUTED))
                    .children(editor.keys.iter().enumerate().map(|(index, key)| {
                        let title = match &key.existing {
                            Some((_, masked)) => format!("Key {} {masked}", index + 1),
                            None => format!("New key {}", index + 1),
                        };
                        row()
                            .child(
                                label(title, 12., if key.removed { MUTED } else { INK })
                                    .w(px(120.))
                                    .flex_shrink_0()
                                    .truncate(),
                            )
                            .child(if key.removed {
                                div()
                                    .flex_1()
                                    .child(label("Removed when you save", 12., MUTED))
                            } else {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(key.secret.render(FieldId::Key(index), window, cx))
                            })
                            .child(button(
                                ("key-toggle", index),
                                if key.removed { "Undo" } else { "Remove" },
                                "",
                                true,
                                move |v, _, cx| v.toggle_key(index, cx),
                                cx,
                            ))
                    }))
                    .child(
                        row()
                            .child(button(
                                "key-add",
                                "Add key",
                                "plus",
                                true,
                                |v, window, cx| v.add_key(window, cx),
                                cx,
                            ))
                            .child(label(
                                "Keys are write-only. Relay never shows a saved key.",
                                12.,
                                MUTED,
                            )),
                    ),
            )
            .child(
                section()
                    .child(
                        row()
                            .when_some(editor.error.clone(), |d, error| {
                                d.child(label(error, 13., RED).flex_1())
                            })
                            .when(editor.error.is_none(), |d| d.child(div().flex_1()))
                            .child(button(
                                "editor-cancel-bottom",
                                "Cancel",
                                "",
                                true,
                                |v, window, cx| v.close_forms(window, cx),
                                cx,
                            ))
                            .child(filled(
                                "editor-save",
                                if adding { "Add provider" } else { "Save" },
                                VIOLET,
                                can_save,
                                |v, _, cx| v.save_editor(cx),
                                cx,
                            )),
                    )
                    .child(label(
                        "Enter saves. Escape cancels. Tab moves between fields.",
                        12.,
                        MUTED,
                    )),
            )
    }

    pub fn confirm_view(&self, window: &Window, cx: &Context<Self>) -> Div {
        let Some(confirm) = self.confirm.as_ref() else {
            return div();
        };
        let matches = !confirm.needs_input()
            || confirm.label_edit
            || confirm.typed.text().trim() == confirm.name;
        let title = match confirm.command {
            Some(crate::Command::ClearLocal { .. }) => "Clear local cooldown",
            Some(_) => "Confirm",
            None => "Delete provider",
        };
        let detail = if confirm.command.is_some() {
            confirm.detail.clone()
        } else {
            let keys = if confirm.keys == 1 {
                "key".into()
            } else {
                format!("{} keys", confirm.keys)
            };
            format!(
                "This removes the provider and its {keys}. Relay cannot restore deleted keys. Use the switch to pause it."
            )
        };
        let prompt = if confirm.label_edit {
            "Enter a new label.".into()
        } else {
            format!("Type {} to confirm.", confirm.name)
        };
        panel()
            .child(
                stack()
                    .p(px(18.))
                    .gap(px(8.))
                    .child(bold(confirm.title.clone(), 16., INK))
                    .child(label(detail, 13., MUTED)),
            )
            .when(self.state.running && confirm.command.is_none(), |d| {
                d.child(section().child(notice(STOP_TO_SAVE, Tone::Warn)))
            })
            .child(
                section()
                    .when(confirm.needs_input(), |d| {
                        d.child(label(prompt, 12., MUTED))
                            .child(confirm.typed.render(FieldId::Confirm, window, cx))
                    })
                    .child(
                        row()
                            .when_some(confirm.error.clone(), |d, error| {
                                d.child(label(error, 13., RED).flex_1())
                            })
                            .when(confirm.error.is_none(), |d| d.child(div().flex_1()))
                            .child(button(
                                "confirm-cancel",
                                "Cancel",
                                "",
                                true,
                                |v, window, cx| v.close_forms(window, cx),
                                cx,
                            ))
                            .child(filled(
                                "confirm-delete",
                                title,
                                if confirm.needs_input() && !confirm.label_edit {
                                    RED
                                } else {
                                    VIOLET
                                },
                                matches
                                    && (if confirm.command.is_some() {
                                        !self.state.busy
                                    } else {
                                        self.can_edit()
                                    })
                                    && confirm.request.is_none(),
                                |v, _, cx| v.confirm_delete(cx),
                                cx,
                            )),
                    ),
            )
    }
}
