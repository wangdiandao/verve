//! Local profile node bindings. The kernel candidate remains in core until confirmation.
use super::{CommandDispatcher, ProfilesView, ShellHandle, SideSheetSpec, symbol_icon};
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_material::{
    Button, Chip, ControlSize, IconButton, Text, TextField, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use rust_i18n::t;
use verve_core::{
    CompositionPreview,
    compiler::composition::NodeInventory,
    config::composition::{NodeSelection, NodeSource},
};
use verve_ui_kit::{SegmentedGroup, SegmentedRow, SheetBody, SheetFooter};

const PAGE: usize = 32;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Node,
    Provider,
    All,
}
impl Kind {
    fn entries(self, s: &NodeSource) -> &[NodeSelection] {
        match self {
            Self::Node => &s.nodes,
            Self::Provider => &s.providers,
            Self::All => s.all_nodes.as_slice(),
        }
    }
    fn upsert(self, s: &mut NodeSource, node: NodeSelection) {
        let entries = match self {
            Self::Node => &mut s.nodes,
            Self::Provider => &mut s.providers,
            Self::All => {
                s.all_nodes = Some(node);
                return;
            }
        };
        if let Some(current) = entries.iter_mut().find(|n| n.name == node.name) {
            *current = node;
        } else {
            entries.push(node);
        }
    }
    fn remove(self, s: &mut NodeSource, index: usize) {
        match self {
            Self::Node => {
                s.nodes.remove(index);
            }
            Self::Provider => {
                s.providers.remove(index);
            }
            Self::All => s.all_nodes = None,
        }
    }
    fn label(self, name: &str) -> String {
        match self {
            Self::Node => name.into(),
            Self::All => format!("{} · {name}", t!("profiles.sources.all_nodes")),
            Self::Provider => format!("{} · {name}", t!("profiles.sources.provider")),
        }
    }
}
struct SourceSheet {
    base: String,
    options: Vec<(String, String)>,
    source: String,
    inventory: Option<NodeInventory>,
    base_inventory: Option<NodeInventory>,
    draft: Vec<NodeSource>,
    initial: Vec<NodeSource>,
    selected: Option<(Kind, NodeSelection)>,
    preview: Option<CompositionPreview>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    search: Entity<TextFieldState>,
    alias: Entity<TextFieldState>,
    _search: Subscription,
    limit: usize,
    busy: bool,
}

impl ProfilesView {
    /// Open local source bindings when a second independent profile exists.
    pub fn open_node_sources(
        &mut self,
        base: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let cfg = &self.store.read(cx).settings().syncable;
        if !cfg.profiles.iter().any(|p| p.id == base) || cfg.dependents_of(base).next().is_some() {
            return false;
        }
        let initial = cfg
            .profile_node_sources
            .get(base)
            .cloned()
            .unwrap_or_default();
        let options: Vec<_> = cfg
            .profiles
            .iter()
            .filter(|p| p.id != base && !cfg.profile_node_sources.contains_key(&p.id))
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        let Some((source, _)) = options.first().cloned() else {
            return false;
        };
        let sheet = cx.new(|cx: &mut Context<SourceSheet>| {
            let search = cx.new(|cx| TextFieldState::new(window, cx));
            let alias = cx.new(|cx| TextFieldState::new(window, cx));
            let sub = cx.subscribe(&search, |this, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Change) {
                    this.limit = PAGE;
                    cx.notify();
                }
            });
            SourceSheet {
                base: base.into(),
                options,
                source,
                inventory: None,
                base_inventory: None,
                draft: initial.clone(),
                initial,
                selected: None,
                preview: None,
                commands: self.commands.clone(),
                shell: self.shell.clone(),
                search,
                alias,
                _search: sub,
                limit: PAGE,
                busy: false,
            }
        });
        sheet.update(cx, |s, cx| s.load(window, cx));
        self.shell.open_sheet(
            SideSheetSpec::new(t!("profiles.sources.title").into_owned(), sheet.into())
                .width(px(500.)),
            window,
            cx,
        );
        true
    }
}

