//! Shared by the manual and connection-based quick rule composers.
use crate::bridge::UiStore;
use gpui::{AnyElement, IntoElement, ParentElement, Styled, div, px};
use gpui_material::Text;
use rust_i18n::t;
use verve_core::{
    Revision,
    config::rule_preview::{Addition, Preview, Relation, Source},
};
use verve_ui_kit::{TonalPill, TonalPillTone as Tone};

#[derive(Default)]
pub(super) struct RulePreview(Option<Cached>);

struct Cached {
    revision: Revision,
    profiles_revision: Revision,
    stale: bool,
    scope: Option<String>,
    rule: String,
    preview: Preview,
}

pub(super) enum Check<'a> {
    MissingPolicy,
    MissingProfile,
    Invalid,
    Ready(&'a Preview, Option<&'a str>),
}

impl RulePreview {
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
            let Ok(preview) = config.preview_with_compiled_rules(
                scope,
                rule,
                profiles.compiled_rules.as_deref().filter(|_| !stale),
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
            });
        }
        match &self.0 {
            Some(cached) => Check::Ready(&cached.preview, name),
            None => Check::Invalid,
        }
    }
}

impl Check<'_> {
    pub(super) fn can_add(&self) -> bool {
        matches!(self, Self::Ready(preview, _) if preview.addition != Addition::Existing)
    }

    pub(super) fn render(&self) -> Option<AnyElement> {
        let (preview, profile) = match self {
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
            Self::Ready(preview, profile) => (*preview, *profile),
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
        for hit in &preview.findings {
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
                    .child(Text::body_medium(hit.rule.clone()).wrap()),
            );
        }
        if preview.remaining > 0 {
            body = body.child(Text::body_medium(
                t!("activity.rules.more_matches", count = preview.remaining).into_owned(),
            ));
        }
        Some(body.into_any_element())
    }
}
