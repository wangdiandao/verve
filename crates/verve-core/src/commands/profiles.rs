//! Profile registry, remote subscription, override editor, and quick-rule commands.

use std::path::PathBuf;

use tokio::sync::oneshot;
use verve_compiler::{CommittedConfig, StageTrial};
use verve_config::ProfileEntry;

use crate::commands::{
    AppCommand, BatchRefreshResult, CommandBus, OverrideCompileReport, OverrideTarget,
};
use crate::error::CoreError;

/// Operation on a rule identified by scope and normalized text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickRuleAction {
    /// Insert at the beginning of the selected scope.
    Add,
    /// Forget the matching rule.
    Remove,
    /// Preserve position while changing participation in compilation.
    SetEnabled(bool),
    /// Raise priority by one position within the scope.
    MoveUp,
    /// Lower priority by one position within the scope.
    MoveDown,
}

/// A change to one existing quick rule identified by persistent ID.
pub enum QuickRuleChange {
    /// Modify order, enabled state or membership.
    Action(QuickRuleAction),
    /// Replace the annotation, or clear it with an empty value.
    Note(String),
}

impl std::fmt::Debug for QuickRuleChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Action(action) => action.fmt(f),
            Self::Note(_) => f.write_str("Note(<redacted>)"),
        }
    }
}

