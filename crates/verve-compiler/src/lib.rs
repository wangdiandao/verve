//! Immutable layered configuration compilation pipeline (`CompilerStage`, YAML Merge, and `ScriptEngine`).

mod merge;
mod model;
mod pipeline;
mod script;
mod stages;

pub use model::{
    CommittedConfig, CompileContext, CompileDiagnostic, CompileReport, CompiledConfig,
    RuntimeInjectionConfig, StageLog, TunInjectionConfig,
};
pub use pipeline::CompilerPipeline;
pub use script::{
    NoopScriptEngine, QuickJsScriptEngine, SandboxLimits, ScriptEngine, ScriptOutput,
};
pub use stages::{
    CompilerStage, GlobalMergeStage, GlobalScriptStage, ProfileMergeStage, ProfileScriptStage,
    QuickRulesStage, RuntimeInjectionStage, insert_quick_rule_dedup, normalize_quick_rule,
};
