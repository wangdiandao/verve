use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::function::Rest;
use rquickjs::{Context, Ctx, Function, Object, Runtime, Value};
use serde::{Deserialize, Serialize};

use crate::CompileDiagnostic;

const QUICKJS_MAX_STACK_SIZE: usize = 1024 * 1024;

/// Maximum total UTF-8 bytes captured across all `console.*` log lines in a single script run.
pub const MAX_SCRIPT_LOG_TOTAL_BYTES: usize = 256 * 1024;

/// Maximum UTF-8 bytes retained for a single `console.*` log line.
pub const MAX_SCRIPT_LOG_LINE_BYTES: usize = 16 * 1024;

/// Pure-JS Web/standard polyfills and internal helpers injected into every QuickJS sandbox.
const SANDBOX_PRELUDE_JS: &str = r#"
(function(global) {
  'use strict';

  function sanitizeLoneSurrogates(str) {
    if (typeof str !== 'string' || str.length === 0) return str;
    var hasLone = false;
    for (var i = 0; i < str.length; i++) {
      var code = str.charCodeAt(i);
      if (code >= 0xD800 && code <= 0xDBFF) {
        if (i + 1 < str.length) {
          var next = str.charCodeAt(i + 1);
          if (next >= 0xDC00 && next <= 0xDFFF) {
            i++;
            continue;
          }
        }
        hasLone = true;
        break;
      } else if (code >= 0xDC00 && code <= 0xDFFF) {
        hasLone = true;
        break;
      }
    }
    if (!hasLone) return str;
    var out = '';
    for (var j = 0; j < str.length; j++) {
      var c = str.charCodeAt(j);
      if (c >= 0xD800 && c <= 0xDBFF) {
        if (j + 1 < str.length) {
          var n = str.charCodeAt(j + 1);
          if (n >= 0xDC00 && n <= 0xDFFF) {
            out += str.charAt(j) + str.charAt(j + 1);
            j++;
            continue;
          }
        }
        out += '\uFFFD';
      } else if (c >= 0xDC00 && c <= 0xDFFF) {
        out += '\uFFFD';
      } else {
        out += str.charAt(j);
      }
    }
    return out;
  }

  function sanitizeTree(val, seen) {
    if (typeof val === 'string') return sanitizeLoneSurrogates(val);
    if (val === null || typeof val !== 'object') return val;
    if (seen.has(val)) return val;
    seen.add(val);
    if (Array.isArray(val)) {
      var arr = new Array(val.length);
      for (var i = 0; i < val.length; i++) {
        arr[i] = sanitizeTree(val[i], seen);
      }
      return arr;
    }
    var out = {};
    var keys = Object.keys(val);
    for (var k = 0; k < keys.length; k++) {
      var rawKey = keys[k];
      var safeKey = sanitizeLoneSurrogates(rawKey);
      out[safeKey] = sanitizeTree(val[rawKey], seen);
    }
    return out;
  }

  global.__verve_is_plain_object = function(v) {
    return v !== null && typeof v === 'object' && Object.prototype.toString.call(v) === '[object Object]';
  };

  global.__verve_stringify_safe = function(v) {
    var sanitized = sanitizeTree(v, new WeakSet());
    return JSON.stringify(sanitized);
  };

  global.__verve_format_arg = function(v, maxLen) {
    var text;
    if (v === undefined) {
      text = 'undefined';
    } else if (v === null) {
      text = 'null';
    } else if (typeof v === 'string') {
      text = v;
    } else if (typeof v === 'boolean' || typeof v === 'number' || typeof v === 'bigint') {
      text = String(v);
    } else if (typeof v === 'symbol') {
      text = v.toString();
    } else if (typeof v === 'function') {
      text = '[Function' + (v.name ? ': ' + v.name : '') + ']';
    } else if (v instanceof Error || Object.prototype.toString.call(v) === '[object Error]') {
      var en = v.name || 'Error';
      var em = v.message || '';
      text = em ? (en + ': ' + em) : en;
    } else if (v instanceof RegExp || Object.prototype.toString.call(v) === '[object RegExp]') {
      text = v.toString();
    } else if (v instanceof Date || Object.prototype.toString.call(v) === '[object Date]') {
      text = isNaN(v.getTime()) ? 'Invalid Date' : v.toISOString();
    } else if (typeof URL !== 'undefined' && v instanceof URL) {
      text = v.href;
    } else if (typeof URLSearchParams !== 'undefined' && v instanceof URLSearchParams) {
      text = v.toString();
    } else if (v instanceof Map) {
      text = 'Map(' + v.size + ')';
    } else if (v instanceof Set) {
      text = 'Set(' + v.size + ')';
    } else {
      try {
        text = JSON.stringify(v);
        if (text === undefined) text = String(v);
      } catch (_) {
        text = Object.prototype.toString.call(v);
      }
    }
    if (text.length > maxLen) {
      text = text.slice(0, maxLen) + '... [truncated]';
    }
    return sanitizeLoneSurrogates(text);
  };

  // Base64 atob / btoa
  var B64_CHARS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  if (typeof global.btoa === 'undefined') {
    global.btoa = function(input) {
      var str = String(input);
      var out = '';
      for (var i = 0; i < str.length; i += 3) {
        var c1 = str.charCodeAt(i);
        var has2 = i + 1 < str.length;
        var has3 = i + 2 < str.length;
        var c2 = has2 ? str.charCodeAt(i + 1) : 0;
        var c3 = has3 ? str.charCodeAt(i + 2) : 0;
        if (c1 > 255 || c2 > 255 || c3 > 255) {
          throw new Error('InvalidCharacterError: btoa input contains character outside Latin-1');
        }
        var triple = (c1 << 16) | (c2 << 8) | c3;
        out += B64_CHARS.charAt((triple >> 18) & 63);
        out += B64_CHARS.charAt((triple >> 12) & 63);
        out += has2 ? B64_CHARS.charAt((triple >> 6) & 63) : '=';
        out += has3 ? B64_CHARS.charAt(triple & 63) : '=';
      }
      return out;
    };
  }
  if (typeof global.atob === 'undefined') {
    global.atob = function(input) {
      var str = String(input).replace(/[\t\n\f\r ]+/g, '');
      if (str.length % 4 === 1) {
        throw new Error('InvalidCharacterError: invalid base64 length');
      }
      if (str.length % 4 !== 0) {
        str += '='.repeat(4 - (str.length % 4));
      }
      var out = '';
      for (var i = 0; i < str.length; i += 4) {
        var e1 = B64_CHARS.indexOf(str.charAt(i));
        var e2 = B64_CHARS.indexOf(str.charAt(i + 1));
        var ch3 = str.charAt(i + 2);
        var ch4 = str.charAt(i + 3);
        var e3 = ch3 === '=' ? 0 : B64_CHARS.indexOf(ch3);
        var e4 = ch4 === '=' ? 0 : B64_CHARS.indexOf(ch4);
        if (e1 < 0 || e2 < 0 || e3 < 0 || e4 < 0) {
          throw new Error('InvalidCharacterError: invalid base64 character');
        }
        var triple = (e1 << 18) | (e2 << 12) | (e3 << 6) | e4;
        out += String.fromCharCode((triple >> 16) & 255);
        if (ch3 !== '=') out += String.fromCharCode((triple >> 8) & 255);
        if (ch4 !== '=') out += String.fromCharCode(triple & 255);
      }
      return out;
    };
  }

  // TextEncoder / TextDecoder (UTF-8)
  if (typeof global.TextEncoder === 'undefined') {
    global.TextEncoder = function TextEncoder() {
      this.encoding = 'utf-8';
    };
    global.TextEncoder.prototype.encode = function(input) {
      var str = input === undefined ? '' : String(input);
      var bytes = [];
      for (var i = 0; i < str.length; i++) {
        var cp = str.charCodeAt(i);
        if (cp >= 0xD800 && cp <= 0xDBFF && i + 1 < str.length) {
          var lo = str.charCodeAt(i + 1);
          if (lo >= 0xDC00 && lo <= 0xDFFF) {
            cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
            i++;
          } else {
            cp = 0xFFFD;
          }
        } else if (cp >= 0xD800 && cp <= 0xDFFF) {
          cp = 0xFFFD;
        }
        if (cp < 0x80) {
          bytes.push(cp);
        } else if (cp < 0x800) {
          bytes.push(0xC0 | (cp >> 6), 0x80 | (cp & 0x3F));
        } else if (cp < 0x10000) {
          bytes.push(0xE0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3F), 0x80 | (cp & 0x3F));
        } else {
          bytes.push(
            0xF0 | (cp >> 18),
            0x80 | ((cp >> 12) & 0x3F),
            0x80 | ((cp >> 6) & 0x3F),
            0x80 | (cp & 0x3F)
          );
        }
      }
      return new Uint8Array(bytes);
    };
  }
  if (typeof global.TextDecoder === 'undefined') {
    global.TextDecoder = function TextDecoder(label) {
      this.encoding = (label ? String(label).toLowerCase() : 'utf-8');
    };
    global.TextDecoder.prototype.decode = function(input) {
      if (!input) return '';
      var bytes = input instanceof Uint8Array
        ? input
        : (input instanceof ArrayBuffer ? new Uint8Array(input) : new Uint8Array(input.buffer, input.byteOffset || 0, input.byteLength || 0));
      var out = '';
      var i = 0;
      while (i < bytes.length) {
        var b0 = bytes[i++];
        if (b0 < 0x80) {
          out += String.fromCharCode(b0);
        } else if ((b0 & 0xE0) === 0xC0 && i < bytes.length) {
          var b1 = bytes[i++];
          out += String.fromCharCode(((b0 & 0x1F) << 6) | (b1 & 0x3F));
        } else if ((b0 & 0xF0) === 0xE0 && i + 1 < bytes.length) {
          var b1e = bytes[i++];
          var b2e = bytes[i++];
          out += String.fromCharCode(((b0 & 0x0F) << 12) | ((b1e & 0x3F) << 6) | (b2e & 0x3F));
        } else if ((b0 & 0xF8) === 0xF0 && i + 2 < bytes.length) {
          var b1f = bytes[i++];
          var b2f = bytes[i++];
          var b3f = bytes[i++];
          var cp = ((b0 & 0x07) << 18) | ((b1f & 0x3F) << 12) | ((b2f & 0x3F) << 6) | (b3f & 0x3F);
          cp -= 0x10000;
          out += String.fromCharCode(0xD800 + (cp >> 10), 0xDC00 + (cp & 0x3FF));
        } else {
          out += '\uFFFD';
        }
      }
      return out;
    };
  }

  // URLSearchParams
  if (typeof global.URLSearchParams === 'undefined') {
    function decodeForm(s) {
      try {
        return decodeURIComponent(s.replace(/\+/g, ' '));
      } catch (_) {
        return s.replace(/\+/g, ' ');
      }
    }
    function encodeForm(s) {
      return encodeURIComponent(String(s)).replace(/%20/g, '+');
    }
    function URLSearchParams(init, onChange) {
      this._entries = [];
      this._onChange = typeof onChange === 'function' ? onChange : null;
      if (typeof init === 'string') {
        var q = init.charAt(0) === '?' ? init.slice(1) : init;
        if (q.length > 0) {
          var parts = q.split('&');
          for (var i = 0; i < parts.length; i++) {
            var part = parts[i];
            if (!part) continue;
            var eq = part.indexOf('=');
            if (eq === -1) {
              this._entries.push([decodeForm(part), '']);
            } else {
              this._entries.push([decodeForm(part.slice(0, eq)), decodeForm(part.slice(eq + 1))]);
            }
          }
        }
      } else if (init instanceof URLSearchParams) {
        for (var j = 0; j < init._entries.length; j++) {
          this._entries.push([init._entries[j][0], init._entries[j][1]]);
        }
      } else if (Array.isArray(init)) {
        for (var a = 0; a < init.length; a++) {
          this._entries.push([String(init[a][0]), String(init[a][1])]);
        }
      } else if (init && typeof init === 'object') {
        var keys = Object.keys(init);
        for (var k = 0; k < keys.length; k++) {
          this._entries.push([keys[k], String(init[keys[k]])]);
        }
      }
    }
    URLSearchParams.prototype._notify = function() {
      if (this._onChange) this._onChange(this.toString());
    };
    URLSearchParams.prototype.append = function(k, v) {
      this._entries.push([String(k), String(v)]);
      this._notify();
    };
    URLSearchParams.prototype.delete = function(k) {
      var ks = String(k);
      this._entries = this._entries.filter(function(e) { return e[0] !== ks; });
      this._notify();
    };
    URLSearchParams.prototype.get = function(k) {
      var ks = String(k);
      for (var i = 0; i < this._entries.length; i++) {
        if (this._entries[i][0] === ks) return this._entries[i][1];
      }
      return null;
    };
    URLSearchParams.prototype.getAll = function(k) {
      var ks = String(k);
      var res = [];
      for (var i = 0; i < this._entries.length; i++) {
        if (this._entries[i][0] === ks) res.push(this._entries[i][1]);
      }
      return res;
    };
    URLSearchParams.prototype.has = function(k) {
      return this.get(k) !== null;
    };
    URLSearchParams.prototype.set = function(k, v) {
      var ks = String(k), vs = String(v), found = false;
      var next = [];
      for (var i = 0; i < this._entries.length; i++) {
        if (this._entries[i][0] === ks) {
          if (!found) {
            next.push([ks, vs]);
            found = true;
          }
        } else {
          next.push(this._entries[i]);
        }
      }
      if (!found) next.push([ks, vs]);
      this._entries = next;
      this._notify();
    };
    URLSearchParams.prototype.sort = function() {
      this._entries.sort(function(a, b) { return a[0] < b[0] ? -1 : (a[0] > b[0] ? 1 : 0); });
      this._notify();
    };
    URLSearchParams.prototype.entries = function() {
      return this._entries.map(function(e) { return [e[0], e[1]]; })[Symbol.iterator]();
    };
    URLSearchParams.prototype.keys = function() {
      return this._entries.map(function(e) { return e[0]; })[Symbol.iterator]();
    };
    URLSearchParams.prototype.values = function() {
      return this._entries.map(function(e) { return e[1]; })[Symbol.iterator]();
    };
    URLSearchParams.prototype[Symbol.iterator] = URLSearchParams.prototype.entries;
    URLSearchParams.prototype.forEach = function(cb, thisArg) {
      for (var i = 0; i < this._entries.length; i++) {
        cb.call(thisArg, this._entries[i][1], this._entries[i][0], this);
      }
    };
    URLSearchParams.prototype.toString = function() {
      return this._entries.map(function(e) { return encodeForm(e[0]) + '=' + encodeForm(e[1]); }).join('&');
    };
    global.URLSearchParams = URLSearchParams;
  }

  // URL
  if (typeof global.URL === 'undefined') {
    function URL(input, base) {
      var raw = String(input).trim();
      var m = /^([a-zA-Z][a-zA-Z0-9+.-]*:)\/\/([^\/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/.exec(raw);
      if (!m && base !== undefined) {
        var b = base instanceof URL ? base : new URL(base);
        var resolved;
        if (raw.indexOf('//') === 0) {
          resolved = b.protocol + raw;
        } else if (raw.charAt(0) === '/') {
          resolved = b.protocol + '//' + (b.username ? b.username + (b.password ? ':' + b.password : '') + '@' : '') + b.host + raw;
        } else {
          var baseDir = b.pathname.replace(/\/[^\/]*$/, '/');
          resolved = b.protocol + '//' + (b.username ? b.username + (b.password ? ':' + b.password : '') + '@' : '') + b.host + baseDir + raw;
        }
        m = /^([a-zA-Z][a-zA-Z0-9+.-]*:)\/\/([^\/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/.exec(resolved);
      }
      if (!m) {
        throw new TypeError('Invalid URL: ' + raw);
      }
      this.protocol = m[1].toLowerCase();
      var authority = m[2] || '';
      var atIdx = authority.lastIndexOf('@');
      var hostPort = authority;
      this.username = '';
      this.password = '';
      if (atIdx !== -1) {
        var userInfo = authority.slice(0, atIdx);
        hostPort = authority.slice(atIdx + 1);
        var colon = userInfo.indexOf(':');
        if (colon === -1) {
          this.username = userInfo;
        } else {
          this.username = userInfo.slice(0, colon);
          this.password = userInfo.slice(colon + 1);
        }
      }
      if (hostPort.charAt(0) === '[') {
        var closeBracket = hostPort.indexOf(']');
        this.hostname = hostPort.slice(0, closeBracket + 1).toLowerCase();
        this.port = hostPort.charAt(closeBracket + 1) === ':' ? hostPort.slice(closeBracket + 2) : '';
      } else {
        var pColon = hostPort.lastIndexOf(':');
        if (pColon !== -1) {
          this.hostname = hostPort.slice(0, pColon).toLowerCase();
          this.port = hostPort.slice(pColon + 1);
        } else {
          this.hostname = hostPort.toLowerCase();
          this.port = '';
        }
      }
      this.pathname = m[3] || '/';
      this._search = m[4] || '';
      this.hash = m[5] || '';
      var self = this;
      this.searchParams = new global.URLSearchParams(this._search, function(serialized) {
        self._search = serialized ? ('?' + serialized) : '';
      });
    }
    Object.defineProperty(URL.prototype, 'host', {
      get: function() { return this.port ? (this.hostname + ':' + this.port) : this.hostname; },
      enumerable: true
    });
    Object.defineProperty(URL.prototype, 'origin', {
      get: function() { return this.protocol + '//' + this.host; },
      enumerable: true
    });
    Object.defineProperty(URL.prototype, 'search', {
      get: function() { return this._search; },
      set: function(v) {
        var s = String(v || '');
        this._search = s && s.charAt(0) !== '?' ? ('?' + s) : s;
        var self = this;
        this.searchParams = new global.URLSearchParams(this._search, function(serialized) {
          self._search = serialized ? ('?' + serialized) : '';
        });
      },
      enumerable: true
    });
    Object.defineProperty(URL.prototype, 'href', {
      get: function() {
        var auth = this.username ? (this.username + (this.password ? ':' + this.password : '') + '@') : '';
        return this.protocol + '//' + auth + this.host + this.pathname + this._search + this.hash;
      },
      enumerable: true
    });
    URL.prototype.toString = function() { return this.href; };
    URL.prototype.toJSON = function() { return this.href; };
    global.URL = URL;
  }

  // structuredClone
  if (typeof global.structuredClone === 'undefined') {
    function cloneInner(value, seen) {
      if (value === null || typeof value !== 'object') return value;
      if (seen.has(value)) return seen.get(value);
      if (value instanceof Date) return new Date(value.getTime());
      if (value instanceof RegExp) return new RegExp(value.source, value.flags);
      if (value instanceof ArrayBuffer) return value.slice(0);
      if (ArrayBuffer.isView(value)) {
        return new value.constructor(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength));
      }
      if (value instanceof Map) {
        var m = new Map();
        seen.set(value, m);
        value.forEach(function(v, k) { m.set(cloneInner(k, seen), cloneInner(v, seen)); });
        return m;
      }
      if (value instanceof Set) {
        var s = new Set();
        seen.set(value, s);
        value.forEach(function(v) { s.add(cloneInner(v, seen)); });
        return s;
      }
      if (Array.isArray(value)) {
        var arr = new Array(value.length);
        seen.set(value, arr);
        for (var i = 0; i < value.length; i++) {
          arr[i] = cloneInner(value[i], seen);
        }
        return arr;
      }
      var obj = {};
      seen.set(value, obj);
      var keys = Object.keys(value);
      for (var k = 0; k < keys.length; k++) {
        obj[keys[k]] = cloneInner(value[keys[k]], seen);
      }
      return obj;
    }
    global.structuredClone = function structuredClone(value) {
      return cloneInner(value, new WeakMap());
    };
  }
})(globalThis);
"#;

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

#[derive(Default)]
struct LogBuffer {
    lines: Vec<String>,
    total_bytes: usize,
}

/// Sandboxed QuickJS-NG [`ScriptEngine`] executing `main(config, profileName)` in a fresh
/// short-lived runtime per invocation with strict memory, stack, console byte-budget, and
/// wall-clock timeout limits.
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

        let logs = Arc::new(Mutex::new(LogBuffer::default()));
        let logs_ref = Arc::clone(&logs);
        let max_logs = limits.max_log_entries;

        let eval_result: Result<serde_json::Value, CompileDiagnostic> = context.with(|ctx| {
            ctx.eval::<(), _>(SANDBOX_PRELUDE_JS).map_err(|err| {
                extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
            })?;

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
            let js_config_fallback = js_config.clone();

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

            // Like CVR/CFW community scripts, returning `undefined` falls back to the mutated
            // `config` object passed into `main(config, profileName)`.
            if result_val.is_undefined() {
                result_val = js_config_fallback;
            }

            let is_plain_fn: Function<'_> =
                globals.get("__verve_is_plain_object").map_err(|err| {
                    extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
                })?;
            let is_plain: bool = is_plain_fn.call((result_val.clone(),)).map_err(|err| {
                extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
            })?;
            if !is_plain {
                return Err(CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message: format!(
                        "`main(config, profileName)` must return a plain object, found {}",
                        describe_non_plain_type(&ctx, &result_val)
                    ),
                });
            }

            let stringify_fn: Function<'_> =
                globals.get("__verve_stringify_safe").map_err(|err| {
                    extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
                })?;
            let serialized: Option<String> = stringify_fn.call((result_val,)).map_err(|err| {
                extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
            })?;

            let Some(json_str) = serialized else {
                return Err(CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message: "`main(config, profileName)` returned a non-JSON-serializable value"
                        .into(),
                });
            };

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

        let captured_logs = logs
            .lock()
            .map(|guard| guard.lines.clone())
            .unwrap_or_default();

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

fn describe_non_plain_type<'js>(ctx: &Ctx<'js>, val: &Value<'js>) -> String {
    if val.is_null() {
        return "null".to_owned();
    }
    if let Ok(to_string_fn) =
        ctx.eval::<Function<'js>, _>("(v) => Object.prototype.toString.call(v)")
        && let Ok(tag) = to_string_fn.call::<_, String>((val.clone(),))
    {
        return tag;
    }
    val.type_name().to_owned()
}

fn install_console<'js>(
    ctx: &Ctx<'js>,
    logs: Arc<Mutex<LogBuffer>>,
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
                {
                    let Ok(guard) = logs_slot.lock() else {
                        return Ok(());
                    };
                    if guard.lines.len() >= max_logs
                        || guard.total_bytes >= MAX_SCRIPT_LOG_TOTAL_BYTES
                    {
                        return Ok(());
                    }
                }

                let mut line = String::from(prefix);
                for (idx, arg) in args.0.into_iter().enumerate() {
                    if line.len() >= MAX_SCRIPT_LOG_LINE_BYTES {
                        break;
                    }
                    if idx > 0 {
                        line.push(' ');
                    }
                    let remaining = MAX_SCRIPT_LOG_LINE_BYTES.saturating_sub(line.len());
                    let piece = format_js_value(&ctx, arg, remaining);
                    line.push_str(&piece);
                }
                truncate_utf8_in_place(&mut line, MAX_SCRIPT_LOG_LINE_BYTES);

                if let Ok(mut guard) = logs_slot.lock()
                    && guard.lines.len() < max_logs
                    && guard.total_bytes < MAX_SCRIPT_LOG_TOTAL_BYTES
                {
                    let budget = MAX_SCRIPT_LOG_TOTAL_BYTES.saturating_sub(guard.total_bytes);
                    if line.len() > budget {
                        truncate_utf8_in_place(&mut line, budget);
                    }
                    guard.total_bytes = guard.total_bytes.saturating_add(line.len());
                    guard.lines.push(line);
                }
                Ok(())
            },
        )?;
        console.set(method_name, func)?;
    }

    ctx.globals().set("console", console)?;
    Ok(())
}

fn truncate_utf8_in_place(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    const SUFFIX: &str = "... [truncated]";
    if max_bytes <= SUFFIX.len() {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        return;
    }
    let mut end = max_bytes - SUFFIX.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(SUFFIX);
}

fn format_js_value<'js>(ctx: &Ctx<'js>, val: Value<'js>, max_chars: usize) -> String {
    if let Ok(format_fn) = ctx.globals().get::<_, Function<'js>>("__verve_format_arg")
        && let Ok(rendered) = format_fn.call::<_, String>((val.clone(), max_chars as u32))
    {
        return rendered;
    }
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

        let text = format_js_value(ctx, caught, MAX_SCRIPT_LOG_LINE_BYTES);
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
