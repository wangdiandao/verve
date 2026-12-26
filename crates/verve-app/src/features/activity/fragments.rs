//! Shared fragments are edited locally until core has checked every affected profile.
use super::{ActivityView, CommandDispatcher, ShellHandle, UiStore, symbol_icon};
use crate::shell::SideSheetSpec;
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_material::{
    Button, Chip, ControlSize, IconButton, Text, TextAreaState, TextField, TextFieldState,
};
use gpui_material_symbols::Symbol;
use rust_i18n::t;
use verve_core::{
    FragmentPreview,
    config::{
        QuickRule,
        rule_library::{FragmentRef, RuleFragment, RuleLibrary},
    },
    generate_profile_id,
};
use verve_ui_kit::{SegmentedGroup, SegmentedRow, SheetBody, SheetFooter};

struct Editor {
    id: Option<String>,
    name: Entity<TextFieldState>,
    rules: Entity<TextAreaState>,
    linked: Vec<String>,
}
struct Fragments {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    initial: RuleLibrary,
    draft: RuleLibrary,
    profiles: Vec<(String, String)>,
    profile: String,
    editor: Option<Editor>,
    preview: Option<FragmentPreview>,
    busy: bool,
}

impl ActivityView {
    /// Open an isolated draft of the shared rule library.
    pub fn open_fragments(&self, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = &self.store.read(cx).settings().syncable;
        let profiles: Vec<_> = cfg
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        let profile = cfg
            .active_profile_id
            .clone()
            .or_else(|| profiles.first().map(|p| p.0.clone()))
            .unwrap_or_default();
        let initial = cfg.rule_library.clone();
        let sheet = cx.new(|_| Fragments {
            store: self.store.clone(),
            commands: self.commands.clone(),
            shell: self.shell.clone(),
            draft: initial.clone(),
            initial,
            profiles,
            profile,
            editor: None,
            preview: None,
            busy: false,
        });
        self.shell.open_sheet(
            SideSheetSpec::new(
                t!("activity.rules.fragment_title").into_owned(),
                sheet.into(),
            )
            .width(px(500.)),
            window,
            cx,
        );
    }
}

fn set_links(lib: &mut RuleLibrary, id: &str, linked: &[String]) {
    lib.profiles.retain(|profile, refs| {
        if !linked.contains(profile) {
            refs.retain(|r| r.id != id);
        }
        !refs.is_empty()
    });
    for profile in linked {
        let refs = lib.profiles.entry(profile.clone()).or_default();
        if !refs.iter().any(|r| r.id == id) {
            refs.push(FragmentRef {
                id: id.into(),
                enabled: true,
            });
        }
    }
}

fn parse_rules(raw: &str) -> Result<Vec<String>, usize> {
    raw.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(i, line)| QuickRule::normalize(line.trim()).map_err(|_| i + 1))
        .collect()
}

#[derive(Clone, Copy)]
enum Action {
    Edit,
    Link,
    Unlink,
    Toggle,
    Up,
    Down,
}

