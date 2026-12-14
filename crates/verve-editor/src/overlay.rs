//! Editor overlay registry managing the Find & Replace bar, completion menu, and diagnostic popover.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{AnyElement, App, Entity, EntityId, Global, IntoElement as _, WeakEntity, Window};
use gpui_base::input::{
    CompletionHighlighter, DiagnosticEntry, EditorState, InputOverlayKind, Rope,
};

use crate::popovers::{CompletionMenu, DiagnosticPopover};
use crate::search::SearchPanel;

#[derive(Default)]
struct EditorOverlayRegistry {
    hosts: HashMap<EntityId, (WeakEntity<EditorState>, EditorOverlayHost)>,
}

impl Global for EditorOverlayRegistry {}

#[derive(PartialEq, Eq, Default)]
struct SearchSignature {
    open: bool,
    replace_mode: bool,
    query: String,
    anchor_offset: Option<usize>,
    activation_revision: u64,
}

#[derive(PartialEq, Eq, Default)]
struct OverlaySignature {
    open: bool,
    revision: u64,
}

struct EditorOverlayHost {
    search: Entity<SearchPanel>,
    search_signature: SearchSignature,
    completion: Entity<CompletionMenu>,
    completion_signature: OverlaySignature,
    completion_highlight: Option<Rc<CompletionHighlighter>>,
    diagnostic: Option<Entity<DiagnosticPopover>>,
    diagnostic_signature: Option<Rc<DiagnosticEntry>>,
}

#[derive(Default)]
pub(crate) struct EditorOverlays {
    pub(crate) search: Option<AnyElement>,
    pub(crate) floating: Vec<AnyElement>,
}

impl EditorOverlayHost {
    fn new(state: Entity<EditorState>, window: &mut Window, cx: &mut App) -> Self {
        Self {
            search: SearchPanel::new(state.clone(), window, cx),
            search_signature: SearchSignature::default(),
            completion: CompletionMenu::new(state, cx),
            completion_signature: OverlaySignature::default(),
            completion_highlight: None,
            diagnostic: None,
            diagnostic_signature: None,
        }
    }

