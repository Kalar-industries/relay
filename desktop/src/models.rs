use gpui::{prelude::*, *};

use crate::Relay;
use crate::field::{FieldId, TextField};
use crate::ui::{
    INK, LINE, MUTED, RED, Tone, VIOLET, bold, button, chip, filled, glyph, label, paint, panel,
    row, section, segment, settings_link, stack,
};
use crate::worker::{Alias, Edit, Provider, STOP_TO_SAVE, Snapshot};

const MAX_MODEL: usize = 256;

#[derive(Clone, PartialEq)]
pub enum Scope {
    OAuth(Provider),
    Group(String),
}

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Pane {
    #[default]
    Clients,
    Switches,
    Advanced,
}

pub struct ModelsDraft {
    pub pane: Pane,
    scope: Scope,
    scope_name: String,
    aliases: Vec<Alias>,
    excluded: Vec<String>,
    revision: u64,
    dirty: bool,
    error: Option<String>,
    pub request: Option<u64>,
    pub name: TextField,
    pub alias: TextField,
    pub exclude: TextField,
}

impl ModelsDraft {
    pub fn new(cx: &mut App) -> ModelsDraft {
        ModelsDraft {
            pane: Pane::Clients,
            scope: Scope::OAuth(Provider::Claude),
            scope_name: String::new(),
            aliases: Vec::new(),
            excluded: Vec::new(),
            revision: 0,
            dirty: false,
            error: None,
            request: None,
            name: TextField::new(cx, "Model name, for example claude-sonnet-4-5", MAX_MODEL),
            alias: TextField::new(cx, "Alias clients use", MAX_MODEL),
            exclude: TextField::new(cx, "Model or prefix*, for example gpt-5-mini", MAX_MODEL),
        }
    }

    fn load(&mut self, state: &Snapshot) {
        let (aliases, excluded) = match &self.scope {
            Scope::OAuth(provider) => state
                .oauth_models
                .iter()
                .find(|m| m.provider == *provider)
                .map(|m| (m.aliases.clone(), m.excluded.clone()))
                .unwrap_or_default(),
            Scope::Group(id) => match state.providers.iter().find(|g| &g.id == id) {
                Some(group) => (group.models.clone(), Vec::new()),
                None => {
                    if let Some(g) = state.providers.iter().find(|g| g.name == self.scope_name) {
                        self.scope = Scope::Group(g.id.clone());
                        return self.load(state);
                    }
                    self.scope = Scope::OAuth(Provider::Claude);
                    return self.load(state);
                }
            },
        };
        self.aliases = aliases;
        self.excluded = excluded;
        self.revision = state.revision;
        self.dirty = false;
    }

    pub fn sync(&mut self, state: &Snapshot) {
        if !self.dirty && self.request.is_none() {
            self.load(state);
        }
    }

    pub fn settled(&mut self, result: &Result<(), String>, state: &Snapshot) {
        self.request = None;
        match result {
            Ok(()) => {
                self.error = None;
                self.load(state);
            }
            Err(error) => self.error = Some(error.clone()),
        }
    }

    fn alias_required(&self) -> bool {
        matches!(self.scope, Scope::OAuth(_))
    }
}

fn scope_title(scope: &Scope, state: &Snapshot) -> String {
    match scope {
        Scope::OAuth(Provider::Claude) => "Claude sign-in".into(),
        Scope::OAuth(Provider::Codex) => "Codex sign-in".into(),
        Scope::Group(id) => state
            .providers
            .iter()
            .find(|g| &g.id == id)
            .map_or_else(|| "Provider".into(), |g| g.name.clone()),
    }
}