impl SourceSheet {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        self.selected = None;
        self.inventory = None;
        self.search
            .update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.limit = PAGE;
        cx.notify();
        let commands = self.commands.clone();
        let base = self.base.clone();
        let source = self.source.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = async {
                    let groups = commands.node_inventory(base).await?;
                    let nodes = commands.node_inventory(source).await?;
                    Ok::<_, verve_core::CoreError>((groups, nodes))
                }
                .await;
                let _ = cx.update(|_, cx| {
                    weak.update(cx, |this, cx| {
                        this.busy = false;
                        match result {
                            Ok((base, nodes)) => {
                                this.base_inventory = Some(base);
                                this.inventory = Some(nodes);
                            }
                            Err(e) => commands.notify_core_error(&e),
                        }
                        cx.notify();
                    })
                });
            })
            .detach();
    }

    fn select(&mut self, kind: Kind, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self
            .draft
            .iter()
            .find(|s| s.profile_id == self.source)
            .and_then(|s| kind.entries(s).iter().find(|n| n.name == name))
            .cloned();
        let mut chosen = existing.unwrap_or(NodeSelection {
            name,
            alias: None,
            groups: vec![],
        });
        if kind != Kind::Node
            && let Some(base) = &self.base_inventory
        {
            for group in &base.all_provider_groups {
                if !chosen.groups.contains(group) {
                    chosen.groups.push(group.clone());
                }
            }
        }
        self.alias.update(cx, |state, cx| {
            state.set_value(chosen.alias.clone().unwrap_or_default(), window, cx)
        });
        self.selected = Some((kind, chosen));
        cx.notify();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let Some((kind, mut node)) = self.selected.clone() else {
            return;
        };
        if kind != Kind::Node && node.groups.is_empty() {
            return;
        }
        let alias = self.alias.read(cx).value().to_string();
        node.alias = (!alias.trim().is_empty()).then(|| alias.trim().to_owned());
        let name = node.alias.as_ref().unwrap_or(&node.name);
        if self.base_inventory.as_ref().is_some_and(|b| match kind {
            Kind::Node => b.nodes.contains(name) || b.groups.contains(name),
            Kind::Provider | Kind::All => {
                b.providers.contains(name) || b.groups.contains(name) || name == "default"
            }
        }) || self.draft.iter().any(|s| {
            [Kind::Node, Kind::Provider, Kind::All]
                .into_iter()
                .filter(|k| (*k == Kind::Node) == (kind == Kind::Node))
                .any(|k| {
                    k.entries(s).iter().any(|n| {
                        (s.profile_id != self.source || k != kind || n.name != node.name)
                            && n.alias.as_ref().unwrap_or(&n.name) == name
                    })
                })
        }) {
            self.commands
                .notify_error(t!("profiles.sources.duplicate").into_owned());
            return;
        }
        let pos = self
            .draft
            .iter()
            .position(|s| s.profile_id == self.source)
            .unwrap_or_else(|| {
                self.draft.push(NodeSource {
                    profile_id: self.source.clone(),
                    all_nodes: None,
                    nodes: vec![],
                    providers: vec![],
                });
                self.draft.len() - 1
            });
        kind.upsert(&mut self.draft[pos], node);
        self.selected = None;
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.selected.is_some() || self.draft == self.initial {
            return;
        }
        let preview = self.preview.take();
        let draft = self.draft.clone();
        let base = self.base.clone();
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        self.busy = true;
        cx.notify();
        window
            .spawn(cx, async move |cx| {
                let result = match preview {
                    Some(p) => commands.apply_composition(p).await.map(|_| None),
                    None => commands.preview_composition(base, draft).await.map(Some),
                };
                let _ = cx.update(|window, cx| {
                    weak.update(cx, |this, cx| {
                        this.busy = false;
                        match result {
                            Ok(Some(preview)) => this.preview = Some(preview),
                            Ok(None) => this.shell.close_sheet(window, cx),
                            Err(e) => commands.notify_core_error(&e),
                        }
                        cx.notify();
                    })
                });
            })
            .detach();
    }
}

