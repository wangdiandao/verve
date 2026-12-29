//! Single active draft for the saved rule list.

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, SharedString, Styled, Subscription,
    Window, div, px,
};
use gpui_material::{
    Button, ControlSize, IconButton, IconButtonVariant, Text, TextField, TextFieldEvent,
    TextFieldState, Tooltip, theme::ColorRole,
};
use gpui_material_symbols::Symbol;
use rust_i18n::t;
use verve_core::{QuickRuleChange, config::QuickRule};

use super::QuickRulesManageSheet;
use crate::shell::nav::symbol_icon;

pub(super) struct NoteDraft {
    pub(super) id: String,
    input: Entity<TextFieldState>,
    _events: Subscription,
}

impl QuickRulesManageSheet {
    pub(super) fn note_button(&self, entry: &QuickRule, cx: &Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let label = t!("activity.rules.quick_rule_edit_note").into_owned();
        let id = entry.id.clone();
        let key = format!("quick-rule-note-{id}");
        let button = IconButton::new(
            SharedString::from(key.clone()),
            format!("{label} {}", entry.rule),
            symbol_icon(Symbol::EDIT),
        )
        .size(ControlSize::ExtraSmall)
        .variant(IconButtonVariant::Standard)
        .disabled(self.is_busy() || self.note.is_some())
        .on_activate(move |window, cx| {
            let _ = weak.update(cx, |this, cx| this.begin_note(&id, window, cx));
        });
        Tooltip::plain(SharedString::from(format!("{key}-tip")), button, label)
    }

    fn begin_note(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() || self.note.is_some() {
            return;
        }
        let Some(initial) = self
            .entries(cx)
            .find(|entry| entry.id == id)
            .map(|entry| entry.note.clone())
        else {
            return;
        };
        let input = cx.new(|cx| {
            let mut state = TextFieldState::new(window, cx);
            state.set_value(initial, window, cx);
            state
        });
        let events = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &TextFieldEvent, window, cx| match event {
                TextFieldEvent::Change => cx.notify(),
                TextFieldEvent::PressEnter { .. } => this.save_note(window, cx),
                _ => {}
            },
        );
        input
            .read(cx)
            .presentation()
            .focus_handle()
            .focus(window, cx);
        self.note = Some(NoteDraft {
            id: id.to_owned(),
            input,
            _events: events,
        });
        cx.notify();
    }

    fn save_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.note else {
            return;
        };
        let Ok(note) = QuickRule::normalize_note(&draft.input.read(cx).value()) else {
            return;
        };
        self.change_entry(draft.id.clone(), QuickRuleChange::Note(note), window, cx);
    }

    pub(super) fn note_controls(&self, draft: &NoteDraft, cx: &Context<Self>) -> impl IntoElement {
        let invalid = QuickRule::normalize_note(&draft.input.read(cx).value()).is_err();
        let weak = cx.weak_entity();
        let cancel = Button::text("quick-note-cancel", t!("common.cancel").into_owned())
            .size(ControlSize::Small)
            .disabled(self.is_busy())
            .on_activate(move |_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.note = None;
                    cx.notify();
                });
            });
        let weak = cx.weak_entity();
        let save = Button::tonal("quick-note-save", t!("common.save").into_owned())
            .size(ControlSize::Small)
            .disabled(self.is_busy() || invalid)
            .on_activate(move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.save_note(window, cx));
            });
        let mut body = div().w_full().flex().flex_col().gap(px(8.0)).child(
            TextField::filled(
                "quick-note-input",
                t!("activity.rules.quick_rule_note").into_owned(),
                &draft.input,
            )
            .disabled(self.is_busy())
            .clearable(!self.is_busy()),
        );
        if invalid {
            body = body.child(
                Text::body_medium(t!("activity.rules.quick_rule_invalid_note").into_owned())
                    .color(ColorRole::Error),
            );
        }
        body.child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(cancel)
                .child(save),
        )
    }
}
