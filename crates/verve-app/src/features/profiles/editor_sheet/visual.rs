mod route;
use super::*;
use gpui::{AppContext, SharedString, StatefulInteractiveElement};
use gpui_material::{Button, ControlSize, IconButton, TextField, TextFieldState};
use verve_core::config::visual::{Document, Edit, Error, SECTIONS, Section, Section::*};

const PAGE: usize = 10;
type Sheet = OverrideWorkbenchSheet;
type Cx<'a> = Context<'a, Sheet>;
struct Form {
    route: Option<route::Picker>,
    _type_change: Option<Subscription>,
    index: Option<usize>,
    fields: Vec<(String, Entity<TextFieldState>)>,
}
impl Form {
    fn values(&self, cx: &App) -> Vec<(String, String)> {
        let mut values = self
            .fields
            .iter()
            .map(|(k, v)| (k.clone(), v.read(cx).value().to_string()))
            .collect::<Vec<_>>();
        if let Some(route) = &self.route {
            values.push(("hops".into(), route.selected.join(", ")));
        }
        values
    }
}
pub(super) struct Visual {
    doc: Document,
    section: Section,
    page: usize,
    form: Option<Form>,
    error: Option<Error>,
    undo: Option<(String, Section, usize)>,
    scroll: ScrollHandle,
}

#[derive(Clone, Copy)]
enum Action {
    Back,
    Save,
    Select(Section),
    Page(usize),
    Begin(Option<usize>),
    Apply,
    Cancel,
    Remove(usize),
    Move(usize, usize),
    Hop(route::Change),
    Undo,
}

fn label(s: Section) -> String {
    match s {
        Chains => rust_i18n::t!("profiles.workbench.chain_title"),
        Nodes => rust_i18n::t!("profiles.workbench.visual_nodes"),
        Groups => rust_i18n::t!("profiles.workbench.visual_groups"),
        Rules => rust_i18n::t!("profiles.workbench.visual_rules"),
        ProxyProviders => rust_i18n::t!("profiles.workbench.visual_pp"),
        RuleProviders => rust_i18n::t!("profiles.workbench.visual_rp"),
    }
    .into_owned()
}

fn field_label(key: &str) -> String {
    match key {
        "hops" => rust_i18n::t!("profiles.workbench.chain_hops"),
        "name" => rust_i18n::t!("profiles.workbench.visual_fields.name"),
        "type" => rust_i18n::t!("profiles.workbench.visual_fields.type"),
        "server" => rust_i18n::t!("profiles.workbench.visual_fields.server"),
        "port" => rust_i18n::t!("profiles.workbench.visual_fields.port"),
        "username" => rust_i18n::t!("profiles.workbench.visual_fields.username"),
        "password" => rust_i18n::t!("profiles.workbench.visual_fields.password"),
        "cipher" => rust_i18n::t!("profiles.workbench.visual_fields.cipher"),
        "network" => rust_i18n::t!("profiles.workbench.visual_fields.network"),
        "dialer-proxy" => rust_i18n::t!("profiles.workbench.visual_fields.dialer-proxy"),
        "proxies" => rust_i18n::t!("profiles.workbench.visual_fields.proxies"),
        "use" => rust_i18n::t!("profiles.workbench.visual_fields.use"),
        "url" => rust_i18n::t!("profiles.workbench.visual_fields.url"),
        "interval" => rust_i18n::t!("profiles.workbench.visual_fields.interval"),
        "filter" => rust_i18n::t!("profiles.workbench.visual_fields.filter"),
        "payload" => rust_i18n::t!("profiles.workbench.visual_fields.payload"),
        "policy" => rust_i18n::t!("profiles.workbench.visual_fields.policy"),
        "options" => rust_i18n::t!("profiles.workbench.visual_fields.options"),
        "path" => rust_i18n::t!("profiles.workbench.visual_fields.path"),
        "proxy" => rust_i18n::t!("profiles.workbench.visual_fields.proxy"),
        "behavior" => rust_i18n::t!("profiles.workbench.visual_fields.behavior"),
        "format" => rust_i18n::t!("profiles.workbench.visual_fields.format"),
        "sni" => return "SNI".into(),
        "uuid" => return "UUID".into(),
        _ => return key.to_string(),
    }
    .into_owned()
}