impl SourceSheet {
    fn editor(&self, mut body: SheetBody, cx: &mut Context<Self>) -> SheetBody {
        let mut options = div().flex().flex_wrap().gap(px(6.));
        for (idx, (id, name)) in self.options.iter().enumerate() {
            let weak = cx.weak_entity();
            let id = id.clone();
            options = options.child(
                Chip::filter(format!("source-{idx}"), name.clone())
                    .tonal(true)
                    .selected(id == self.source)
                    .disabled(self.busy)
                    .on_change(move |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.source = id.clone();
                            this.load(window, cx);
                        });
                    }),
            );
        }
        body = body
            .child(Text::title_small(
                t!("profiles.sources.source").into_owned(),
            ))
            .child(options);
        if let Some((kind, node)) = &self.selected {
            body = body
                .child(Text::title_medium(kind.label(&node.name)))
                .child(
                    TextField::filled(
                        "source-alias",
                        t!("profiles.sources.alias").into_owned(),
                        &self.alias,
                    )
                    .clearable(true),
                );
            let mut groups = div().flex().flex_wrap().gap(px(6.));
            if let Some(base) = &self.base_inventory {
                for (idx, name) in base.groups.iter().enumerate() {
                    let weak = cx.weak_entity();
                    let name = name.clone();
                    groups = groups.child(
                        Chip::filter(format!("source-group-{idx}"), name.clone())
                            .tonal(true)
                            .selected(node.groups.contains(&name))
                            .disabled(
                                *kind != Kind::Node && base.all_provider_groups.contains(&name),
                            )
                            .on_change(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if let Some((_, n)) = &mut this.selected {
                                        if n.groups.contains(&name) {
                                            n.groups.retain(|g| g != &name);
                                        } else {
                                            n.groups.push(name.clone());
                                        }
                                        cx.notify();
                                    }
                                });
                            }),
                    );
                }
            }
            let weak = cx.weak_entity();
            let cancel = cx.weak_entity();
            body = body
                .child(Text::title_small(
                    t!("profiles.sources.groups").into_owned(),
                ))
                .child(groups);
            if *kind == Kind::Node && node.groups.is_empty() {
                body = body.child(Text::body_medium(
                    t!("profiles.sources.dialer").into_owned(),
                ));
            }
            let updating = self.draft.iter().any(|s| {
                s.profile_id == self.source && kind.entries(s).iter().any(|n| n.name == node.name)
            });
            body = body.child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        Button::tonal("source-cancel", t!("common.cancel").into_owned())
                            .on_activate(move |_, cx| {
                                let _ = cancel.update(cx, |this, cx| {
                                    this.selected = None;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        Button::tonal(
                            "source-add",
                            if updating {
                                t!("common.save").into_owned()
                            } else if *kind != Kind::Node {
                                t!("profiles.sources.add_provider").into_owned()
                            } else {
                                t!("profiles.sources.add").into_owned()
                            },
                        )
                        .disabled(*kind != Kind::Node && node.groups.is_empty())
                        .leading_icon(symbol_icon(Symbol::CHECK))
                        .on_activate(move |_, cx| {
                            let _ = weak.update(cx, |this, cx| this.add(cx));
                        }),
                    ),
            );
        } else if let Some(nodes) = &self.inventory {
            body = body.child(
                TextField::filled(
                    "source-search",
                    t!("profiles.sources.search").into_owned(),
                    &self.search,
                )
                .clearable(true),
            );
            let query = self.search.read(cx).value().trim().to_lowercase();
            let mut choices = div().flex().flex_wrap().gap(px(6.));
            let mut count = 0;
            let whole_name = self
                .draft
                .iter()
                .find(|s| s.profile_id == self.source)
                .and_then(|s| s.all_nodes.as_ref())
                .map(|n| &n.name)
                .or_else(|| {
                    self.options
                        .iter()
                        .find(|(id, _)| id == &self.source)
                        .map(|(_, label)| label)
                })
                .unwrap_or(&self.source);
            for (idx, (kind, name)) in (!nodes.nodes.is_empty())
                .then_some((Kind::All, whole_name))
                .into_iter()
                .chain(nodes.nodes.iter().map(|n| (Kind::Node, n)))
                .chain(nodes.providers.iter().map(|n| (Kind::Provider, n)))
                .filter(|(kind, n)| {
                    query.is_empty() || kind.label(n).to_lowercase().contains(&query)
                })
                .take(self.limit + 1)
                .enumerate()
            {
                count += 1;
                let weak = cx.weak_entity();
                if idx == self.limit {
                    choices = choices.child(
                        Button::tonal("source-more", t!("profiles.sources.more").into_owned())
                            .on_activate(move |_, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.limit += PAGE;
                                    cx.notify();
                                });
                            }),
                    );
                    break;
                }
                let name = name.clone();
                let chosen = self.draft.iter().any(|s| {
                    s.profile_id == self.source && kind.entries(s).iter().any(|n| n.name == name)
                });
                choices = choices.child(
                    Chip::filter(format!("source-node-{idx}"), kind.label(&name))
                        .tonal(true)
                        .selected(chosen)
                        .disabled(self.busy)
                        .on_change(move |_, window, cx| {
                            let _ = weak
                                .update(cx, |this, cx| this.select(kind, name.clone(), window, cx));
                        }),
                );
            }
            if count == 0 {
                choices =
                    choices.child(Text::body_medium(t!("profiles.sources.empty").into_owned()));
            }
            body = body.child(choices);
        } else {
            let weak = cx.weak_entity();
            body = body.child(
                Button::tonal("source-reload", t!("profiles.sources.reload").into_owned())
                    .loading(self.busy)
                    .on_activate(move |window, cx| {
                        let _ = weak.update(cx, |this, cx| this.load(window, cx));
                    }),
            );
        }
        body
    }
}