impl Relay {
    fn select_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.models.dirty {
            self.models.error = Some("Save or revert your edits before changing providers.".into());
            return cx.notify();
        }
        self.models.scope_name = scope_title(&scope, &self.state);
        self.models.scope = scope;
        self.models.error = None;
        self.models.load(&self.state);
        cx.notify();
    }

    pub fn add_alias(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = &mut self.models;
        let name = draft.name.text().trim().to_string();
        let alias = draft.alias.text().trim().to_string();
        let exposed = if alias.is_empty() { &name } else { &alias };
        draft.error = if name.is_empty() {
            Some("Enter the model name first".into())
        } else if alias.is_empty() && draft.alias_required() {
            Some("Sign-in aliases need an alias name".into())
        } else if draft.aliases.iter().any(|a| {
            let listed = if a.alias.is_empty() {
                &a.name
            } else {
                &a.alias
            };
            listed.eq_ignore_ascii_case(exposed)
        }) {
            Some(format!("Alias {exposed} is already listed"))
        } else {
            draft.aliases.push(Alias { name, alias });
            draft.name.clear();
            draft.alias.clear();
            draft.dirty = true;
            None
        };
        draft.name.focus.focus(window, cx);
        cx.notify();
    }

    pub fn add_excluded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = &mut self.models;
        let pattern = draft.exclude.text().trim().to_string();
        draft.error = if pattern.is_empty() || pattern.contains(char::is_whitespace) {
            Some("Enter one model name without spaces".into())
        } else if draft
            .excluded
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&pattern))
        {
            Some(format!("{pattern} is already excluded"))
        } else {
            draft.excluded.push(pattern);
            draft.exclude.clear();
            draft.dirty = true;
            None
        };
        draft.exclude.focus.focus(window, cx);
        cx.notify();
    }

    fn edit_alias(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let draft = &mut self.models;
        if index < draft.aliases.len() {
            let alias = draft.aliases.remove(index);
            draft.name.clear();
            draft.name.insert(&alias.name);
            draft.alias.clear();
            draft.alias.insert(&alias.alias);
            draft.dirty = true;
            draft.alias.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn save_models(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() {
            self.models.error = Some(STOP_TO_SAVE.into());
            return cx.notify();
        }
        let draft = &self.models;
        let edit = match &draft.scope {
            Scope::OAuth(provider) => Edit::OAuthModels {
                provider: *provider,
                aliases: draft.aliases.clone(),
                excluded: draft.excluded.clone(),
            },
            Scope::Group(id) => Edit::GroupModels {
                group: id.clone(),
                models: draft.aliases.clone(),
            },
        };
        let revision = draft.revision;
        let request = self.send_edit(edit, revision, cx);
        self.models.request = Some(request);
        self.models.error = None;
    }

    fn live_models(&self, window: &Window, cx: &Context<Self>) -> Div {
        let search = self.search.text().to_lowercase();
        let ids: Vec<&String> = self
            .state
            .models
            .iter()
            .filter(|id| id.to_lowercase().contains(&search))
            .collect();
        let empty = if !self.state.running {
            "Start the proxy in Settings to load model IDs."
        } else if self.state.models.is_empty() {
            "Link an account to load available models."
        } else {
            "No matching models."
        };
        panel()
            .child(
                label(
                    "Copy a model ID into your client. Filter by name to find it.",
                    13.,
                    MUTED,
                )
                .px(px(18.))
                .pt(px(14.)),
            )
            .child(
                row()
                    .p(px(14.))
                    .px(px(18.))
                    .child(glyph("search", MUTED))
                    .child(
                        div()
                            .flex_1()
                            .child(self.search.render(FieldId::Search, window, cx)),
                    )
                    .child(label(format!("{} live", ids.len()), 13., MUTED)),
            )
            .when(ids.is_empty(), |d| {
                d.child(label(empty, 14., MUTED).px(px(18.)).pb(px(16.)))
            })
            .children(ids.into_iter().enumerate().map(|(i, id)| {
                let value = id.clone();
                row()
                    .border_t_1()
                    .border_color(paint(LINE))
                    .px(px(18.))
                    .py(px(8.))
                    .child(label(id.clone(), 14., INK).flex_1().truncate())
                    .child(button(
                        ("copy", i),
                        "Copy ID",
                        "copy",
                        !self.state.demo,
                        move |v, _, cx| v.copy(&value, cx),
                        cx,
                    ))
            }))
    }

    fn model_switches(&self, cx: &Context<Self>) -> Div {
        let scope = &self.models.scope;
        let (mut names, disabled, exclusions) = match scope {
            Scope::OAuth(provider) => self
                .state
                .oauth_models
                .iter()
                .find(|m| m.provider == *provider)
                .map(|m| {
                    let names = m
                        .aliases
                        .iter()
                        .map(|a| a.name.clone())
                        .chain(m.excluded.iter().filter(|s| !s.contains('*')).cloned())
                        .chain(
                            self.state
                                .known_models
                                .get(provider.name())
                                .into_iter()
                                .flatten()
                                .cloned(),
                        )
                        .collect::<Vec<_>>();
                    (names, m.disabled_models.clone(), m.excluded.clone())
                })
                .unwrap_or_default(),
            Scope::Group(id) => self
                .state
                .providers
                .iter()
                .find(|g| &g.id == id)
                .map(|g| {
                    (
                        g.models
                            .iter()
                            .map(|m| m.name.clone())
                            .chain(
                                self.state
                                    .known_models
                                    .get(&format!("api:{}", g.name))
                                    .into_iter()
                                    .flatten()
                                    .cloned(),
                            )
                            .collect(),
                        g.disabled_models.clone(),
                        g.excluded_models.clone(),
                    )
                })
                .unwrap_or_default(),
        };
        names.extend(disabled.clone());
        names.sort();
        names.dedup();
        section()
            .child(bold("Model switches", 14., INK))
            .child(label(
                "Turn a model off to hide it and its aliases. Turn it on to restore them.",
                12.,
                MUTED,
            ))
            .when(names.is_empty(), |d| {
                d.child(label(
                    "Start once to load models, or add a model in Aliases and exclusions.",
                    12.,
                    MUTED,
                ))
            })
            .children(names.into_iter().enumerate().map(|(i, name)| {
                let enabled = !disabled.contains(&name);
                let scope = scope.clone();
                let model = name.clone();
                let excluded = enabled
                    && exclusions.iter().any(|p| {
                        p.strip_suffix('*')
                            .map_or(p == &name, |prefix| name.starts_with(prefix))
                    });
                row()
                    .child(label(name, 13., INK).flex_1().truncate())
                    .child(button(
                        ("model-switch", i),
                        if excluded {
                            "Off · existing rule"
                        } else if enabled {
                            "On · turn off"
                        } else {
                            "Off · turn on"
                        },
                        "",
                        self.can_edit() && !self.models.dirty && !excluded,
                        move |v, _, cx| {
                            let (group, provider) = match &scope {
                                Scope::OAuth(p) => (None, *p),
                                Scope::Group(id) => (Some(id.clone()), Provider::Claude),
                            };
                            let edit = Edit::ToggleModel {
                                key: None,
                                group,
                                provider,
                                model: model.clone(),
                                enabled: !enabled,
                            };
                            let request = v.send_edit(edit, v.state.revision, cx);
                            v.models.request = Some(request);
                        },
                        cx,
                    ))
            }))
    }

    fn alias_editor(&self, window: &Window, cx: &Context<Self>) -> Div {
        let draft = &self.models;
        let mut scopes = vec![
            Scope::OAuth(Provider::Claude),
            Scope::OAuth(Provider::Codex),
        ];
        scopes.extend(
            self.state
                .providers
                .iter()
                .map(|g| Scope::Group(g.id.clone())),
        );
        let oauth = draft.alias_required();
        let can_save = self.can_edit() && draft.dirty && draft.request.is_none();
        let group = match &draft.scope {
            Scope::Group(id) => self.state.providers.iter().find(|g| &g.id == id),
            Scope::OAuth(_) => None,
        };
        let bindings = self
            .state
            .activity
            .accounts
            .iter()
            .filter(|id| match &draft.scope {
                Scope::OAuth(p) => !id.name.is_empty() && id.provider == p.name(),
                Scope::Group(_) => group.is_some_and(|g| {
                    g.keys
                        .iter()
                        .any(|k| self.state.key_index(&k.id).as_ref() == Some(&id.auth_index))
                }),
            });
        let now = chrono::Utc::now();
        let controls = panel()
            .child(
                stack()
                    .p(px(18.))
                    .gap(px(10.))
                    .child(
                        row()
                            .child(bold(
                                if draft.pane == Pane::Switches {
                                    "Turn models on or off"
                                } else {
                                    "Aliases and exclusions"
                                },
                                16.,
                                INK,
                            ))
                            .child(div().flex_1())
                            .when(draft.dirty, |d| d.child(chip("Unsaved", Tone::Warn))),
                    )
                    .child(label(
                        "Choose a provider. Saved changes apply the next time the proxy starts.",
                        13.,
                        MUTED,
                    ))
                    .child(row().flex_wrap().gap(px(6.)).children(
                        scopes.into_iter().enumerate().map(|(i, scope)| {
                            let title = scope_title(&scope, &self.state);
                            let active = scope == draft.scope;
                            segment(
                                ("scope", i),
                                title,
                                active,
                                move |v, _, cx| v.select_scope(scope.clone(), cx),
                                cx,
                            )
                        }),
                    )),
            )
            .when(self.state.running, |d| {
                d.child(
                    section()
                        .child(
                            row()
                                .child(label(STOP_TO_SAVE, 13., MUTED).flex_1())
                                .child(settings_link("models-settings", cx)),
                        )
                        .when(
                            !self.state.activity.fresh(now)
                                || bindings.clone().any(|i| i.cooldowns.is_none()),
                            |d| d.child(label("Local cooldowns unavailable", 12., MUTED)),
                        )
                        .when(self.state.activity.fresh(now), |d| {
                            d.child(crate::routing::cooldown_list(&self.state, now, bindings))
                        }),
                )
            });
        if draft.pane == Pane::Switches {
            return controls
                .when(draft.dirty, |d| {
                    d.child(
                        label(
                            "Save or revert changes in Aliases and exclusions first.",
                            13.,
                            RED,
                        )
                        .px(px(18.)),
                    )
                })
                .when_some(draft.error.clone(), |d, e| {
                    d.child(label(e, 13., RED).px(px(18.)))
                })
                .child(self.model_switches(cx));
        }
        controls.child(
                section()
                    .child(bold("Example · claude-sonnet-4-5 → sonnet",13.,INK))
                    .child(label(
                        if oauth {
                            "New aliases keep the original model name available."
                        } else {
                            "Models this provider serves. The alias is the name clients use. Blank keeps the model name."
                        },
                        12.,
                        MUTED,
                    ))
                    .when(draft.aliases.is_empty(), |d| {
                        d.child(label("No aliases yet.", 13., MUTED))
                    })
                    .children(draft.aliases.iter().enumerate().map(|(i, a)| {
                        row()
                            .child(label(a.name.clone(), 13., INK).flex_1().min_w_0().truncate())
                            .child(label("→", 13., MUTED))
                            .child(
                                label(
                                    if a.alias.is_empty() {
                                        "same name".to_string()
                                    } else {
                                        a.alias.clone()
                                    },
                                    13.,
                                    if a.alias.is_empty() { MUTED } else { VIOLET },
                                )
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                            )
                            .child(button(
                                ("alias-edit", i),
                                "Edit",
                                "",
                                true,
                                move |v, window, cx| v.edit_alias(i, window, cx),
                                cx,
                            ))
                            .child(button(
                                ("alias-remove", i),
                                "Remove",
                                "",
                                true,
                                move |v, _, cx| {
                                    v.models.aliases.remove(i);
                                    v.models.dirty = true;
                                    cx.notify();
                                },
                                cx,
                            ))
                    }))
                    .child(
                        row()
                            .child(div().flex_1().min_w_0().child(draft.name.render(
                                FieldId::Model,
                                window,
                                cx,
                            )))
                            .child(div().flex_1().min_w_0().child(draft.alias.render(
                                FieldId::Alias,
                                window,
                                cx,
                            )))
                            .child(button(
                                "alias-add",
                                "Add",
                                "plus",
                                true,
                                |v, window, cx| v.add_alias(window, cx),
                                cx,
                            )),
                    ),
            )
            .when(oauth, |d| {
                d.child(
                    section()
                        .child(bold("Hidden models", 12., MUTED))
                        .child(label(
                            "Hide a model for this provider. Use gpt-5-* to hide every ID with that prefix.",
                            12.,
                            MUTED,
                        ))
                        .child(row().flex_wrap().gap(px(6.)).children(
                            draft.excluded.iter().enumerate().map(|(i, pattern)| {
                                button(
                                    ("excluded", i),
                                    format!("{pattern}  ×"),
                                    "",
                                    true,
                                    move |v, _, cx| {
                                        v.models.excluded.remove(i);
                                        v.models.dirty = true;
                                        cx.notify();
                                    },
                                    cx,
                                )
                            }),
                        ))
                        .child(
                            row()
                                .child(div().flex_1().min_w_0().child(draft.exclude.render(
                                    FieldId::Exclude,
                                    window,
                                    cx,
                                )))
                                .child(button(
                                    "exclude-add",
                                    "Hide",
                                    "plus",
                                    true,
                                    |v, window, cx| v.add_excluded(window, cx),
                                    cx,
                                )),
                        ),
                )
            })
            .child(
                section().child(
                    row()
                        .when_some(draft.error.clone(), |d, error| {
                            d.child(label(error, 13., RED).flex_1())
                        })
                        .when(draft.error.is_none(), |d| d.child(div().flex_1()))
                        .child(button(
                            "models-revert",
                            "Revert",
                            "",
                            draft.dirty,
                            |v, _, cx| {
                                v.models.error = None;
                                v.models.load(&v.state);
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(filled(
                            "models-save",
                            "Save models",
                            VIOLET,
                            can_save,
                            |v, _, cx| v.save_models(cx),
                            cx,
                        )),
                ),
            )
    }

    pub fn models_view(&self, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        let pane = self.models.pane;
        let tabs = row().flex_wrap().flex_shrink_0().children(
            [
                (Pane::Clients, "Copy model IDs"),
                (Pane::Switches, "Enable models"),
                (Pane::Advanced, "Aliases and exclusions"),
            ]
            .map(|(p, title)| {
                segment(
                    title,
                    title,
                    pane == p,
                    move |v, w, cx| {
                        v.models.pane = p;
                        v.focus.focus(w, cx);
                        cx.notify()
                    },
                    cx,
                )
            }),
        );
        let content = match pane {
            Pane::Clients => self.live_models(window, cx),
            _ => self.alias_editor(window, cx),
        };
        vec![tabs.into_any_element(), content.into_any_element()]
    }
}