fn message(e: &Error) -> String {
    let (label, detail) = match e {
        Error::Unsupported => {
            return rust_i18n::t!("profiles.workbench.visual_unsupported").into_owned();
        }
        Error::Stale => return rust_i18n::t!("profiles.workbench.visual_stale").into_owned(),
        Error::Invalid(v) => {
            return format!(
                "{} · {}",
                rust_i18n::t!("profiles.workbench.visual_invalid"),
                field_label(v)
            );
        }
        Error::InUse(v) => (rust_i18n::t!("profiles.workbench.visual_used"), v),
        Error::Duplicate(v) => (rust_i18n::t!("profiles.workbench.visual_duplicate"), v),
        Error::Reference(v) => (rust_i18n::t!("profiles.workbench.visual_reference"), v),
        Error::Cycle(v) => (rust_i18n::t!("profiles.workbench.visual_cycle"), v),
    };
    format!("{label} · {detail}")
}

impl Sheet {
    /// Opens the current raw draft without reading or writing profile files.
    pub fn open_visual(&mut self, cx: &mut Cx<'_>) {
        if self.busy
            || self.loading
            || self.active_tab != OverrideWorkbenchTab::RawYaml
            || self.visual.is_some()
        {
            return;
        }
        match Document::parse(&self.editor_text(cx)) {
            Ok(doc) => {
                self.load_error = None;
                self.visual = Some(Visual {
                    doc,
                    section: Nodes,
                    page: 0,
                    form: None,
                    error: None,
                    undo: None,
                    scroll: ScrollHandle::new(),
                });
            }
            Err(err) => self.load_error = Some(message(&err)),
        }
        cx.notify();
    }

    fn act(&mut self, action: Action, window: &mut Window, cx: &mut Cx<'_>) {
        let Some(mut v) = self.visual.take() else {
            return;
        };
        cx.notify();
        if matches!(action, Action::Back) {
            return;
        }
        if self.editor_text(cx) != v.doc.text() {
            self.load_error = Some(message(&Error::Stale));
            return;
        }
        if matches!(action, Action::Save) {
            self.save_and_apply(window, cx);
            return;
        }
        v.error = None;
        let result = v.perform(action, window, cx);
        match result {
            Ok(Some(doc)) => {
                if !matches!(action, Action::Undo) {
                    v.undo = Some((v.doc.text().into(), v.section, v.page));
                }
                self.set_editor_text(doc.text(), window, cx);
                v.doc = doc;
                v.form = None;
                v.page = v.page.min(v.last_page());
                self.diagnostics.clear();
                self.warnings.clear();
                self.ignored_changes.clear();
                clear_diagnostics(&self.editor_state, cx);
            }
            Ok(None) => {}
            Err(err) => v.error = Some(err),
        }
        self.visual = Some(v);
    }
}

