//! Linux system proxy backend supporting KDE Plasma 6 (`kwriteconfig6` / `kreadconfig6`),
//! KDE Plasma 5 (`kwriteconfig5` / `kreadconfig5`), and GNOME (`gsettings` with PAC preservation),
//! falling back to `sysproxy 0.3`.

use std::collections::BTreeMap;
use std::process::Command;

use crate::SysError;
use crate::sysproxy::{SystemProxyState, format_proxy_server, parse_proxy_server};

fn is_kde_desktop() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| std::env::var("DESKTOP_SESSION"))
        .map(|val| {
            let lower = val.to_ascii_lowercase();
            lower.contains("kde") || lower.contains("plasma")
        })
        .unwrap_or(false)
}

fn find_kde_tool(v6: &'static str, v5: &'static str) -> Option<&'static str> {
    [v6, v5].into_iter().find(|&candidate| {
        Command::new(candidate)
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    })
}

fn kde_read_key(tool: &str, key: &str) -> Option<String> {
    let out = Command::new(tool)
        .args([
            "--file",
            "kioslaverc",
            "--group",
            "Proxy Settings",
            "--key",
            key,
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn kde_write_key(tool: &str, key: &str, value: &str) -> Result<(), SysError> {
    let status = Command::new(tool)
        .args([
            "--file",
            "kioslaverc",
            "--group",
            "Proxy Settings",
            "--key",
            key,
            value,
        ])
        .status()
        .map_err(|err| SysError::Proxy(format!("{tool} failed for `{key}`: {err}")))?;
    if !status.success() {
        return Err(SysError::Proxy(format!(
            "{tool} exited with status {status} for `{key}`"
        )));
    }
    Ok(())
}

fn kde_get_detailed(read_tool: &str) -> Result<SystemProxyState, SysError> {
    // KDE ProxyType: 0 = Direct, 1 = Manual, 2 = PAC, 3 = WPAD (AutoDetect), 4 = System env
    let proxy_type = kde_read_key(read_tool, "ProxyType")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    let raw_http = kde_read_key(read_tool, "httpProxy").unwrap_or_default();
    let parsed = parse_proxy_server(&raw_http);
    let bypass = kde_read_key(read_tool, "NoProxyFor").unwrap_or_default();
    let pac =
        kde_read_key(read_tool, "Proxy Config Script").filter(|s| !s.is_empty() && proxy_type == 2);

    Ok(SystemProxyState {
        enable: proxy_type == 1,
        host: parsed.host,
        port: parsed.port,
        bypass,
        raw_server: parsed.raw_server,
        auto_config_url: pac,
        auto_detect: proxy_type == 3,
        connections: BTreeMap::new(),
    })
}

fn kde_apply_detailed(write_tool: &str, state: &SystemProxyState) -> Result<(), SysError> {
    let pac = state
        .auto_config_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let proxy_type = if state.enable {
        "1"
    } else if pac.is_some() {
        "2"
    } else if state.auto_detect {
        "3"
    } else {
        "0"
    };

    kde_write_key(write_tool, "ProxyType", proxy_type)?;
    if state.enable {
        let server = format_proxy_server(state);
        if !server.is_empty() {
            let http_val = if server.contains("://") {
                server.clone()
            } else {
                format!("http://{server}")
            };
            let socks_val = if server.contains("://") {
                server
            } else {
                format!("socks://{server}")
            };
            kde_write_key(write_tool, "httpProxy", &http_val)?;
            kde_write_key(write_tool, "httpsProxy", &http_val)?;
            kde_write_key(write_tool, "socksProxy", &socks_val)?;
        }
        kde_write_key(write_tool, "NoProxyFor", &state.bypass)?;
    } else if let Some(pac_url) = pac {
        kde_write_key(write_tool, "Proxy Config Script", pac_url)?;
    }
    Ok(())
}

fn gsettings_get(key: &str) -> Option<String> {
    let out = Command::new("gsettings")
        .args(["get", "org.gnome.system.proxy", key])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Some(raw.trim_matches('\'').to_owned())
}

pub(crate) fn get_current_detailed() -> Result<SystemProxyState, SysError> {
    if is_kde_desktop()
        && let Some(read_tool) = find_kde_tool("kreadconfig6", "kreadconfig5")
    {
        return kde_get_detailed(read_tool);
    }

    let current =
        sysproxy::Sysproxy::get_system_proxy().map_err(|err| SysError::Proxy(err.to_string()))?;
    let mut state = SystemProxyState {
        enable: current.enable,
        host: current.host,
        port: current.port,
        bypass: current.bypass,
        raw_server: None,
        auto_config_url: None,
        auto_detect: false,
        connections: BTreeMap::new(),
    };

    // Preserve GNOME PAC URL when `org.gnome.system.proxy mode` is `'auto'`.
    if let Some(mode) = gsettings_get("mode")
        && mode == "auto"
    {
        let pac = gsettings_get("autoconfig-url").filter(|s| !s.is_empty());
        state.auto_config_url = pac;
    }
    Ok(state)
}

pub(crate) fn apply_detailed(state: &SystemProxyState) -> Result<(), SysError> {
    if is_kde_desktop()
        && let Some(write_tool) = find_kde_tool("kwriteconfig6", "kwriteconfig5")
    {
        return kde_apply_detailed(write_tool, state);
    }

    let pac = state
        .auto_config_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if !state.enable
        && let Some(pac_url) = pac
    {
        let _ = Command::new("gsettings")
            .args([
                "set",
                "org.gnome.system.proxy",
                "autoconfig-url",
                &format!("'{pac_url}'"),
            ])
            .status();
        let status = Command::new("gsettings")
            .args(["set", "org.gnome.system.proxy", "mode", "'auto'"])
            .status()
            .map_err(|err| SysError::Proxy(format!("gsettings failed: {err}")))?;
        if status.success() {
            return Ok(());
        }
    }

    let target = sysproxy::Sysproxy {
        enable: state.enable,
        host: state.host.clone(),
        port: state.port,
        bypass: state.bypass.clone(),
    };
    target
        .set_system_proxy()
        .map_err(|err| SysError::Proxy(err.to_string()))
}
