//! Explicit checks of public service endpoints. No account or regional access is inferred.
use std::time::Duration;

use crate::{
    AppCommand, CommandBus, CoreError, ProbeStage, ProxyCommand, StageResult, TargetProbeOutcome,
};

/// User-selected service with fixed HTTPS endpoints.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Service {
    /// GitHub site, API and documentation.
    GitHub,
    /// YouTube and YouTube Music.
    YouTube,
    /// Netflix and its help center.
    Netflix,
    /// ChatGPT and the OpenAI help center.
    ChatGpt,
}

impl Service {
    /// Presets in display order.
    pub const ALL: [Self; 4] = [Self::GitHub, Self::YouTube, Self::Netflix, Self::ChatGpt];

    /// Public product name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::YouTube => "YouTube",
            Self::Netflix => "Netflix",
            Self::ChatGpt => "ChatGPT",
        }
    }

    /// Public hosts in the same order as [Report::results].
    pub const fn hosts(self) -> &'static [&'static str] {
        match self {
            Self::GitHub => &["github.com", "api.github.com", "docs.github.com"],
            Self::YouTube => &["www.youtube.com", "music.youtube.com"],
            Self::Netflix => &["www.netflix.com", "help.netflix.com"],
            Self::ChatGpt => &["chatgpt.com", "help.openai.com"],
        }
    }
}

/// Observations from a single route and deadline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Completion time in seconds since the Unix epoch.
    pub tested_at_unix_secs: i64,
    /// Selected leaf node, or None for the system route.
    pub node: Option<String>,
    /// One result per entry in [Service::hosts].
    pub results: Vec<Evidence>,
}

/// Evidence for one endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evidence {
    /// System-route HEAD request.
    System {
        /// Stage timings in wire order up to and including the first failure.
        stages: Vec<(ProbeStage, StageResult)>,
        /// Final response status, including redirects and errors.
        status: Option<u16>,
    },
    /// The kernel reports latency only.
    Node(TargetProbeOutcome),
    /// The batch could not reserve all required slots.
    Busy,
    /// A route change invalidated the entire batch.
    Stale,
}

impl CommandBus {
    /// Check one preset on demand. Dropping the future cancels the entire batch.
    pub async fn probe_service(
        &self,
        service: Service,
        node: Option<String>,
        timeout: Duration,
    ) -> Result<Report, CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::ProbeService {
                service,
                node,
                timeout,
                reply,
            })
        })
        .await
    }
}
