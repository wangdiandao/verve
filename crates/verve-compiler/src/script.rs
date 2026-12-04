use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::function::Rest;
use rquickjs::{Context, Ctx, Function, Object, Runtime, Value};
use serde::{Deserialize, Serialize};

use crate::CompileDiagnostic;

const QUICKJS_MAX_STACK_SIZE: usize = 1024 * 1024;

/// Resource limits enforced when evaluating user override scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxLimits {
    /// Maximum heap memory permitted for the script runtime in bytes.
    pub memory_limit_bytes: usize,
    /// Maximum wall-clock execution duration before interruption.
    pub timeout: Duration,
    /// Maximum number of console log lines retained from a single script run.
    pub max_log_entries: usize,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            memory_limit_bytes: 32 * 1024 * 1024,
            timeout: Duration::from_secs(2),
            max_log_entries: 256,
        }
    }
}

/// Result returned by a [`ScriptEngine`] invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptOutput {
    /// Transformed configuration object returned by `main(config, profileName)`.
    pub config: serde_json::Value,
    /// Console output lines captured during script execution.
    pub console_logs: Vec<String>,
}

/// Extension point for sandboxed JavaScript override execution.
pub trait ScriptEngine: Send + Sync + 'static {
    /// Evaluates `script` against `config` and `profile_name` within `limits`.
    fn eval_override(
        &self,
        script: &str,
        config: serde_json::Value,
        profile_name: &str,
        limits: SandboxLimits,
    ) -> Result<ScriptOutput, CompileDiagnostic>;

    /// Evaluates `script` and preserves any console logs captured before an error occurs.
    fn eval_override_with_logs(
        &self,
        script: &str,
        config: serde_json::Value,
        profile_name: &str,
        limits: SandboxLimits,
    ) -> Result<ScriptOutput, (CompileDiagnostic, Vec<String>)> {
        self.eval_override(script, config, profile_name, limits)
            .map_err(|diag| (diag, Vec::new()))
    }
}

/// Default no-op [`ScriptEngine`] used when script execution is disabled or mocked.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopScriptEngine;

impl ScriptEngine for NoopScriptEngine {
    fn eval_override(
        &self,
        _script: &str,
        config: serde_json::Value,
        _profile_name: &str,
        _limits: SandboxLimits,
    ) -> Result<ScriptOutput, CompileDiagnostic> {
        Ok(ScriptOutput {
            config,
            console_logs: Vec::new(),
        })
    }
}

/// Sandboxed QuickJS-NG [`ScriptEngine`] executing `main(config, profileName)` in a fresh
/// short-lived runtime per invocation with strict memory, stack, and wall-clock timeout limits.
#[derive(Debug, Clone, Copy, Default)]
pub struct QuickJsScriptEngine;

impl QuickJsScriptEngine {
    /// Evaluates `script` in an isolated QuickJS runtime, preserving any `console.*` logs
    /// captured even if the script throws an exception, times out, or exceeds memory limits.
    pub fn eval_override_with_logs(
        &self,
        script: &str,
        config: serde_json::Value,
        profile_name: &str,
        limits: SandboxLimits,
    ) -> Result<ScriptOutput, (CompileDiagnostic, Vec<String>)> {
        let rt = Runtime::new().map_err(|err| {
            (
                CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message: format!("failed to initialize QuickJS runtime: {err}"),
                },
                Vec::new(),
            )
        })?;

        rt.set_memory_limit(limits.memory_limit_bytes);
        rt.set_max_stack_size(QUICKJS_MAX_STACK_SIZE);

        let deadline = Instant::now() + limits.timeout;
        let timed_out = Arc::new(AtomicBool::new(false));
        let timed_out_flag = Arc::clone(&timed_out);
        rt.set_interrupt_handler(Some(Box::new(move || {
            if Instant::now() >= deadline {
                timed_out_flag.store(true, Ordering::Relaxed);
                true
            } else {
                false
            }
        })));