impl Visual {
    pub(super) fn pending(&self, cx: &App) -> bool {
        self.form.as_ref().is_some_and(|form| {
            self.doc
                .form(self.section, form.index)
                .is_ok_and(|old| old != form.values(cx))
        })
    }
    fn last_page(&self) -> usize {
        self.doc.names(self.section).len().saturating_sub(1) / PAGE
    }
    fn perform(
        &mut self,
        a: Action,
        window: &mut Window,
        cx: &mut Cx<'_>,
    ) -> Result<Option<Document>, Error> {
        let s = self.section;
        let edit = match a {
            Action::Select(section) => {
                self.section = section;
                self.page = 0;
                None
            }
            Action::Page(page) => {
                self.page = page;
                None
            }
            Action::Begin(index) => {
                let mut data = self.doc.form(s, index)?;
                let route = if s == Chains {
                    let (_, hops) = data.pop().ok_or(Error::Stale)?;
                    Some(route::Picker::new(&hops, window, cx))
                } else {
                    None
                };
                let fields: Vec<_> = data
                    .into_iter()
                    .map(|(key, value)| {
                        let field = cx.new(|cx| {
                            TextFieldState::new(window, cx)
                                .masked(matches!(key.as_str(), "password" | "uuid"))
                                .default_value(value)
                        });
                        (key, field)
                    })
                    .collect();
                let change = fields
                    .iter()
                    .find(|(k, _)| k == "type")
                    .map(|(_, field)| cx.observe(field, |_, _, cx| cx.notify()));
                self.form = Some(Form {
                    route,
                    index,
                    fields,
                    _type_change: change,
                });
                None
            }
            Action::Hop(change) => {
                let picker = self
                    .form
                    .as_mut()
                    .and_then(|form| form.route.as_mut())
                    .ok_or(Error::Stale)?;
                picker.change(change, &self.doc, window, cx)?;
                return Ok(None);
            }
            Action::Cancel => {
                self.form = None;
                None
            }
            Action::Apply => {
                let form = self.form.as_ref().ok_or(Error::Stale)?;
                let mut values = form.values(cx);
                if s == Rules
                    && values
                        .iter()
                        .any(|(k, v)| k == "type" && matches!(v.as_str(), "MATCH" | "FINAL"))
                    && let Some((_, v)) = values.iter_mut().find(|(k, _)| k == "payload")
                {
                    v.clear();
                }
                Some(Edit::Put(form.index, values))
            }
            Action::Remove(i) => Some(Edit::Remove(i)),
            Action::Move(i, j) => Some(Edit::Move(i, j)),
            Action::Undo => {
                let (raw, s, page) = self.undo.take().ok_or(Error::Stale)?;
                self.section = s;
                self.page = page;
                return Document::parse(&raw).map(Some);
            }
            Action::Save | Action::Back => None,
        };
        let next = edit.map(|e| self.doc.edit(s, e)).transpose()?;
        if let Action::Move(_, j) = a {
            self.page = j / PAGE;
        }
        if let Some(doc) = &next
            && let Some(form) = &self.form
            && form.index.is_none()
        {
            let pos = if s == Rules {
                doc.names(s)
                    .zip(self.doc.names(s))
                    .position(|(a, b)| a != b)
            } else {
                None
            };
            self.page = pos.unwrap_or(doc.names(s).len().saturating_sub(1)) / PAGE;
        }
        if !matches!(a, Action::Move(..) | Action::Remove(_)) {
            self.scroll = ScrollHandle::new();
        }
        Ok(next)
    }
}

fn button(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    a: Action,
    active: bool,
    cx: &Cx<'_>,
) -> Button {
    let weak = cx.weak_entity();
    let id = id.into();
    let title = title.into();
    let btn = if active {
        Button::tonal(id, title)
    } else {
        Button::text(id, title)
    };
    btn.size(ControlSize::Small).on_activate(move |window, cx| {
        let _ = weak.update(cx, |sheet, cx| sheet.act(a, window, cx));
    })
}
fn row() -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
}

