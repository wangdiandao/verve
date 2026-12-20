use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::function::Rest;
use rquickjs::{Context, Ctx, Function, Object, Runtime, Value};
use serde::{Deserialize, Serialize};

use crate::CompileDiagnostic;

const QUICKJS_MAX_STACK_SIZE: usize = 1024 * 1024;
const MAX_CONSOLE_GROUP_DEPTH: usize = 16;
const MAX_CONSOLE_TIMERS: usize = 128;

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

  global.__verve_is_plain_object = function(v) {
    return v !== null && typeof v === 'object' && Object.prototype.toString.call(v) === '[object Object]';
  };

  global.__verve_to_bool = function(v) {
    return Boolean(v);
  };

  // CommonJS-style export container for community scripts (`module.exports = fn` / `exports.main = fn`).
  if (typeof global.module === 'undefined') {
    global.module = { exports: {} };
  }
  if (typeof global.exports === 'undefined') {
    global.exports = global.module.exports;
  }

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

  global.__verve_format_table = function(data, columns, maxLen) {
    if (data === null || typeof data !== 'object') {
      return global.__verve_format_arg(data, maxLen);
    }
    var entries = [];
    var isArray = Array.isArray(data);
    var maxRows = 64;
    if (isArray) {
      if (data.length === 0) return '[]';
      var rowLimit = Math.min(data.length, maxRows);
      for (var i = 0; i < rowLimit; i++) {
        entries.push([String(i), data[i]]);
      }
    } else {
      var keys = Object.keys(data);
      if (keys.length === 0) return '{}';
      var keyLimit = Math.min(keys.length, maxRows);
      for (var k = 0; k < keyLimit; k++) {
        entries.push([keys[k], data[keys[k]]]);
      }
    }

    var cols = [];
    var hasObjectRow = false;
    for (var r = 0; r < entries.length; r++) {
      var rowVal = entries[r][1];
      if (rowVal !== null && typeof rowVal === 'object') {
        hasObjectRow = true;
        break;
      }
    }
    if (Array.isArray(columns) && columns.length > 0) {
      for (var c = 0; c < columns.length && cols.length < 32; c++) {
        var cname = String(columns[c]);
        if (cols.indexOf(cname) === -1) cols.push(cname);
      }
    } else if (hasObjectRow) {
      for (var r2 = 0; r2 < entries.length && cols.length < 32; r2++) {
        var rv = entries[r2][1];
        if (rv !== null && typeof rv === 'object') {
          var rkeys = Object.keys(rv);
          for (var rk = 0; rk < rkeys.length && cols.length < 32; rk++) {
            if (cols.indexOf(rkeys[rk]) === -1) cols.push(rkeys[rk]);
          }
        }
      }
    }

    var lines = [];
    var totalLen = 0;
    var header = hasObjectRow && cols.length > 0
      ? ('(index) | ' + cols.join(' | '))
      : '(index) | Values';
    lines.push(header);
    totalLen += header.length + 1;

    for (var idx = 0; idx < entries.length; idx++) {
      var label = entries[idx][0];
      var val = entries[idx][1];
      var line;
      if (hasObjectRow && cols.length > 0) {
        var cells = [];
        for (var ci = 0; ci < cols.length; ci++) {
          var cell = (val !== null && typeof val === 'object' && Object.prototype.hasOwnProperty.call(val, cols[ci]))
            ? global.__verve_format_arg(val[cols[ci]], 128)
            : '';
          cells.push(cell);
        }
        line = label + ' | ' + cells.join(' | ');
      } else {
        line = label + ' | ' + global.__verve_format_arg(val, 256);
      }
      lines.push(line);
      totalLen += line.length + 1;
      if (totalLen >= maxLen) break;
    }

    var totalRows = isArray ? data.length : Object.keys(data).length;
    if (totalRows > entries.length && totalLen < maxLen) {
      lines.push('... (' + (totalRows - entries.length) + ' more rows)');
    }
    var joined = lines.join('\n');
    if (joined.length > maxLen) {
      joined = joined.slice(0, maxLen) + '... [truncated]';
    }
    return sanitizeLoneSurrogates(joined);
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
        } else if (b0 >= 0xC2 && b0 <= 0xDF) {
          if (i < bytes.length && (bytes[i] & 0xC0) === 0x80) {
            var b1 = bytes[i++];
            out += String.fromCharCode(((b0 & 0x1F) << 6) | (b1 & 0x3F));
          } else {
            out += '\uFFFD';
          }
        } else if (b0 >= 0xE0 && b0 <= 0xEF) {
          var b1Min3 = b0 === 0xE0 ? 0xA0 : 0x80;
          var b1Max3 = b0 === 0xED ? 0x9F : 0xBF;
          if (i < bytes.length && bytes[i] >= b1Min3 && bytes[i] <= b1Max3) {
            var b1e = bytes[i++];
            if (i < bytes.length && (bytes[i] & 0xC0) === 0x80) {
              var b2e = bytes[i++];
              out += String.fromCharCode(((b0 & 0x0F) << 12) | ((b1e & 0x3F) << 6) | (b2e & 0x3F));
            } else {
              out += '\uFFFD';
            }
          } else {
            out += '\uFFFD';
          }
        } else if (b0 >= 0xF0 && b0 <= 0xF4) {
          var b1Min4 = b0 === 0xF0 ? 0x90 : 0x80;
          var b1Max4 = b0 === 0xF4 ? 0x8F : 0xBF;
          if (i < bytes.length && bytes[i] >= b1Min4 && bytes[i] <= b1Max4) {
            var b1f = bytes[i++];
            if (i < bytes.length && (bytes[i] & 0xC0) === 0x80) {
              var b2f = bytes[i++];
              if (i < bytes.length && (bytes[i] & 0xC0) === 0x80) {
                var b3f = bytes[i++];
                var cp = ((b0 & 0x07) << 18) | ((b1f & 0x3F) << 12) | ((b2f & 0x3F) << 6) | (b3f & 0x3F);
                cp -= 0x10000;
                out += String.fromCharCode(0xD800 + (cp >> 10), 0xDC00 + (cp & 0x3FF));
              } else {
                out += '\uFFFD';
              }
            } else {
              out += '\uFFFD';
            }
          } else {
            out += '\uFFFD';
          }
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
    URL.canParse = function canParse(input, base) {
      try {
        new URL(input, base);
        return true;
      } catch (_) {
        return false;
      }
    };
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
            memory_limit_bytes: 64 * 1024 * 1024,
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
    group_depth: usize,
    timers: HashMap<String, Instant>,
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

        let exec_start = Instant::now();
        let deadline = exec_start + limits.timeout;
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

            install_performance(&ctx, exec_start).map_err(|err| {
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
            let main_fn = resolve_main_function(
                &ctx,
                &globals,
                timed_out.load(Ordering::Relaxed),
                limits.timeout,
            )?;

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

            let serialized = ctx
                .json_stringify(result_val)
                .map_err(|err| {
                    extract_js_error(&ctx, err, timed_out.load(Ordering::Relaxed), limits.timeout)
                })?
                .map(|raw| raw.to_string())
                .transpose()
                .map_err(|err| {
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

            let sanitized_json = sanitize_json_lone_surrogates(&json_str);
            let parsed: serde_json::Value =
                serde_json::from_str(sanitized_json.as_ref()).map_err(|err| CompileDiagnostic {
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

fn resolve_main_function<'js>(
    ctx: &Ctx<'js>,
    globals: &Object<'js>,
    timed_out: bool,
    timeout: Duration,
) -> Result<Function<'js>, CompileDiagnostic> {
    let global_main: Value<'js> = globals
        .get("main")
        .map_err(|err| extract_js_error(ctx, err, timed_out, timeout))?;
    if let Some(main_fn) = global_main.into_function() {
        return Ok(main_fn);
    }

    let module_val: Value<'js> = globals
        .get("module")
        .map_err(|err| extract_js_error(ctx, err, timed_out, timeout))?;
    if let Some(module_obj) = module_val.as_object() {
        let exports_val: Value<'js> = module_obj
            .get("exports")
            .map_err(|err| extract_js_error(ctx, err, timed_out, timeout))?;
        if let Some(exports_fn) = exports_val.clone().into_function() {
            return Ok(exports_fn);
        }
        if let Some(exports_obj) = exports_val.as_object() {
            let exported_main: Value<'js> = exports_obj
                .get("main")
                .map_err(|err| extract_js_error(ctx, err, timed_out, timeout))?;
            if let Some(main_fn) = exported_main.into_function() {
                return Ok(main_fn);
            }

            let exported_parse: Value<'js> = exports_obj
                .get("parse")
                .map_err(|err| extract_js_error(ctx, err, timed_out, timeout))?;
            if exported_parse.into_function().is_some() {
                return Err(CompileDiagnostic {
                    stage: String::new(),
                    line: None,
                    column: None,
                    message:
                        "Clash for Windows `module.exports.parse(raw, { yaml, axios, notify })` \
                              scripts are not compatible with Verve; migrate to \
                              `function main(config, profileName) { ... return config; }` \
                              (or `module.exports = function(config, profileName) { ... }`)"
                            .into(),
                });
            }
        }
    }

    Err(CompileDiagnostic {
        stage: String::new(),
        line: None,
        column: None,
        message: "script must define a function `main(config, profileName)` \
                  (globally or via `module.exports`)"
            .into(),
    })
}

/// Replaces any unpaired UTF-16 surrogate JSON escape sequences (`\ud800`–`\udfff`) inside JSON
/// string literals with `\ufffd` in a single pass while preserving valid surrogate pairs and
/// escaped backslashes (`\\ud800`). Returns `Cow::Borrowed` without allocating when no lone
/// surrogate escape is present.
fn sanitize_json_lone_surrogates(json: &str) -> Cow<'_, str> {
    if !json.contains("\\u") {
        return Cow::Borrowed(json);
    }

    let bytes = json.as_bytes();
    let mut in_string = false;
    let mut i = 0;
    let mut last_copied = 0;
    let mut out: Option<String> = None;

    while i < bytes.len() {
        if !in_string {
            if bytes[i] == b'"' {
                in_string = true;
            }
            i += 1;
            continue;
        }

        match bytes[i] {
            b'"' => {
                in_string = false;
                i += 1;
            }
            b'\\' => {
                if i + 1 >= bytes.len() {
                    i += 1;
                    continue;
                }
                if bytes[i + 1] == b'u'
                    && i + 6 <= bytes.len()
                    && let Some(code) = parse_hex4(&bytes[i + 2..i + 6])
                {
                    if (0xD800..=0xDBFF).contains(&code) {
                        if i + 12 <= bytes.len()
                            && bytes[i + 6] == b'\\'
                            && bytes[i + 7] == b'u'
                            && let Some(low) = parse_hex4(&bytes[i + 8..i + 12])
                            && (0xDC00..=0xDFFF).contains(&low)
                        {
                            i += 12;
                            continue;
                        }
                        let buf = out.get_or_insert_with(|| String::with_capacity(json.len()));
                        buf.push_str(&json[last_copied..i]);
                        buf.push_str("\\ufffd");
                        i += 6;
                        last_copied = i;
                        continue;
                    }
                    if (0xDC00..=0xDFFF).contains(&code) {
                        let buf = out.get_or_insert_with(|| String::with_capacity(json.len()));
                        buf.push_str(&json[last_copied..i]);
                        buf.push_str("\\ufffd");
                        i += 6;
                        last_copied = i;
                        continue;
                    }
                    i += 6;
                } else {
                    // Skip any other escape pair (including `\\`, `\"`, `\n`, etc.) so `\\ud800`
                    // is never mistaken for a unicode escape.
                    i += 2;
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&json[last_copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(json),
    }
}

fn parse_hex4(bytes: &[u8]) -> Option<u16> {
    if bytes.len() != 4 {
        return None;
    }
    let mut value = 0u16;
    for &b in bytes {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        value = (value << 4) | u16::from(digit);
    }
    Some(value)
}

fn install_performance<'js>(ctx: &Ctx<'js>, exec_start: Instant) -> rquickjs::Result<()> {
    let performance = Object::new(ctx.clone())?;
    let now_fn = Function::new(ctx.clone(), move || -> f64 {
        exec_start.elapsed().as_secs_f64() * 1000.0
    })?;
    performance.set("now", now_fn)?;
    ctx.globals().set("performance", performance)?;
    Ok(())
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

fn has_log_budget(logs: &Arc<Mutex<LogBuffer>>, max_logs: usize) -> bool {
    if max_logs == 0 {
        return false;
    }
    let Ok(guard) = logs.lock() else {
        return false;
    };
    guard.lines.len() < max_logs && guard.total_bytes < MAX_SCRIPT_LOG_TOTAL_BYTES
}

fn push_console_line(logs: &Arc<Mutex<LogBuffer>>, max_logs: usize, prefix: &str, body: &str) {
    if max_logs == 0 {
        return;
    }
    let Ok(mut guard) = logs.lock() else {
        return;
    };
    if guard.lines.len() >= max_logs || guard.total_bytes >= MAX_SCRIPT_LOG_TOTAL_BYTES {
        return;
    }

    let indent_len = guard.group_depth.saturating_mul(2);
    let mut line = String::with_capacity(
        (prefix.len() + indent_len + body.len()).min(MAX_SCRIPT_LOG_LINE_BYTES),
    );
    line.push_str(prefix);
    for _ in 0..guard.group_depth {
        line.push_str("  ");
    }
    line.push_str(body);
    truncate_utf8_in_place(&mut line, MAX_SCRIPT_LOG_LINE_BYTES);

    let budget = MAX_SCRIPT_LOG_TOTAL_BYTES.saturating_sub(guard.total_bytes);
    if line.len() > budget {
        truncate_utf8_in_place(&mut line, budget);
    }
    guard.total_bytes = guard.total_bytes.saturating_add(line.len());
    guard.lines.push(line);
}

fn format_console_args<'js>(ctx: &Ctx<'js>, args: Vec<Value<'js>>, max_bytes: usize) -> String {
    let mut body = String::new();
    for (idx, arg) in args.into_iter().enumerate() {
        if body.len() >= max_bytes {
            break;
        }
        if idx > 0 {
            body.push(' ');
        }
        let remaining = max_bytes.saturating_sub(body.len());
        let piece = format_js_value(ctx, arg, remaining);
        body.push_str(&piece);
    }
    body
}

fn is_js_truthy<'js>(ctx: &Ctx<'js>, val: &Value<'js>) -> bool {
    if let Some(b) = val.as_bool() {
        return b;
    }
    if val.is_undefined() || val.is_null() {
        return false;
    }
    if let Ok(to_bool) = ctx.globals().get::<_, Function<'js>>("__verve_to_bool")
        && let Ok(result) = to_bool.call::<_, bool>((val.clone(),))
    {
        return result;
    }
    true
}

fn console_timer_label<'js>(ctx: &Ctx<'js>, args: &[Value<'js>]) -> String {
    match args.first() {
        None => "default".to_owned(),
        Some(v) if v.is_undefined() => "default".to_owned(),
        Some(v) => format_js_value(ctx, v.clone(), 256),
    }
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
                if !has_log_budget(&logs_slot, max_logs) {
                    return Ok(());
                }
                let body = format_console_args(
                    &ctx,
                    args.0,
                    MAX_SCRIPT_LOG_LINE_BYTES.saturating_sub(prefix.len()),
                );
                push_console_line(&logs_slot, max_logs, prefix, &body);
                Ok(())
            },
        )?;
        console.set(method_name, func)?;
    }

    // `console.dir(obj, options?)`
    {
        let logs_slot = Arc::clone(&logs);
        let dir_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                if !has_log_budget(&logs_slot, max_logs) {
                    return Ok(());
                }
                let body = match args.0.into_iter().next() {
                    Some(first) => format_js_value(&ctx, first, MAX_SCRIPT_LOG_LINE_BYTES),
                    None => "undefined".to_owned(),
                };
                push_console_line(&logs_slot, max_logs, "", &body);
                Ok(())
            },
        )?;
        console.set("dir", dir_fn)?;
    }

    // `console.table(data, columns?)`
    {
        let logs_slot = Arc::clone(&logs);
        let table_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                if !has_log_budget(&logs_slot, max_logs) {
                    return Ok(());
                }
                let mut iter = args.0.into_iter();
                let data = match iter.next() {
                    Some(val) => val,
                    None => return Ok(()),
                };
                let columns = iter
                    .next()
                    .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
                let rendered = if let Ok(format_table) = ctx
                    .globals()
                    .get::<_, Function<'js>>("__verve_format_table")
                    && let Ok(text) = format_table.call::<_, String>((
                        data.clone(),
                        columns,
                        MAX_SCRIPT_LOG_LINE_BYTES as u32,
                    )) {
                    text
                } else {
                    format_js_value(&ctx, data, MAX_SCRIPT_LOG_LINE_BYTES)
                };
                push_console_line(&logs_slot, max_logs, "", &rendered);
                Ok(())
            },
        )?;
        console.set("table", table_fn)?;
    }

    // `console.assert(condition, ...args)`
    {
        let logs_slot = Arc::clone(&logs);
        let assert_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let mut iter = args.0.into_iter();
                let passed = match iter.next() {
                    Some(cond) => is_js_truthy(&ctx, &cond),
                    None => false,
                };
                if passed || !has_log_budget(&logs_slot, max_logs) {
                    return Ok(());
                }
                let rest: Vec<Value<'js>> = iter.collect();
                let body = if rest.is_empty() {
                    "Assertion failed".to_owned()
                } else {
                    let detail = format_console_args(
                        &ctx,
                        rest,
                        MAX_SCRIPT_LOG_LINE_BYTES
                            .saturating_sub("[error] Assertion failed: ".len()),
                    );
                    format!("Assertion failed: {detail}")
                };
                push_console_line(&logs_slot, max_logs, "[error] ", &body);
                Ok(())
            },
        )?;
        console.set("assert", assert_fn)?;
    }

    // `console.group(...args)` and `console.groupCollapsed(...args)`
    for group_method in ["group", "groupCollapsed"] {
        let logs_slot = Arc::clone(&logs);
        let group_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                if !args.0.is_empty() && has_log_budget(&logs_slot, max_logs) {
                    let body = format_console_args(&ctx, args.0, MAX_SCRIPT_LOG_LINE_BYTES);
                    push_console_line(&logs_slot, max_logs, "", &body);
                }
                if let Ok(mut guard) = logs_slot.lock() {
                    guard.group_depth = (guard.group_depth + 1).min(MAX_CONSOLE_GROUP_DEPTH);
                }
                Ok(())
            },
        )?;
        console.set(group_method, group_fn)?;
    }

    // `console.groupEnd()`
    {
        let logs_slot = Arc::clone(&logs);
        let group_end_fn = Function::new(ctx.clone(), move || -> rquickjs::Result<()> {
            if let Ok(mut guard) = logs_slot.lock() {
                guard.group_depth = guard.group_depth.saturating_sub(1);
            }
            Ok(())
        })?;
        console.set("groupEnd", group_end_fn)?;
    }

    // `console.time(label?)`
    {
        let logs_slot = Arc::clone(&logs);
        let time_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let label = console_timer_label(&ctx, &args.0);
                let already_exists = if let Ok(mut guard) = logs_slot.lock() {
                    if guard.timers.contains_key(&label) {
                        true
                    } else {
                        if guard.timers.len() < MAX_CONSOLE_TIMERS {
                            guard.timers.insert(label.clone(), Instant::now());
                        }
                        false
                    }
                } else {
                    false
                };
                if already_exists {
                    push_console_line(
                        &logs_slot,
                        max_logs,
                        "[warn] ",
                        &format!("Timer '{label}' already exists"),
                    );
                }
                Ok(())
            },
        )?;
        console.set("time", time_fn)?;
    }

    // `console.timeEnd(label?)`
    {
        let logs_slot = Arc::clone(&logs);
        let time_end_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let label = console_timer_label(&ctx, &args.0);
                let elapsed = logs_slot
                    .lock()
                    .ok()
                    .and_then(|mut guard| guard.timers.remove(&label))
                    .map(|started| started.elapsed());
                match elapsed {
                    Some(dur) => {
                        let ms = dur.as_secs_f64() * 1000.0;
                        push_console_line(&logs_slot, max_logs, "", &format!("{label}: {ms:.3}ms"));
                    }
                    None => {
                        push_console_line(
                            &logs_slot,
                            max_logs,
                            "[warn] ",
                            &format!("Timer '{label}' does not exist"),
                        );
                    }
                }
                Ok(())
            },
        )?;
        console.set("timeEnd", time_end_fn)?;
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

            let mut message = match (name.trim(), raw_message.trim()) {
                ("", "") => "JavaScript exception".to_owned(),
                (n, "") => n.to_owned(),
                ("", m) => m.to_owned(),
                (n, m) => format!("{n}: {m}"),
            };

            if name.trim() == "ReferenceError"
                && let Some(hint) = sandbox_reference_error_hint(&raw_message)
            {
                message.push_str(" (");
                message.push_str(hint);
                message.push(')');
            }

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