        let context = Context::full(&rt).map_err(|err| {
            (
                CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message: format!("failed to initialize QuickJS context: {err}"),
                },
                Vec::new(),
            )
        })?;

        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let logs_ref = Arc::clone(&logs);
        let max_logs = limits.max_log_entries;

        let eval_result: Result<serde_json::Value, CompileDiagnostic> = context.with(|ctx| {
            install_console(&ctx, Arc::clone(&logs_ref), max_logs).map_err(|err| {
                extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
            })?;

            if let Err(err) = ctx.eval::<(), _>(script) {
                return Err(extract_js_error(
                    &ctx,
                    err,
                    timed_out.load(Ordering::Relaxed),
                    limits.timeout,
                ));
            }

            let globals = ctx.globals();
            let main_val: Value<'_> = globals.get("main").map_err(|err| {
                extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
            })?;

            let Some(main_fn) = main_val.into_function() else {
                return Err(CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message: "script must define a global function `main(config, profileName)`"
                        .into(),
                });
            };

            let config_json = serde_json::to_string(&config).map_err(|err| CompileDiagnostic {
                stage: String::new(),
                line: None,
                column: None,
                message: format!("failed to serialize configuration for JS sandbox: {err}"),
            })?;

            let js_config = ctx.json_parse(config_json).map_err(|err| {
                extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
            })?;

            let mut result_val: Value<'_> =
                main_fn.call((js_config, profile_name)).map_err(|err| {
                    extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
                })?;

            // `async function main` (or a `main` returning a thenable chain) yields a Promise,
            // which is an object and would otherwise serialize to `{}` and wipe the config.
            // Drive the QuickJS microtask queue to settle it and unwrap the resolved value.
            if let Some(promise) = result_val.as_promise().cloned() {
                result_val = match promise.finish::<Value<'_>>() {
                    Ok(resolved) => resolved,
                    Err(rquickjs::Error::WouldBlock) => {
                        return Err(CompileDiagnostic {
                            stage: String::new(),
                            line: None,
                            column: None,
                            message: "`main(config, profileName)` returned a Promise that never \
                                      settled; timers and network APIs are unavailable in the \
                                      script sandbox"
                                .into(),
                        });
                    }
                    Err(err) => {
                        let mut diag = extract_js_error(
                            &ctx,
                            err,
                            timed_out.load(Ordering::Relaxed),
                            limits.timeout,
                        );
                        diag.message = format!("async `main` rejected: {}", diag.message);
                        return Err(diag);
                    }
                };
            }

            if !result_val.is_object() || result_val.is_array() || result_val.is_function() {
                return Err(CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message: format!(
                        "`main(config, profileName)` must return a plain object, found {}",
                        result_val.type_name()
                    ),
                });
            }

            let serialized = ctx.json_stringify(result_val).map_err(|err| {
                extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
            })?;

            let Some(js_str) = serialized else {
                return Err(CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message: "`main(config, profileName)` returned a non-JSON-serializable value"
                        .into(),
                });
            };

            let json_str = js_str.to_string().map_err(|err| {
                extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
            })?;

            let parsed: serde_json::Value =
                serde_json::from_str(&json_str).map_err(|err| CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message: format!("failed to decode JSON returned by `main`: {err}"),
                })?;

            if !parsed.is_object() {
                return Err(CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message: "`main(config, profileName)` must return a plain object".into(),
                });
            }

            Ok(parsed)
        });

        let captured_logs = logs.lock().map(|guard| guard.clone()).unwrap_or_default();

        match eval_result {
            Ok(config) => Ok(ScriptOutput {
                config,
                console_logs: captured_logs,
            }),
            Err(diag) => Err((diag, captured_logs)),
        }
    }
}

impl ScriptEngine for QuickJsScriptEngine {
    fn eval_override(
        &self,
        script: &str,
        config: serde_json::Value,
        profile_name: &str,
        limits: SandboxLimits,
    ) -> Result<ScriptOutput, CompileDiagnostic> {
        QuickJsScriptEngine::eval_override_with_logs(self, script, config, profile_name, limits)
            .map_err(|(diag, _logs)| diag)
    }

    fn eval_override_with_logs(
        &self,
        script: &str,
        config: serde_json::Value,
        profile_name: &str,
        limits: SandboxLimits,
    ) -> Result<ScriptOutput, (CompileDiagnostic, Vec<String>)> {
        QuickJsScriptEngine::eval_override_with_logs(self, script, config, profile_name, limits)
    }
}

fn install_console<'js>(
    ctx: &Ctx<'js>,
    logs: Arc<Mutex<Vec<String>>>,
    max_logs: usize,
) -> rquickjs::Result<()> {
    let console = Object::new(ctx.clone())?;
    for (method_name, prefix) in [
        ("log", ""),
        ("info", ""),
        ("warn", "[warn] "),
        ("error", "[error] "),
        ("debug", "[debug] "),
    ] {
        let logs_slot = Arc::clone(&logs);
        let func = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                if max_logs == 0 {
                    return Ok(());
                }
                let formatted = args
                    .0
                    .into_iter()
                    .map(|arg| format_js_value(&ctx, arg))
                    .collect::<Vec<_>>()
                    .join(" ");
                if let Ok(mut guard) = logs_slot.lock()
                    && guard.len() < max_logs
                {
                    guard.push(format!("{prefix}{formatted}"));
                }
                Ok(())
            },
        )?;
        console.set(method_name, func)?;
    }

    ctx.globals().set("console", console)?;
    Ok(())
}