impl Visual {
    pub(super) fn render(&self, remote: bool, cx: &Cx<'_>) -> gpui::Div {
        let tokens = theme_tokens(cx);
        let mut root = div().size_full().flex().flex_col().gap(px(10.)).pt(px(4.));
        let mut body = div()
            .id("visual-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        if let Some(form) = &self.form {
            root = root.child(
                row()
                    .child(div().flex_1().child(label(self.section)))
                    .child(button(
                        "visual-cancel",
                        rust_i18n::t!("profiles.workbench.visual_cancel").into_owned(),
                        Action::Cancel,
                        false,
                        cx,
                    ))
                    .child(
                        button(
                            "visual-apply",
                            rust_i18n::t!("profiles.workbench.visual_apply").into_owned(),
                            Action::Apply,
                            true,
                            cx,
                        )
                        .disabled(
                            form.route
                                .as_ref()
                                .is_some_and(|route| route.selected.len() < 2),
                        ),
                    ),
            );
            let ty = form
                .fields
                .iter()
                .find(|(k, _)| k == "type")
                .map(|(_, field)| field.read(cx).value().to_string())
                .unwrap_or_default();
            for (key, field) in &form.fields {
                if key == "payload"
                    && self.section == Rules
                    && matches!(ty.as_str(), "MATCH" | "FINAL")
                {
                    continue;
                }
                let id = SharedString::from(format!("visual-field-{key}"));
                let mut block = div().w_full().pb(px(12.)).child(TextField::filled(
                    id,
                    field_label(key),
                    field,
                ));
                let choices = self.choices(key, &ty);
                if !choices.is_empty() {
                    let mut buttons = row();
                    for (i, value) in choices.into_iter().enumerate() {
                        let state = field.clone();
                        let multiple = matches!(key.as_str(), "proxies" | "use");
                        buttons = buttons.child(
                            Button::text(
                                SharedString::from(format!("choice-{key}-{i}")),
                                value.clone(),
                            )
                            .size(ControlSize::Small)
                            .on_activate(move |window, cx| {
                                state.update(cx, |state, cx| {
                                    let new = if multiple {
                                        let old = state.value().to_string();
                                        let mut items = old
                                            .split(',')
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .collect::<Vec<_>>();
                                        if items.contains(&value.as_str()) {
                                            items.retain(|v| *v != value);
                                        } else {
                                            items.push(&value);
                                        }
                                        items.join(", ")
                                    } else {
                                        value.clone()
                                    };
                                    state.set_value(new, window, cx);
                                });
                            }),
                        );
                    }
                    block = block.child(buttons);
                }
                body = body.child(block);
            }
            if let Some(route) = &form.route {
                body = body.child(route.render(&self.doc, cx));
            }
        } else {
            root = root.child(
                row()
                    .child(button("visual-back", "YAML", Action::Back, false, cx))
                    .child(
                        button(
                            "visual-undo",
                            rust_i18n::t!("profiles.workbench.visual_undo").into_owned(),
                            Action::Undo,
                            false,
                            cx,
                        )
                        .disabled(self.undo.is_none()),
                    )
                    .child(div().flex_1())
                    .child(
                        button(
                            "visual-save",
                            rust_i18n::t!("profiles.workbench.save_apply_btn").into_owned(),
                            Action::Save,
                            true,
                            cx,
                        )
                        .disabled(self.doc.issues().next().is_some()),
                    ),
            );
            if remote {
                root = root.child(
                    Banner::new(
                        "visual-remote",
                        rust_i18n::t!("profiles.workbench.remote_raw_warning").into_owned(),
                    )
                    .tone(SemanticTone::Warning)
                    .icon(symbol_icon(Symbol::SYNC_PROBLEM)),
                );
            }
            let mut tabs = row();
            for s in SECTIONS {
                tabs = tabs.child(button(
                    s.key(),
                    format!("{}  {}", label(s), self.doc.names(s).len()),
                    Action::Select(s),
                    self.section == s,
                    cx,
                ));
            }
            root = root.child(tabs);
            let mut bar = row().child(button(
                "visual-add",
                format!("＋ {}", rust_i18n::t!("profiles.workbench.visual_add")),
                Action::Begin(None),
                true,
                cx,
            ));
            if self.last_page() > 0 {
                bar = bar
                    .child(div().flex_1())
                    .child(
                        button(
                            "visual-prev",
                            "‹",
                            Action::Page(self.page.saturating_sub(1)),
                            false,
                            cx,
                        )
                        .disabled(self.page == 0),
                    )
                    .child(format!("{} / {}", self.page + 1, self.last_page() + 1))
                    .child(
                        button("visual-next", "›", Action::Page(self.page + 1), false, cx)
                            .disabled(self.page == self.last_page()),
                    );
            }
            root = root.child(bar);
            let len = self.doc.names(self.section).len();
            for (i, name) in self
                .doc
                .names(self.section)
                .enumerate()
                .skip(self.page * PAGE)
                .take(PAGE)
            {
                let icon = |key: &str, title: String, symbol, a: Action| {
                    let weak = cx.weak_entity();
                    IconButton::new(
                        SharedString::from(format!("visual-{key}-{i}")),
                        title,
                        symbol_icon(symbol),
                    )
                    .size(ControlSize::Small)
                    .on_activate(move |window, cx| {
                        let _ = weak.update(cx, |sheet, cx| sheet.act(a, window, cx));
                    })
                };
                let summary = if self.section == Chains {
                    let hops = self
                        .doc
                        .form(Chains, Some(i))
                        .ok()
                        .and_then(|mut f| f.pop())
                        .map(|(_, s)| s.replace(", ", " → "))
                        .unwrap_or_default();
                    format!("{name}　{hops}")
                } else {
                    name.to_string()
                };
                let mut item = div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .mb(px(5.))
                    .p(px(8.))
                    .rounded(px(14.))
                    .bg(tokens.surface_container_low)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("{}　{summary}", i + 1)),
                    );
                if !self.section.provider() && len > 1 {
                    item = item
                        .child(
                            icon(
                                "up",
                                rust_i18n::t!("profiles.workbench.visual_up").into_owned(),
                                Symbol::ARROW_UPWARD,
                                Action::Move(i, i.saturating_sub(1)),
                            )
                            .disabled(i == 0),
                        )
                        .child(
                            icon(
                                "down",
                                rust_i18n::t!("profiles.workbench.visual_down").into_owned(),
                                Symbol::ARROW_DOWNWARD,
                                Action::Move(i, i + 1),
                            )
                            .disabled(i + 1 == len),
                        );
                }
                body = body.child(
                    item.child(icon(
                        "edit",
                        rust_i18n::t!("profiles.workbench.visual_edit").into_owned(),
                        Symbol::EDIT,
                        Action::Begin(Some(i)),
                    ))
                    .child(icon(
                        "remove",
                        rust_i18n::t!("profiles.workbench.visual_remove").into_owned(),
                        Symbol::DELETE,
                        Action::Remove(i),
                    )),
                );
            }
        }
        if let Some(err) = self
            .error
            .clone()
            .or_else(|| self.doc.issues().next().cloned().map(Error::Reference))
        {
            root = root.child(
                div()
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(12.))
                    .bg(tokens.error_container)
                    .text_color(tokens.on_error_container)
                    .child(message(&err)),
            );
        }
        root.child(
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .flex()
                .flex_col()
                .child(body)
                .child(gpui_material::Scrollbar::vertical(
                    "visual-scroll",
                    &self.scroll,
                )),
        )
    }

    fn choices(&self, key: &str, ty: &str) -> Vec<String> {
        let values: &[&str] = match (self.section, key) {
            (Nodes, "type") => &["socks5", "http", "ss", "vmess", "vless", "trojan"],
            (Groups, "type") => &["select", "url-test", "fallback", "load-balance"],
            (Rules, "type") => &["DOMAIN", "DOMAIN-SUFFIX", "IP-CIDR", "RULE-SET", "MATCH"],
            (RuleProviders, "type") => &["http", "file", "inline"],
            (ProxyProviders, "type") => &["http", "file"],
            (_, "behavior") => &["domain", "ipcidr", "classical"],
            (_, "format") => &["yaml", "text", "mrs"],
            (Groups, "use") => {
                return self
                    .doc
                    .names(ProxyProviders)
                    .take(10)
                    .map(String::from)
                    .collect();
            }
            (Rules, "payload") if ty == "RULE-SET" => {
                return self
                    .doc
                    .names(RuleProviders)
                    .take(10)
                    .map(String::from)
                    .collect();
            }
            (_, "proxies" | "policy" | "proxy" | "dialer-proxy") => {
                return ["DIRECT", "REJECT"]
                    .into_iter()
                    .chain(self.doc.names(Chains))
                    .chain(self.doc.names(Groups))
                    .chain(self.doc.names(Nodes))
                    .take(12)
                    .map(String::from)
                    .collect();
            }
            _ => &[],
        };
        values.iter().map(|s| s.to_string()).collect()
    }
}