fn sandbox_reference_error_hint(raw_message: &str) -> Option<&'static str> {
    let prefix = raw_message.trim().strip_suffix(" is not defined")?;
    let ident = prefix
        .trim()
        .trim_matches(|c| matches!(c, '\'' | '"' | '`'));
    match ident {
        "fetch" | "XMLHttpRequest" | "WebSocket" => {
            Some("network APIs are unavailable in the offline script sandbox")
        }
        "require" => Some(
            "module imports (`require`) and filesystem access are unavailable in the script sandbox",
        ),
        "setTimeout" | "setInterval" | "setImmediate" => {
            Some("timers are unavailable in the synchronous script sandbox")
        }
        _ => None,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_json_lone_surrogates_is_zero_copy_when_clean_and_preserves_valid_pairs() {
        let plain = r#"{"rules":["DOMAIN,example.com,DIRECT"]}"#;
        assert!(matches!(
            sanitize_json_lone_surrogates(plain),
            Cow::Borrowed(_)
        ));

        let valid_pair = r#"{"emoji":"\ud83d\ude80","escaped":"\\ud800","bmp":"\u4e2d"}"#;
        assert!(matches!(
            sanitize_json_lone_surrogates(valid_pair),
            Cow::Borrowed(_)
        ));
        let parsed: serde_json::Value =
            serde_json::from_str(sanitize_json_lone_surrogates(valid_pair).as_ref()).unwrap();
        assert_eq!(parsed["emoji"], "🚀");
        assert_eq!(parsed["escaped"], "\\ud800");
        assert_eq!(parsed["bmp"], "中");

        let lone = r#"{"hi":"\ud83d","lo":"\ude80","hi_then_escaped_lo":"\ud83d\\ude80","esc_then_hi":"\\\ud83d","pair_then_hi":"\ud83d\ude80\ud83d"}"#;
        let repaired = sanitize_json_lone_surrogates(lone);
        assert!(matches!(repaired, Cow::Owned(_)));
        let parsed_lone: serde_json::Value = serde_json::from_str(repaired.as_ref()).unwrap();
        assert_eq!(parsed_lone["hi"], "\u{FFFD}");
        assert_eq!(parsed_lone["lo"], "\u{FFFD}");
        assert_eq!(parsed_lone["hi_then_escaped_lo"], "\u{FFFD}\\ude80");
        assert_eq!(parsed_lone["esc_then_hi"], "\\\u{FFFD}");
        assert_eq!(parsed_lone["pair_then_hi"], "🚀\u{FFFD}");
    }
}
