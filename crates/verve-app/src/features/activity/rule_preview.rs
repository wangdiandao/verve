//! Shared by the manual and connection-based quick rule composers.
use crate::bridge::UiStore;
use gpui::{AnyElement, IntoElement, ParentElement, Styled, div, px};
use gpui_material::{Button, ControlSize, Text};

#[derive(Clone)]
pub(super) enum Resolution {
    Page(Option<usize>),
    Locate(usize),
    Adopt(String),
    Disable(String),
}
use rust_i18n::t;
use verve_core::{
    Revision,
    config::rule_preview::{Addition, Preview, Relation, Source},
};
use verve_ui_kit::{TonalPill, TonalPillTone as Tone};

#[derive(Default)]
pub(super) struct RulePreview(Option<Cached>, Option<usize>);

struct Cached {
    revision: Revision,
    profiles_revision: Revision,
    stale: bool,
    scope: Option<String>,
    rule: String,
    preview: Preview,
    located: Option<usize>,
}

pub(super) enum Check<'a> {
    MissingPolicy,
    MissingProfile,
    Invalid,
    Ready(&'a Preview, Option<&'a str>, Option<usize>),
}

impl RulePreview {
    pub(super) fn page(&mut self, page: Option<usize>) {
        self.1 = page;
    }
    pub(super) fn locate(&mut self, index: usize) {
        if let Some(cache) = &mut self.0 {
            cache.located = (cache.located != Some(index)).then_some(index);
        }
    }
    pub(super) fn check<'a>(
        &'a mut self,
        store: &'a UiStore,
        scope: Option<&str>,
        rule: Option<&str>,
        policy: &str,
    ) -> Check<'a> {
        let Some(rule) = rule else {
            return Check::Invalid;
        };
        if !matches!(policy, "DIRECT" | "REJECT")
            && !store
                .proxies()
                .groups
                .iter()
                .any(|group| group.name == policy)
        {
            return Check::MissingPolicy;
        }
        let settings = store.settings();
        let config = &settings.syncable;
        let profile = scope.or(config.active_profile_id.as_deref());
        let name = config
            .profiles
            .iter()
            .find(|p| Some(p.id.as_str()) == profile)
            .map(|p| p.name.as_str());
        if scope.is_some() && name.is_none() {
            return Check::MissingProfile;
        }
        let profiles = store.profiles();
        let stale = store.runtime().running_previous_revision.is_some();
        if self.0.as_ref().is_none_or(|old| {
            old.profiles_revision != profiles.revision
                || old.stale != stale
                || old.revision != settings.revision
                || old.rule != rule
                || old.scope.as_deref() != scope
        }) {
            self.1 = None;
            self.0 = None;
        }
        if self.0.as_ref().is_none_or(|old| old.preview.page != self.1) {
            let Ok(preview) = config.preview_rule_page(
                scope,
                rule,
                profiles.compiled_rules.as_deref().filter(|_| !stale),
                self.1,
            ) else {
                return Check::Invalid;
            };
            self.0 = Some(Cached {
                revision: settings.revision,
                profiles_revision: profiles.revision,
                stale,
                scope: scope.map(str::to_owned),
                rule: rule.to_owned(),
                preview,
                located: None,
            });
        }
        match &self.0 {
            Some(cached) => Check::Ready(&cached.preview, name, cached.located),
            None => Check::Invalid,
        }
    }
}

