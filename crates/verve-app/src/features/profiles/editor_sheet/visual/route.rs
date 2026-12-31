use super::*;
use verve_core::config::chains::MAX_HOPS;

#[derive(Clone, Copy)]
pub(super) enum Change {
    Add(usize),
    Page(usize),
    Swap(usize, usize),
    Remove(usize),
}

pub(super) struct Picker {
    pub(super) selected: Vec<String>,
    page: usize,
    query: Entity<TextFieldState>,
    _watch: Subscription,
}

impl Picker {
    pub(super) fn new(hops: &str, window: &mut Window, cx: &mut Cx<'_>) -> Self {
        let query = cx.new(|cx| TextFieldState::new(window, cx));
        let watch = cx.subscribe(
            &query,
            |sheet, field, event: &gpui_material::TextFieldEvent, cx| {
                if !matches!(event, gpui_material::TextFieldEvent::Change) {
                    return;
                }
                if let Some(picker) = sheet
                    .visual
                    .as_mut()
                    .and_then(|v| v.form.as_mut())
                    .and_then(|f| f.route.as_mut())
                    && picker.query == field
                {
                    picker.page = 0;
                }
                cx.notify();
            },
        );
        Self {
            selected: hops
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            query,
            page: 0,
            _watch: watch,
        }
    }

    pub(super) fn change(
        &mut self,
        change: Change,
        doc: &Document,
        window: &mut Window,
        cx: &mut Cx<'_>,
    ) -> Result<(), Error> {
        let len = self.selected.len();
        match change {
            Change::Page(page) => self.page = page,
            Change::Add(index) if len < MAX_HOPS => {
                let name = doc.chain_sources().nth(index).ok_or(Error::Stale)?;
                if self.selected.iter().any(|v| v == name) {
                    return Err(Error::Duplicate(name.into()));
                }
                self.selected.push(name.into());
                self.query
                    .update(cx, |state, cx| state.set_value("", window, cx));
            }
            Change::Remove(i) if i < len => {
                self.selected.remove(i);
            }
            Change::Swap(i, j) if i < len && j < len => self.selected.swap(i, j),
            _ => return Err(Error::Stale),
        }
        Ok(())
    }

    pub(super) fn render(&self, doc: &Document, cx: &Cx<'_>) -> gpui::Div {
        let tokens = theme_tokens(cx);
        let len = self.selected.len();
        let mut body = div().w_full();
        for (i, name) in self.selected.iter().enumerate() {
            let role = if i == 0 {
                rust_i18n::t!("profiles.workbench.chain_entry")
            } else if i + 1 == len {
                rust_i18n::t!("profiles.workbench.chain_exit")
            } else {
                rust_i18n::t!("profiles.workbench.chain_relay")
            };
            let icon = |key: &str, title: String, symbol, change| {
                let weak = cx.weak_entity();
                IconButton::new(
                    SharedString::from(format!("hop-{key}-{i}")),
                    title,
                    symbol_icon(symbol),
                )
                .size(ControlSize::Small)
                .on_activate(move |window, cx| {
                    let _ = weak.update(cx, |sheet, cx| sheet.act(Action::Hop(change), window, cx));
                })
            };
            body = body.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .mb(px(4.))
                    .px(px(12.))
                    .py(px(3.))
                    .rounded(px(14.))
                    .bg(tokens.surface_container_low)
                    .child(
                        div()
                            .text_color(tokens.primary)
                            .child(format!("{}　{role}", i + 1)),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .child(
                        icon(
                            "up",
                            rust_i18n::t!("profiles.workbench.visual_up").into_owned(),
                            Symbol::ARROW_UPWARD,
                            Change::Swap(i, i.saturating_sub(1)),
                        )
                        .disabled(i == 0),
                    )
                    .child(
                        icon(
                            "down",
                            rust_i18n::t!("profiles.workbench.visual_down").into_owned(),
                            Symbol::ARROW_DOWNWARD,
                            Change::Swap(i, i + 1),
                        )
                        .disabled(i + 1 == len),
                    )
                    .child(icon(
                        "remove",
                        rust_i18n::t!("profiles.workbench.visual_remove").into_owned(),
                        Symbol::CLOSE,
                        Change::Remove(i),
                    )),
            );
        }
        if len >= MAX_HOPS {
            return body;
        }
        body = body.child(div().mt(px(8.)).mb(px(6.)).child(TextField::filled(
            "hop-search",
            rust_i18n::t!("profiles.workbench.chain_search").into_owned(),
            &self.query,
        )));
        let query = self.query.read(cx).value().trim().to_lowercase();
        let mut candidates = row();
        const PAGE_SIZE: usize = 16;
        let matches = doc
            .chain_sources()
            .enumerate()
            .filter(|(_, n)| {
                !self.selected.iter().any(|s| s == n) && n.to_lowercase().contains(&query)
            })
            .collect::<Vec<_>>();
        let empty = matches.is_empty();
        let last = matches.len().saturating_sub(1) / PAGE_SIZE;
        let page = self.page.min(last);
        if last > 0 {
            body = body.child(
                row()
                    .child(
                        button(
                            "hop-prev",
                            "‹",
                            Action::Hop(Change::Page(page.saturating_sub(1))),
                            false,
                            cx,
                        )
                        .disabled(page == 0),
                    )
                    .child(format!("{} / {}", page + 1, last + 1))
                    .child(
                        button(
                            "hop-next",
                            "›",
                            Action::Hop(Change::Page(page + 1)),
                            false,
                            cx,
                        )
                        .disabled(page == last),
                    ),
            );
        }
        for (index, name) in matches.into_iter().skip(page * PAGE_SIZE).take(PAGE_SIZE) {
            candidates = candidates.child(button(
                format!("hop-add-{index}"),
                format!("＋ {name}"),
                Action::Hop(Change::Add(index)),
                true,
                cx,
            ));
        }
        if empty && (len < 2 || !query.is_empty()) {
            candidates =
                candidates.child(rust_i18n::t!("profiles.workbench.chain_empty").into_owned());
        }
        body.child(candidates)
    }
}