impl Fragments {
    fn edit(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let fragment = id.as_ref().and_then(|k| self.draft.fragments.get(k));
        let linked = match &id {
            Some(k) => self
                .draft
                .profiles
                .iter()
                .filter(|(_, refs)| refs.iter().any(|r| &r.id == k))
                .map(|(key, _)| key.clone())
                .collect(),
            None => self
                .profiles
                .iter()
                .filter(|p| p.0 == self.profile)
                .map(|p| p.0.clone())
                .collect(),
        };
        self.editor = Some(Editor {
            id,
            linked,
            name: cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(fragment.map(|f| f.name.clone()).unwrap_or_default())
            }),
            rules: cx.new(|cx| {
                TextAreaState::new(window, cx)
                    .auto_grow(3, 9)
                    .default_value(fragment.map(|f| f.rules.join("\n")).unwrap_or_default())
            }),
        });
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(e) = &self.editor else { return };
        let name = e.name.read(cx).value().trim().to_owned();
        let rules = match parse_rules(&e.rules.read(cx).value()) {
            Ok(r) => r,
            Err(i) => {
                self.commands
                    .notify_error(t!("activity.rules.fragment_invalid", line = i).into_owned());
                return;
            }
        };
        if name.is_empty() || rules.is_empty() {
            self.commands
                .notify_error(t!("activity.rules.fragment_required").into_owned());
            return;
        }
        if self
            .draft
            .fragments
            .iter()
            .any(|(id, f)| Some(id) != e.id.as_ref() && f.name == name)
        {
            self.commands
                .notify_error(t!("activity.rules.fragment_duplicate").into_owned());
            return;
        }
        let id = e.id.clone().unwrap_or_else(|| {
            generate_profile_id(
                &name,
                &self
                    .draft
                    .fragments
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            )
        });
        set_links(&mut self.draft, &id, &e.linked);
        self.draft
            .fragments
            .insert(id, RuleFragment { name, rules });
        self.editor = None;
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.store.read(cx).settings().syncable.rule_library != self.initial {
            self.commands
                .notify_error(t!("activity.rules.fragment_stale").into_owned());
            return;
        }
        self.busy = true;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        let preview = self.preview.take();
        let draft = self.draft.clone();
        cx.notify();
        window
            .spawn(cx, async move |cx| {
                let result = match preview {
                    Some(p) => commands.apply_rule_library(p).await.map(|_| None),
                    None => commands.preview_rule_library(draft).await.map(Some),
                };
                let _ = cx.update(|window, cx| {
                    weak.update(cx, |this, cx| {
                        this.busy = false;
                        match result {
                            Ok(Some(p)) => this.preview = Some(p),
                            Ok(None) => {
                                this.shell.close_sheet(window, cx);
                            }
                            Err(e) => commands.notify_core_error(&e),
                        }
                        cx.notify();
                    })
                });
            })
            .detach();
    }

    fn act(&mut self, id: &str, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.draft.fragments.contains_key(id) {
            return;
        }
        if matches!(action, Action::Edit) {
            return self.edit(Some(id.to_owned()), window, cx);
        }
        if self.profile.is_empty() {
            return;
        }
        let refs = self.draft.profiles.entry(self.profile.clone()).or_default();
        let pos = refs.iter().position(|r| r.id == id);
        match (action, pos) {
            (Action::Link, None) => refs.push(FragmentRef {
                id: id.into(),
                enabled: true,
            }),
            (Action::Unlink, Some(i)) => {
                refs.remove(i);
            }
            (Action::Up, Some(i)) if i > 0 => refs.swap(i, i - 1),
            (Action::Down, Some(i)) if i + 1 < refs.len() => refs.swap(i, i + 1),
            (Action::Toggle, Some(i)) => refs[i].enabled = !refs[i].enabled,
            _ => {}
        }
        if refs.is_empty() {
            self.draft.profiles.remove(&self.profile);
        }
        cx.notify();
    }

    fn chooser(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut row = div().flex().flex_wrap().gap(px(6.));
        for (i, (key, name)) in self.profiles.iter().enumerate() {
            let selected = self
                .editor
                .as_ref()
                .map_or(key == &self.profile, |e| e.linked.contains(key));
            let key = key.clone();
            let weak = cx.weak_entity();
            row = row.child(
                Chip::filter(format!("fragment-profile-{i}"), name.clone())
                    .tonal(true)
                    .selected(selected)
                    .disabled(self.busy)
                    .on_change(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(e) = &mut this.editor {
                                if selected {
                                    e.linked.retain(|s| s != &key);
                                } else {
                                    e.linked.push(key.clone());
                                }
                            } else {
                                this.profile = key.clone();
                            }
                            cx.notify();
                        });
                    }),
            );
        }
        row
    }

    fn list(&self, cx: &Context<Self>) -> SheetBody {
        let weak = cx.weak_entity();
        let mut body = SheetBody::new().child(self.chooser(cx)).child(
            Button::tonal(
                "fragment-new",
                t!("activity.rules.fragment_new").into_owned(),
            )
            .disabled(self.busy)
            .on_activate(move |w, cx| {
                let _ = weak.update(cx, |this, cx| this.edit(None, w, cx));
            }),
        );
        let refs = self
            .draft
            .profiles
            .get(&self.profile)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut group = SegmentedGroup::new();
        let linked = refs.iter().map(|r| (&r.id, Some(r.enabled)));
        let other = self
            .draft
            .fragments
            .keys()
            .filter(|k| !refs.iter().any(|r| &r.id == *k))
            .map(|k| (k, None));
        for (i, (id, enabled)) in linked.chain(other).enumerate() {
            let Some(f) = self.draft.fragments.get(id) else {
                continue;
            };
            let mut row = div().w_full().flex().items_center().child(
                div().flex_1().min_w_0().child(
                    Text::body_medium(f.name.clone())
                        .emphasized(enabled == Some(true))
                        .wrap(),
                ),
            );
            let mut actions = vec![(
                Action::Edit,
                Symbol::EDIT,
                t!("activity.rules.fragment_edit", name = f.name.as_str()),
                false,
            )];
            if let Some(active) = enabled {
                actions.extend([
                    (
                        Action::Up,
                        Symbol::ARROW_UPWARD,
                        t!("activity.rules.quick_rule_up"),
                        i == 0,
                    ),
                    (
                        Action::Down,
                        Symbol::ARROW_DOWNWARD,
                        t!("activity.rules.quick_rule_down"),
                        i + 1 == refs.len(),
                    ),
                    if active {
                        (
                            Action::Toggle,
                            Symbol::PAUSE,
                            t!("activity.rules.quick_rule_disable"),
                            false,
                        )
                    } else {
                        (
                            Action::Toggle,
                            Symbol::PLAY_ARROW,
                            t!("activity.rules.quick_rule_enable"),
                            false,
                        )
                    },
                    (
                        Action::Unlink,
                        Symbol::LINK_OFF,
                        t!("activity.rules.fragment_unlink"),
                        false,
                    ),
                ]);
            } else if !self.profile.is_empty() {
                actions.push((
                    Action::Link,
                    Symbol::ADD,
                    t!("activity.rules.fragment_profiles"),
                    false,
                ));
            }
            for (j, (action, icon, label, disabled)) in actions.into_iter().enumerate() {
                let weak = cx.weak_entity();
                let key = id.clone();
                row = row.child(
                    IconButton::new(
                        format!("fragment-{i}-{j}"),
                        label.into_owned(),
                        symbol_icon(icon),
                    )
                    .size(ControlSize::Small)
                    .disabled(self.busy || disabled)
                    .on_activate(move |w, cx| {
                        let _ = weak.update(cx, |this, cx| this.act(&key, action, w, cx));
                    }),
                );
            }
            group = group.row(
                SegmentedRow::new()
                    .padding_x(px(12.))
                    .padding_y(px(8.))
                    .child(row),
            );
        }
        if !self.draft.fragments.is_empty() {
            body = body.child(group);
        }
        body
    }
}

