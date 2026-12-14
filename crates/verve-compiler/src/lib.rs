//! Immutable layered configuration compilation pipeline (`CompilerStage`, YAML Merge, and `ScriptEngine`).

mod authority;
mod merge;
mod model;
mod normalize;
mod pipeline;
mod script;
mod stages;
mod trial;

pub use model::{
    CommittedConfig, CompileContext, CompileDiagnostic, CompileReport, CompiledConfig,
    RuntimeInjectionConfig, StageLog, StageLogLevel, TunInjectionConfig,
};
pub use normalize::NormalizeStage;
pub use pipeline::CompilerPipeline;
pub use script::{
    MAX_SCRIPT_LOG_LINE_BYTES, MAX_SCRIPT_LOG_TOTAL_BYTES, NoopScriptEngine, QuickJsScriptEngine,
    SandboxLimits, ScriptEngine, ScriptOutput,
};
pub use stages::{
    CompilerStage, GlobalMergeStage, GlobalScriptStage, ProfileMergeStage, ProfileScriptStage,
    QuickRulesStage, RuntimeInjectionStage, insert_quick_rule_dedup, normalize_quick_rule,
};
pub use trial::{ItemDelta, KeyChange, KeyChangeKind, StageTrial, ValueShape};