impl Render for SourceSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reviewing = self.preview.is_some();
        let mut body = SheetBody::new();
        if !reviewing {
            body = self.editor(body, cx);
        }
        if reviewing && self.draft.is_empty() {
            body = body.child(Text::title_medium(
                t!("profiles.sources.reset").into_owned(),
            ));
        }
        if !self.draft.is_empty() {
            body = body.child(Text::title_small(
                t!("profiles.sources.selected").into_owned(),
            ));
            let mut group = SegmentedGroup::new();
            for (i, s) in self.draft.iter().enumerate() {
                let source = self
                    .options
                    .iter()
                    .find(|(id, _)| id == &s.profile_id)
                    .map(|(_, name)| name)
                    .unwrap_or(&s.profile_id);
                for (row_index, (kind, j, node)) in [Kind::Node, Kind::Provider, Kind::All]
                    .into_iter()
                    .flat_map(|kind| {
                        kind.entries(s)
                            .iter()
                            .enumerate()
                            .map(move |(j, n)| (kind, j, n))
                    })
                    .enumerate()
                {
                    let name = node.alias.as_ref().unwrap_or(&node.name);
                    let targets = if node.groups.is_empty() {
                        t!("profiles.sources.dialer").into_owned()
                    } else {
                        node.groups.join(" · ")
                    };
                    let label = if source == name && kind == Kind::All {
                        name.clone()
                    } else if name == &node.name || kind == Kind::All {
                        format!("{source} · {name}")
                    } else {
                        format!("{source} · {} → {name}", node.name)
                    };
                    let mut row = div().w_full().flex().items_center().gap(px(8.)).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                Text::body_medium(kind.label(&label))
                                    .emphasized(true)
                                    .wrap(),
                            )
                            .child(Text::body_medium(targets).wrap()),
                    );
                    if !reviewing && self.selected.is_none() {
                        let weak = cx.weak_entity();
                        row = row.child(
                            IconButton::new(
                                format!("source-remove-{i}-{row_index}"),
                                t!("profiles.sources.remove", name = name.as_str()).into_owned(),
                                symbol_icon(Symbol::DELETE),
                            )
                            .size(ControlSize::Small)
                            .disabled(self.busy)
                            .on_activate(move |_, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if this.busy
                                        || this
                                            .draft
                                            .get(i)
                                            .and_then(|s| kind.entries(s).get(j))
                                            .is_none()
                                    {
                                        return;
                                    }
                                    kind.remove(&mut this.draft[i], j);
                                    if this.draft[i].is_empty() {
                                        this.draft.remove(i);
                                    }
                                    cx.notify();
                                });
                            }),
                        );
                    }
                    group = group.row(
                        SegmentedRow::new()
                            .padding_x(px(14.))
                            .padding_y(px(10.))
                            .child(row),
                    );
                }
            }
            body = body.child(group);
        }
        let weak = cx.weak_entity();
        let mut footer = SheetFooter::new();
        if reviewing {
            let edit = cx.weak_entity();
            footer = footer.child(
                Button::tonal("source-edit", t!("profiles.sources.edit").into_owned()).on_activate(
                    move |_, cx| {
                        let _ = edit.update(cx, |this, cx| {
                            this.preview = None;
                            cx.notify();
                        });
                    },
                ),
            );
        }
        let action = if reviewing {
            t!("common.apply")
        } else {
            t!("profiles.sources.preview")
        };
        footer = footer.child(
            Button::tonal("source-submit", action.into_owned())
                .disabled(self.busy || self.selected.is_some() || self.initial == self.draft)
                .loading(self.busy)
                .on_activate(move |window, cx| {
                    let _ = weak.update(cx, |this, cx| this.submit(window, cx));
                }),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("sources-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(footer)
    }
}
