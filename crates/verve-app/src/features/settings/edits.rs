//! Shared change filtering for settings drafts. Each section owns its subscriptions.

use gpui::{Context, Entity, EventEmitter, Subscription};
use gpui_material::{NumberInputEvent, NumberInputState, TextFieldEvent};

use super::SettingsView;

pub(super) struct DraftStatus {
    pub(super) dirty: bool,
    pub(super) saving: bool,
}

pub(super) fn on_text_change<T: EventEmitter<TextFieldEvent> + 'static>(
    cx: &mut Context<SettingsView>,
    field: &Entity<T>,
    update: fn(&mut SettingsView),
) -> Subscription {
    cx.subscribe(field, move |view, _, event: &TextFieldEvent, cx| {
        if matches!(event, TextFieldEvent::Change) {
            update(view);
            cx.notify();
        }
    })
}

pub(super) fn on_number_change(
    cx: &mut Context<SettingsView>,
    field: &Entity<NumberInputState>,
    update: fn(&mut SettingsView),
) -> Subscription {
    cx.subscribe(field, move |view, _, event: &NumberInputEvent, cx| {
        if matches!(event, NumberInputEvent::Change(_)) {
            update(view);
            cx.notify();
        }
    })
}