    fn sync(
        &mut self,
        state: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) -> EditorOverlays {
        let (
            search_open,
            replace_mode,
            activation_revision,
            search_session,
            completion_sig,
            completion_start,
            diagnostic,
            cursor,
            highlight,
        ) = {
            let s = state.read(cx);
            let search = s.search_session();
            let completion = s.completion_menu_state();
            (
                search.open,
                search.replace_mode,
                s.search_activation_revision(),
                search.clone(),
                OverlaySignature {
                    open: completion.open,
                    revision: completion.revision(),
                },
                completion.trigger_start_offset,
                s.diagnostic_popover(),
                s.cursor(),
                s.lsp().completion_highlighter().clone(),
            )
        };

        let panel_replace_mode = self.search.read(cx).replace_mode();
        self.search
            .update(cx, |panel, _| panel.sync_session(&search_session));

        let search_signature = SearchSignature {
            open: search_open,
            replace_mode,
            query: search_session.query.clone(),
            anchor_offset: search_session.anchor_offset,
            activation_revision,
        };
        if search_signature != self.search_signature {
            let was = &self.search_signature;
            let query_echo = search_open
                && was.open
                && (was.replace_mode == search_signature.replace_mode
                    || panel_replace_mode == search_signature.replace_mode)
                && was.activation_revision == search_signature.activation_revision
                && self
                    .search
                    .read(cx)
                    .is_query_echo(&search_session.query, cx);
            self.search_signature = search_signature;
            if !query_echo {
                self.search.update(cx, |panel, cx| {
                    if search_open {
                        let selected = Rope::from(search_session.query.clone());
                        let visible = search_session.anchor_offset.map(|offset| offset..offset);
                        panel.show_with_focus(
                            &selected,
                            replace_mode,
                            visible,
                            !cfg!(test),
                            window,
                            cx,
                        );
                    } else {
                        panel.hide_with_focus(!cfg!(test), window, cx);
                    }
                });
            }
        }

        if self
            .completion_highlight
            .as_ref()
            .is_none_or(|current| !Rc::ptr_eq(current, &highlight))
        {
            self.completion_highlight = Some(highlight.clone());
            self.completion
                .update(cx, |menu, cx| menu.set_highlight(highlight, cx));
        }

        if completion_sig != self.completion_signature {
            self.completion_signature = OverlaySignature {
                open: completion_sig.open,
                revision: completion_sig.revision,
            };
            let (query, items) = {
                let menu = state.read(cx).completion_menu_state();
                (menu.query.clone(), menu.items.clone())
            };
            self.completion.update(cx, |menu, cx| {
                if completion_sig.open {
                    menu.update_query(completion_start.unwrap_or(cursor), query);
                    menu.show(cursor, items, cx);
                } else {
                    menu.hide(cx);
                }
            });
        }

        let diagnostic_changed = match (&diagnostic, &self.diagnostic_signature) {
            (Some(new), Some(old)) => !Rc::ptr_eq(new, old),
            (None, None) => false,
            _ => true,
        };
        if diagnostic_changed {
            self.diagnostic_signature = diagnostic.clone();
            self.diagnostic = diagnostic
                .as_deref()
                .map(|entry| DiagnosticPopover::new(entry, state.clone(), cx));
        }

        let search = search_open.then(|| self.search.clone().into_any_element());
        let mut floating = Vec::with_capacity(2);
        if self.completion_signature.open {
            floating.push(self.completion.clone().into_any_element());
        }
        if let Some(diagnostic_view) = self.diagnostic.as_ref() {
            floating.push(diagnostic_view.clone().into_any_element());
        }

        EditorOverlays { search, floating }
    }
}

fn install_action_handler(state: &Entity<EditorState>, cx: &mut App) {
    let id = state.entity_id();
    state.update(cx, |state, _| {
        state.set_overlay_action_handler(move |kind, action, window, cx| {
            let completion = cx
                .try_global::<EditorOverlayRegistry>()
                .and_then(|registry| registry.hosts.get(&id))
                .map(|(_, host)| host.completion.clone());
            let Some(completion) = completion else {
                return false;
            };
            match kind {
                InputOverlayKind::Completion => {
                    completion.update(cx, |menu, cx| menu.handle_action(action, window, cx))
                }
                InputOverlayKind::CodeAction => false,
            }
        });
    });
}

/// Synchronizes and materializes the active search bar and floating overlays for `state`.
pub(crate) fn render_overlays(
    state: &Entity<EditorState>,
    window: &mut Window,
    cx: &mut App,
) -> EditorOverlays {
    install_action_handler(state, cx);

    let has_overlay = {
        let s = state.read(cx);
        s.search_session().open
            || s.completion_menu_state().open
            || s.diagnostic_popover().is_some()
    };

    if !has_overlay {
        if cx.has_global::<EditorOverlayRegistry>() {
            let registry = cx.global_mut::<EditorOverlayRegistry>();
            registry.hosts.remove(&state.entity_id());
            registry
                .hosts
                .retain(|_, (owner, _)| owner.upgrade().is_some());
        }
        return EditorOverlays::default();
    }

    if !cx.has_global::<EditorOverlayRegistry>() {
        cx.set_global(EditorOverlayRegistry::default());
    }

    let id = state.entity_id();
    let mut host = cx
        .global_mut::<EditorOverlayRegistry>()
        .hosts
        .remove(&id)
        .map(|(_, host)| host)
        .unwrap_or_else(|| EditorOverlayHost::new(state.clone(), window, cx));
    let overlays = host.sync(state, window, cx);
    cx.global_mut::<EditorOverlayRegistry>()
        .hosts
        .insert(id, (state.downgrade(), host));
    overlays
}