fn format_js_value<'js>(ctx: &Ctx<'js>, val: Value<'js>) -> String {
    if val.is_undefined() {
        return "undefined".to_owned();
    }
    if val.is_null() {
        return "null".to_owned();
    }
    if let Some(b) = val.as_bool() {
        return b.to_string();
    }
    if let Some(i) = val.as_int() {
        return i.to_string();
    }
    if let Some(f) = val.as_float() {
        return f.to_string();
    }
    if let Some(s) = val.as_string() {
        return s.to_string().unwrap_or_default();
    }
    if let Ok(Some(json_str)) = ctx.json_stringify(val.clone())
        && let Ok(rendered) = json_str.to_string()
    {
        return rendered;
    }
    format!("[{}]", val.type_name())
}

fn extract_js_error(
    ctx: &Ctx<'_>,
    err: rquickjs::Error,
    timed_out: bool,
    timeout: Duration,
) -> CompileDiagnostic {
    if timed_out {
        return CompileDiagnostic {
            stage: String::new(),
            line: None,
            column: None,
            message: format!("script execution timed out after {}ms", timeout.as_millis()),
        };
    }

    if matches!(err, rquickjs::Error::Allocation) {
        return CompileDiagnostic {
            stage: String::new(),
            line: None,
            column: None,
            message: "script exceeded sandbox memory limit".into(),
        };
    }

    if matches!(err, rquickjs::Error::Exception) {
        let caught = ctx.catch();
        if let Some(obj) = caught.as_object() {
            let name = obj
                .get::<_, Option<String>>("name")
                .ok()
                .flatten()
                .unwrap_or_default();
            let raw_message = obj
                .get::<_, Option<String>>("message")
                .ok()
                .flatten()
                .unwrap_or_default();
            let stack = obj
                .get::<_, Option<String>>("stack")
                .ok()
                .flatten()
                .unwrap_or_default();

            let mut line = obj
                .get::<_, Option<i32>>("lineNumber")
                .ok()
                .flatten()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n > 0);
            let mut column = obj
                .get::<_, Option<i32>>("columnNumber")
                .ok()
                .flatten()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n > 0);

            if line.is_none() || column.is_none() {
                let (stack_line, stack_col) = parse_location_from_stack(&stack);
                if line.is_none() {
                    line = stack_line;
                }
                if column.is_none() {
                    column = stack_col;
                }
            }

            let lower = raw_message.to_ascii_lowercase();
            if lower.contains("out of memory") {
                return CompileDiagnostic {
                    stage: String::new(),
                    line,
                    column,
                    message: "script exceeded sandbox memory limit".into(),
                };
            }
            if lower.contains("interrupted") {
                return CompileDiagnostic {
                    stage: String::new(),
                    line,
                    column,
                    message: format!("script execution timed out after {}ms", timeout.as_millis()),
                };
            }

            let message = match (name.trim(), raw_message.trim()) {
                ("", "") => "JavaScript exception".to_owned(),
                (n, "") => n.to_owned(),
                ("", m) => m.to_owned(),
                (n, m) => format!("{n}: {m}"),
            };

            return CompileDiagnostic {
                stage: String::new(),
                line,
                column,
                message,
            };
        }

        let text = format_js_value(ctx, caught);
        let lower = text.to_ascii_lowercase();
        let message = if lower.contains("out of memory") {
            "script exceeded sandbox memory limit".to_owned()
        } else if lower.contains("interrupted") {
            format!("script execution timed out after {}ms", timeout.as_millis())
        } else {
            text
        };

        return CompileDiagnostic {
            stage: String::new(),
            line: None,
            column: None,
            message,
        };
    }

    CompileDiagnostic {
        stage: String::new(),
        line: None,
        column: None,
        message: err.to_string(),
    }
}

fn parse_location_from_stack(stack: &str) -> (Option<usize>, Option<usize>) {
    for line_str in stack.lines() {
        let trimmed = line_str.trim().trim_end_matches(')');
        let mut parts = trimmed.rsplit(':');
        let Some(last) = parts.next() else {
            continue;
        };
        let Ok(last_num) = last.parse::<usize>() else {
            continue;
        };
        if let Some(prev) = parts.next()
            && let Ok(prev_num) = prev.parse::<usize>()
        {
            return (
                (prev_num > 0).then_some(prev_num),
                (last_num > 0).then_some(last_num),
            );
        }
        return ((last_num > 0).then_some(last_num), None);
    }
    (None, None)
}