impl Render for Fragments {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = SheetBody::new();
        let mut footer = SheetFooter::new();
        let weak = cx.weak_entity();
        if let Some(e) = &self.editor {
            body = body
                .child(TextField::filled(
                    "fragment-name",
                    t!("activity.rules.fragment_name").into_owned(),
                    &e.name,
                ))
                .child(TextField::multiline(
                    "fragment-rules",
                    t!("activity.rules.fragment_rules").into_owned(),
                    &e.rules,
                ));
            if !self.profiles.is_empty() {
                body = body
                    .child(Text::title_small(
                        t!("activity.rules.fragment_profiles").into_owned(),
                    ))
                    .child(self.chooser(cx));
            }
            if let Some(id) = e.id.clone() {
                let delete = cx.weak_entity();
                footer = footer.child(
                    Button::tonal("fragment-delete", t!("common.delete").into_owned()).on_activate(
                        move |_, cx| {
                            let _ = delete.update(cx, |this, cx| {
                                set_links(&mut this.draft, &id, &[]);
                                this.draft.fragments.remove(&id);
                                this.editor = None;
                                cx.notify();
                            });
                        },
                    ),
                );
            }
            let cancel = cx.weak_entity();
            footer = footer
                .child(
                    Button::tonal("fragment-cancel", t!("common.cancel").into_owned()).on_activate(
                        move |_, cx| {
                            let _ = cancel.update(cx, |this, cx| {
                                this.editor = None;
                                cx.notify();
                            });
                        },
                    ),
                )
                .child(
                    Button::tonal("fragment-save", t!("common.save").into_owned()).on_activate(
                        move |_, cx| {
                            let _ = weak.update(cx, |this, cx| this.save(cx));
                        },
                    ),
                );
        } else {
            let label = if let Some(p) = &self.preview {
                body = body.child(Text::title_medium(
                    t!("activity.rules.fragment_affected").into_owned(),
                ));
                for (id, f) in &self.initial.fragments {
                    if !self.draft.fragments.contains_key(id) {
                        body = body.child(
                            Text::body_medium(format!(
                                "{} · {}",
                                t!("activity.rules.fragment_removed"),
                                f.name
                            ))
                            .wrap(),
                        );
                    }
                }
                if p.affected().next().is_none() {
                    body = body.child(Text::body_medium(
                        t!("activity.rules.fragment_unchanged").into_owned(),
                    ));
                }
                for id in p.affected() {
                    let name = self
                        .profiles
                        .iter()
                        .find(|(key, _)| key == id)
                        .map_or(id, |p| p.1.as_str());
                    body = body.child(Text::body_large(name.to_owned()).wrap());
                }
                let back = cx.weak_entity();
                footer = footer.child(
                    Button::tonal(
                        "fragment-back",
                        t!("activity.rules.fragment_back").into_owned(),
                    )
                    .on_activate(move |_, cx| {
                        let _ = back.update(cx, |this, cx| {
                            this.preview = None;
                            cx.notify();
                        });
                    }),
                );
                t!("common.apply")
            } else {
                body = self.list(cx);
                t!("activity.rules.fragment_preview")
            };
            footer = footer.child(
                Button::tonal("fragment-submit", label.into_owned())
                    .disabled(self.busy || self.draft == self.initial)
                    .loading(self.busy)
                    .on_activate(move |w, cx| {
                        let _ = weak.update(cx, |this, cx| this.submit(w, cx));
                    }),
            );
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("fragment-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relinking_preserves_priority_and_paused_state() {
        let mut lib = RuleLibrary::default();
        set_links(&mut lib, "x", &["home".into(), "old".into()]);
        set_links(&mut lib, "y", &["home".into(), "work".into()]);
        lib.profiles.get_mut("home").unwrap()[0].enabled = false;
        set_links(&mut lib, "x", &["home".into(), "work".into()]);
        assert!(!lib.profiles.contains_key("old"));
        assert_eq!(
            lib.profiles["home"][0],
            FragmentRef {
                id: "x".into(),
                enabled: false
            }
        );
        assert_eq!(lib.profiles["work"][1].id, "x");
        set_links(&mut lib, "x", &[]);
        assert!(
            lib.profiles
                .values()
                .all(|refs| refs.len() == 1 && refs[0].id == "y")
        );
    }
    #[test]
    fn invalid_rule_reports_source_line() {
        assert_eq!(
            parse_rules(" DOMAIN,a.test,DIRECT \r\n\nMATCH,DIRECT"),
            Err(3)
        );
    }
}