impl Check<'_> {
    pub(super) fn can_add(&self) -> bool {
        matches!(self, Self::Ready(preview, _,_) if preview.addition != Addition::Existing)
    }

    pub(super) fn render(
        &self,
        store: &UiStore,
        policies: &[String],
        editable: bool,
        resolve: impl Fn(Resolution, &mut gpui::Window, &mut gpui::App) + 'static,
    ) -> Option<AnyElement> {
        let resolve = std::rc::Rc::new(resolve);
        let (preview, profile, located) = match self {
            Self::Invalid => return None,
            Self::MissingPolicy => {
                return Some(
                    TonalPill::new(t!("activity.rules.missing_policy").into_owned())
                        .tone(Tone::Error)
                        .into_any_element(),
                );
            }
            Self::MissingProfile => {
                return Some(
                    TonalPill::new(t!("activity.rules.missing_profile").into_owned())
                        .tone(Tone::Error)
                        .into_any_element(),
                );
            }
            Self::Ready(preview, profile, located) => (*preview, *profile, *located),
        };
        let mut header = div().flex().flex_wrap().items_center().gap(px(6.));
        if let Some(position) = preview.position {
            header = header.child(TonalPill::new(format!("#{position}")).tone(Tone::Primary));
        }
        if profile.is_some() && !preview.base_checked {
            header = header.child(
                TonalPill::new(t!("activity.rules.overrides_only").into_owned()).tone(Tone::Info),
            );
        }
        match preview.addition {
            Addition::Existing => {
                header = header.child(
                    TonalPill::new(t!("activity.rules.already_saved").into_owned())
                        .tone(Tone::Warning),
                )
            }
            Addition::Resume => {
                header = header.child(
                    TonalPill::new(t!("activity.rules.rule_resume").into_owned()).tone(Tone::Info),
                )
            }
            Addition::Insert => {}
        }
        let context = profile.map_or_else(
            || t!("activity.rules.quick_rule_global").into_owned(),
            str::to_owned,
        );
        header = header.child(Text::body_medium(context).wrap());
        let mut body = div().w_full().flex().flex_col().gap(px(8.)).child(header);
        for (i, hit) in preview.findings.iter().enumerate() {
            let (label, tone) = match hit.relation {
                Relation::Conflict if hit.position < preview.position => {
                    (t!("activity.rules.policy_conflict_before"), Tone::Error)
                }
                Relation::Conflict => (t!("activity.rules.policy_conflict"), Tone::Warning),
                Relation::Duplicate => (t!("activity.rules.rule_duplicate"), Tone::Warning),
                Relation::Blocked => (t!("activity.rules.rule_blocked"), Tone::Error),
                Relation::Shadows => (t!("activity.rules.rule_shadows"), Tone::Warning),
                Relation::Partial => (t!("activity.rules.partial_overlap"), Tone::Info),
                Relation::Exception => (t!("activity.rules.rule_exception"), Tone::Info),
            };
            let origin = match &hit.source {
                Source::Base => t!("activity.rules.base_yaml").into_owned(),
                Source::Profile => t!("activity.rules.profile_rule").into_owned(),
                Source::Global => t!("activity.rules.quick_rule_global").into_owned(),
                Source::Fragment(name) => {
                    t!("activity.rules.fragment_rule", name = name.as_str()).into_owned()
                }
            };
            let location = match hit.position {
                Some(n) => format!("#{n} · {origin}"),
                None => origin,
            };
            let mut actions = Vec::new();
            let mut context = Vec::new();
            if let Some(index) = hit.compiled_index
                && let Some(snapshot) = store.profiles().compiled_rules.as_ref()
            {
                let open = located == Some(index);
                let title = if open {
                    t!("activity.rules.fold_hit")
                } else {
                    t!("activity.rules.locate_hit")
                };
                actions.push((title.into_owned(), Resolution::Locate(index)));
                if open {
                    context.push(div().w_full().child(
                        TonalPill::new(format!("active.yaml · #{}", index + 1)).tone(Tone::Primary),
                    ));
                    for (pos, line) in snapshot
                        .rules
                        .iter()
                        .enumerate()
                        .skip(index.saturating_sub(1))
                        .take(if index == 0 { 2 } else { 3 })
                    {
                        context.push(
                            div().w_full().child(
                                Text::body_medium(format!("#{}  {line}", pos + 1))
                                    .emphasized(pos == index)
                                    .wrap(),
                            ),
                        );
                    }
                }
            }
            if hit.relation == Relation::Conflict
                && let Some((_, policy)) = hit
                    .rule
                    .strip_suffix(",no-resolve")
                    .unwrap_or(&hit.rule)
                    .rsplit_once(',')
                && policies.iter().any(|s| s == policy.trim())
            {
                let policy = policy.trim();
                actions.push((
                    t!("activity.rules.adopt_policy", policy = policy).into_owned(),
                    Resolution::Adopt(policy.into()),
                ));
            }
            if editable && let Some(id) = &hit.quick_id {
                actions.push((
                    t!("activity.rules.quick_rule_disable").into_owned(),
                    Resolution::Disable(id.clone()),
                ));
            }
            let buttons = (!actions.is_empty()).then(|| {
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .children(actions.into_iter().enumerate().map(|(j, (label, action))| {
                        let resolve = resolve.clone();
                        Button::text(gpui::SharedString::from(format!("preview-{i}-{j}")), label)
                            .size(ControlSize::Small)
                            .on_activate(move |window, cx| resolve(action.clone(), window, cx))
                    }))
            });
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .child(TonalPill::new(label.into_owned()).tone(tone))
                            .child(Text::body_medium(location).wrap()),
                    )
                    .child(Text::body_medium(hit.rule.clone()).wrap())
                    .children(buttons)
                    .children(context),
            );
        }
        let page_button = |key: &'static str, title: String, page: Option<usize>| {
            let resolve = resolve.clone();
            Button::text(key, title)
                .size(ControlSize::Small)
                .on_activate(move |window, cx| resolve(Resolution::Page(page), window, cx))
        };
        if let Some(page) = preview.page {
            let mut nav = div()
                .flex()
                .items_center()
                .justify_between()
                .child(page_button(
                    "summary",
                    t!("activity.rules.fold_hit").into_owned(),
                    None,
                ));
            if page > 0 {
                nav = nav.child(page_button("prev", "←".into(), Some(page - 1)));
            }
            nav = nav.child(Text::body_medium(format!(
                "{} / {}",
                page + 1,
                page + 1 + preview.remaining.div_ceil(3)
            )));
            if preview.remaining > 0 {
                nav = nav.child(page_button("next", "→".into(), Some(page + 1)));
            }
            body = body.child(nav);
        } else if preview.remaining > 0 {
            body = body.child(page_button(
                "all-hits",
                t!(
                    "activity.rules.all_hits",
                    count = preview.findings.len() + preview.remaining
                )
                .into_owned(),
                Some(0),
            ));
        }
        Some(body.into_any_element())
    }
}