/// Profile, subscription, override, and quick-rule commands processed by [`crate::AppCoordinator`].
#[derive(Debug)]
pub enum ProfileCommand {
    /// Inspect the current local binding.
    ReviewNetwork {
        /// Receives the observed binding.
        reply: Option<oneshot::Sender<Result<crate::NetworkBindingReview, CoreError>>>,
    },
    /// Replace or remove a reviewed binding.
    BindNetwork {
        /// Snapshot shown to the user.
        review: crate::NetworkBindingReview,
        /// Target profile, or None to unbind.
        profile_id: Option<String>,
        /// Receives the updated binding.
        reply: Option<oneshot::Sender<Result<crate::NetworkBindingReview, CoreError>>>,
    },
    /// Review a replacement rule library against affected profiles.
    PreviewRuleLibrary {
        /// Proposed library.
        library: verve_config::rule_library::RuleLibrary,
        /// Single-use candidate.
        reply: oneshot::Sender<Result<crate::FragmentPreview, CoreError>>,
    },
    /// Apply the preflighted rules.
    ApplyRuleLibrary {
        /// Reviewed changes.
        preview: Box<crate::FragmentPreview>,
        /// Completion.
        reply: oneshot::Sender<Result<(), CoreError>>,
    },
    /// Preview source selections against current local documents.
    PreviewComposition {
        /// Base profile.
        id: String,
        /// Ordered node selections.
        sources: Vec<verve_compiler::composition::NodeSource>,
        /// Single-use candidate.
        reply: oneshot::Sender<Result<crate::CompositionPreview, CoreError>>,
    },
    /// Commit a checked composition.
    ApplyComposition {
        /// Candidate returned by preview.
        preview: Box<crate::CompositionPreview>,
        /// Commit status.
        reply: oneshot::Sender<Result<(), CoreError>>,
    },
    /// Fetch a one-shot candidate without changing the current subscription.
    PreviewRefresh {
        /// Remote profile to inspect.
        profile_id: String,
        /// Candidate and redacted changes.
        reply: oneshot::Sender<Result<crate::SubscriptionPreview, CoreError>>,
    },
    /// Consume a previously inspected candidate.
    ApplyRefresh {
        /// Original candidate.
        preview: Box<crate::SubscriptionPreview>,
        /// Updated profile.
        reply: oneshot::Sender<Result<ProfileEntry, CoreError>>,
    },
    /// Inspect additional listeners and tunnels declared by a remote profile.
    ReviewInbounds {
        /// Target profile.
        profile_id: String,
        /// Counts and device approval for this exact scope.
        reply: oneshot::Sender<Result<Option<crate::InboundReview>, CoreError>>,
    },
    /// Allow or revoke the exact scope returned by the latest review.
    SetInboundGrant {
        /// Reviewed scope.
        review: crate::InboundReview,
        /// Desired device authorization.
        allow: bool,
        /// Updated review following a successful commit.
        reply: oneshot::Sender<Result<crate::InboundReview, CoreError>>,
    },
    /// Imports or updates a local profile YAML (and optional merge overlay) on disk and in `settings.toml`.
    ImportLocalProfile {
        /// Stable unique profile identifier.
        id: String,
        /// Human-readable profile display name.
        name: String,
        /// Raw YAML profile contents.
        raw_yaml: String,
        /// Optional declarative Merge YAML overlay.
        merge_yaml: Option<String>,
        /// Optional reply channel receiving the registered [`ProfileEntry`].
        reply: Option<oneshot::Sender<Result<ProfileEntry, CoreError>>>,
    },
    /// Downloads, validates, and registers a remote YAML subscription profile.
    ImportRemoteProfile {
        /// Remote HTTP/HTTPS subscription URL.
        url: String,
        /// Optional custom display name overriding HTTP header/URL inference.
        name: Option<String>,
        /// Optional reply channel receiving the newly registered [`ProfileEntry`].
        reply: Option<oneshot::Sender<Result<ProfileEntry, CoreError>>>,
    },
    /// Parses a `clash://` or `clash-verge://` deep-link URL and imports the remote subscription.
    ImportDeepLink {
        /// Raw deep-link URL (`clash://install-config?url=...&name=...`).
        deep_link_url: String,
        /// Optional reply channel receiving the newly registered [`ProfileEntry`].
        reply: Option<oneshot::Sender<Result<ProfileEntry, CoreError>>>,
    },
    /// Re-fetches and validates an existing remote subscription profile, reloading if active and running.
    RefreshProfile {
        /// Target profile identifier.
        profile_id: String,
        /// Optional reply channel receiving the refreshed [`ProfileEntry`].
        reply: Option<oneshot::Sender<Result<ProfileEntry, CoreError>>>,
    },
    /// Refreshes all registered remote subscription profiles, returning partial success/failure results.
    RefreshAllProfiles {
        /// Optional reply channel receiving [`BatchRefreshResult`].
        reply: Option<oneshot::Sender<Result<BatchRefreshResult, CoreError>>>,
    },
    /// Updates profile metadata (display name and remote subscription options) in `settings.toml`.
    UpdateProfileMeta {
        /// Target profile identifier.
        profile_id: String,
        /// Updated display name.
        name: String,
        /// Optional updated remote subscription URL (applied to remote profiles).
        url: Option<String>,
        /// Optional automatic refresh interval in minutes (`None` or `Some(0)` disables).
        update_interval_mins: Option<u32>,
        /// Whether remote fetches should route through the local Verve proxy.
        use_proxy: bool,
        /// Optional custom HTTP `User-Agent` header for remote fetches.
        user_agent: Option<String>,
        /// Optional custom HTTP timeout in seconds (`1..=300`) for remote fetches.
        timeout_secs: Option<u64>,
        /// Whether TLS certificate verification errors should be ignored for remote fetches.
        accept_invalid_certs: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// List locally archived subscription versions.
    SubscriptionHistory {
        /// Remote profile.
        profile_id: String,
        /// Available revisions.
        reply: oneshot::Sender<Result<verve_config::SubscriptionHistory, CoreError>>,
    },
    /// Restore one archived source with the current compilation and approval settings.
    RestoreSubscriptionRevision {
        /// Remote profile.
        profile_id: String,
        /// Revision selected in the corresponding history.
        revision: i64,
        /// Restoration outcome.
        reply: oneshot::Sender<Result<(), CoreError>>,
    },
    /// Reads the raw text of a profile, override file, or `runtime/active.yaml`.
    ReadOverrideContent {
        /// Target file or runtime artifact to read.
        target: OverrideTarget,
        /// Optional reply channel receiving file contents (empty string if optional override is absent).
        reply: Option<oneshot::Sender<Result<String, CoreError>>>,
    },
    /// Atomically saves an override/profile file, validates compilation, and hot-reloads if active.
    SaveOverrideContent {
        /// Editable target file (`ActiveRuntimeYaml` is rejected as read-only).
        target: OverrideTarget,
        /// New file content to write.
        content: String,
        /// Optional reply channel receiving [`OverrideCompileReport`].
        reply: Option<oneshot::Sender<Result<OverrideCompileReport, CoreError>>>,
    },
    /// Runs an in-memory dry-run compilation (and preflight) substituting an optional unsaved draft.
    PreviewCompile {
        /// Explicit profile ID to compile, or `None` to infer from `draft` / active profile.
        profile_id: Option<String>,
        /// Optional unsaved `(target, content)` override substituted purely in memory.
        draft: Option<(OverrideTarget, String)>,
        /// Optional reply channel receiving [`OverrideCompileReport`].
        reply: Option<oneshot::Sender<Result<OverrideCompileReport, CoreError>>>,
    },
    /// Trial-runs one override (usually an unsaved script draft) against the configuration as
    /// it stands just before that override, and reports per-key changes without writing
    /// anything to disk.
    TrialOverride {
        /// Override being tried (`ProfileMerge`, `ProfileScript`, `GlobalMerge`, or `GlobalScript`).
        target: OverrideTarget,
        /// Draft content substituted for the target override.
        content: String,
        /// Optional reply channel receiving the [`StageTrial`].
        reply: Option<oneshot::Sender<Result<StageTrial, CoreError>>>,
    },
    /// Enables or disables global declarative Merge and/or global JS script overrides.
    SetGlobalOverridesEnabled {
        /// Optional new value for `global_merge_enabled`.
        merge_enabled: Option<bool>,
        /// Optional new value for `global_script_enabled`.
        script_enabled: Option<bool>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Resolves (and creates if missing for editable targets) the on-disk path of an override target.
    ResolveOverrideFilePath {
        /// Target file or runtime artifact.
        target: OverrideTarget,
        /// Optional reply channel receiving the absolute filesystem path.
        reply: Option<oneshot::Sender<Result<PathBuf, CoreError>>>,
    },
    /// Change an existing rule without re-targeting a replacement with the same text.
    ChangeQuickRule {
        /// Stable rule ID.
        id: String,
        /// Requested change.
        change: QuickRuleChange,
        /// Optional completion channel.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Apply a scoped edit and reload the affected profile.
    EditQuickRule {
        /// Target profile or global scope.
        profile_id: Option<String>,
        /// Rule text.
        rule: String,
        /// Requested edit.
        action: QuickRuleAction,
        /// Optional completion channel.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Deletes a profile from `settings.toml`, removes its files and SQLite metadata, and stops kernel if active.
    DeleteProfile {
        /// Target profile identifier.
        profile_id: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Reorders registered profiles in `settings.toml` to match `ordered_ids`.
    ReorderProfiles {
        /// Exact permutation of existing profile identifiers in desired display order.
        ordered_ids: Vec<String>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Compiles, preflight-validates, and commits the target profile as active.
    ActivateProfile {
        /// Target profile identifier.
        profile_id: String,
        /// Optional reply channel receiving [`CommittedConfig`].
        reply: Option<oneshot::Sender<Result<CommittedConfig, CoreError>>>,
    },
}

impl CommandBus {
    /// Preflight proposed shared rules across all dependent profiles.
    pub async fn preview_rule_library(
        &self,
        library: verve_config::rule_library::RuleLibrary,
    ) -> Result<crate::FragmentPreview, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::PreviewRuleLibrary { library, reply })
        })
        .await
    }

    /// Commit a checked library if its dependencies are unchanged.
    pub async fn apply_rule_library(
        &self,
        preview: crate::FragmentPreview,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ApplyRuleLibrary {
                preview: Box::new(preview),
                reply,
            })
        })
        .await
    }
    /// Load names from one cached profile without passing its contents to the view.
    pub async fn node_inventory(
        &self,
        id: impl Into<String>,
    ) -> Result<verve_compiler::composition::NodeInventory, CoreError> {
        let id = id.into();
        let yaml = self
            .read_override_content(OverrideTarget::ProfileRaw(id.clone()))
            .await?;
        tokio::task::spawn_blocking(move || verve_compiler::composition::inventory(&id, &yaml))
            .await
            .map_err(|_| CoreError::ChannelClosed)?
            .map_err(|err| CoreError::InvalidInput(err.to_string()))
    }

    /// Preview local source bindings. Pass an empty list to remove all bindings.
    pub async fn preview_composition(
        &self,
        id: impl Into<String>,
        sources: Vec<verve_compiler::composition::NodeSource>,
    ) -> Result<crate::CompositionPreview, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::PreviewComposition {
                id: id.into(),
                sources,
                reply,
            })
        })
        .await
    }
    /// Confirm the candidate if source files and settings still match.
    pub async fn apply_composition(
        &self,
        preview: crate::CompositionPreview,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ApplyComposition {
                preview: Box::new(preview),
                reply,
            })
        })
        .await
    }
    /// Fetch and compile a remote update without committing it.
    pub async fn preview_refresh(
        &self,
        profile_id: String,
    ) -> Result<crate::SubscriptionPreview, CoreError> {
        self.call(|reply| AppCommand::Profile(ProfileCommand::PreviewRefresh { profile_id, reply }))
            .await
    }

    /// Apply the exact candidate previously returned by preview_refresh.
    pub async fn apply_refresh(
        &self,
        preview: crate::SubscriptionPreview,
    ) -> Result<ProfileEntry, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ApplyRefresh {
                preview: Box::new(preview),
                reply,
            })
        })
        .await
    }

    /// Read the current extra inbound scope for a remote source.
    pub async fn review_inbounds(
        &self,
        profile_id: String,
    ) -> Result<Option<crate::InboundReview>, CoreError> {
        self.call(|reply| AppCommand::Profile(ProfileCommand::ReviewInbounds { profile_id, reply }))
            .await
    }

    /// Commit the device grant after verifying that the source is unchanged.
    pub async fn set_inbound_grant(
        &self,
        review: crate::InboundReview,
        allow: bool,
    ) -> Result<crate::InboundReview, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::SetInboundGrant {
                review,
                allow,
                reply,
            })
        })
        .await
    }

    /// Imports or updates a local profile YAML (and optional merge overlay).
    pub async fn import_local_profile(
        &self,
        id: impl Into<String>,
        name: impl Into<String>,
        raw_yaml: impl Into<String>,
        merge_yaml: Option<String>,
    ) -> Result<ProfileEntry, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ImportLocalProfile {
                id: id.into(),
                name: name.into(),
                raw_yaml: raw_yaml.into(),
                merge_yaml,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Downloads, validates, and registers a remote YAML subscription profile.
    pub async fn import_remote_profile(
        &self,
        url: impl Into<String>,
        name: Option<String>,
    ) -> Result<ProfileEntry, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ImportRemoteProfile {
                url: url.into(),
                name,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Parses a `clash://` or `clash-verge://` deep-link URL and imports the remote subscription.
    pub async fn import_deep_link(
        &self,
        deep_link_url: impl Into<String>,
    ) -> Result<ProfileEntry, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ImportDeepLink {
                deep_link_url: deep_link_url.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Re-fetches and validates an existing remote subscription profile, preserving disk contents on error.
    pub async fn refresh_profile(
        &self,
        profile_id: impl Into<String>,
    ) -> Result<ProfileEntry, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::RefreshProfile {
                profile_id: profile_id.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// List subscription history without exposing the original files.
    pub async fn subscription_history(
        &self,
        profile_id: String,
    ) -> Result<verve_config::SubscriptionHistory, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::SubscriptionHistory { profile_id, reply })
        })
        .await
    }

    /// Restore one version of the current subscription.
    pub async fn restore_subscription_revision(
        &self,
        profile_id: String,
        revision: i64,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::RestoreSubscriptionRevision {
                profile_id,
                revision,
                reply,
            })
        })
        .await
    }

    /// Refreshes all registered remote subscription profiles, returning per-profile success/failure details.
    pub async fn refresh_all_profiles(&self) -> Result<BatchRefreshResult, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::RefreshAllProfiles { reply: Some(reply) })
        })
        .await
    }

    /// Updates profile metadata (display name and remote subscription HTTP options) in `settings.toml`.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_profile_meta(
        &self,
        profile_id: impl Into<String>,
        name: impl Into<String>,
        url: Option<String>,
        update_interval_mins: Option<u32>,
        use_proxy: bool,
        user_agent: Option<String>,
        timeout_secs: Option<u64>,
        accept_invalid_certs: bool,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::UpdateProfileMeta {
                profile_id: profile_id.into(),
                name: name.into(),
                url,
                update_interval_mins,
                use_proxy,
                user_agent,
                timeout_secs,
                accept_invalid_certs,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Reads the text contents of a profile, override file, or compiled `active.yaml`.
    pub async fn read_override_content(&self, target: OverrideTarget) -> Result<String, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ReadOverrideContent {
                target,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Atomically saves an override/profile file, runs compile + preflight, and reloads if active.
    pub async fn save_override_content(
        &self,
        target: OverrideTarget,
        content: impl Into<String>,
    ) -> Result<OverrideCompileReport, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::SaveOverrideContent {
                target,
                content: content.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Runs a pure in-memory dry-run compilation substituting an optional unsaved draft.
    pub async fn preview_compile(
        &self,
        profile_id: Option<String>,
        draft: Option<(OverrideTarget, String)>,
    ) -> Result<OverrideCompileReport, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::PreviewCompile {
                profile_id,
                draft,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Trial-runs `content` as `target` against the configuration as it stands just before
    /// that override and returns the per-key change summary.
    pub async fn trial_override(
        &self,
        target: OverrideTarget,
        content: impl Into<String>,
    ) -> Result<StageTrial, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::TrialOverride {
                target,
                content: content.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Enables or disables global Merge YAML and/or global JS override scripts.
    pub async fn set_global_overrides_enabled(
        &self,
        merge_enabled: Option<bool>,
        script_enabled: Option<bool>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::SetGlobalOverridesEnabled {
                merge_enabled,
                script_enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Resolves (creating an empty file for missing editable targets) the path of `target`.
    pub async fn resolve_override_file_path(
        &self,
        target: OverrideTarget,
    ) -> Result<PathBuf, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ResolveOverrideFilePath {
                target,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Validates, deduplicates, prepends, and persists a declarative quick rule.
    pub async fn add_quick_rule(&self, rule: impl Into<String>) -> Result<(), CoreError> {
        self.edit_quick_rule(None, rule.into(), QuickRuleAction::Add)
            .await
    }

    /// Remove a global rule.
    pub async fn remove_quick_rule(&self, rule: impl Into<String>) -> Result<(), CoreError> {
        self.edit_quick_rule(None, rule.into(), QuickRuleAction::Remove)
            .await
    }

    /// Modify a rule by ID. Deleted entries return an error even if their text was reused.
    pub async fn change_quick_rule(
        &self,
        id: String,
        change: QuickRuleChange,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ChangeQuickRule {
                id,
                change,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Apply an edit to one scope without relying on a stale list index.
    pub async fn edit_quick_rule(
        &self,
        profile_id: Option<String>,
        rule: String,
        action: QuickRuleAction,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::EditQuickRule {
                profile_id,
                rule,
                action,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Deletes a profile, its files, and SQLite metadata, stopping the kernel if deleting the active profile.
    pub async fn delete_profile(&self, profile_id: impl Into<String>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::DeleteProfile {
                profile_id: profile_id.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Reorders registered profiles in `settings.toml` to match `ordered_ids`.
    pub async fn reorder_profiles(&self, ordered_ids: Vec<String>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ReorderProfiles {
                ordered_ids,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Inspect the current device-local network binding.
    pub async fn review_network(&self) -> Result<crate::NetworkBindingReview, CoreError> {
        self.call(|reply| AppCommand::Profile(ProfileCommand::ReviewNetwork { reply: Some(reply) }))
            .await
    }

    /// Change the binding if the reviewed network and previous target still match.
    pub async fn bind_network(
        &self,
        review: crate::NetworkBindingReview,
        profile_id: Option<String>,
    ) -> Result<crate::NetworkBindingReview, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::BindNetwork {
                review,
                profile_id,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Compiles, preflight-validates, and activates `profile_id`.
    pub async fn activate_profile(
        &self,
        profile_id: impl Into<String>,
    ) -> Result<CommittedConfig, CoreError> {
        self.call(|reply| {
            AppCommand::Profile(ProfileCommand::ActivateProfile {
                profile_id: profile_id.into(),
                reply: Some(reply),
            })
        })
        .await
    }
}
