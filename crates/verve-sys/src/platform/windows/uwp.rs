//! Windows outbound loopback access for individual AppContainers.
use super::identity::{current_user_sid, sid_string};
use crate::{SysError, elevation::run_elevated};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    ptr,
};
use windows_sys::Win32::{
    NetworkManagement::WindowsFirewall::{
        INET_FIREWALL_APP_CONTAINER, NetworkIsolationEnumAppContainers,
        NetworkIsolationFreeAppContainers, NetworkIsolationGetAppContainerConfig,
    },
    Security::SID_AND_ATTRIBUTES,
    System::{
        Memory::{GetProcessHeap, HeapFree},
        SystemInformation::GetSystemDirectoryW,
    },
};

/// One Windows-reported app identity, scoped to the current account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    sid: String,
    /// Localized display name, or the package family when unavailable.
    pub name: String,
    /// AppContainer name reported by Windows.
    pub family: String,
    /// Whether Windows lists the SID for outbound loopback access.
    pub allowed: bool,
}

impl Container {
    /// Stable identity for revalidation and UI selection.
    pub fn sid(&self) -> &str {
        &self.sid
    }
}

struct Containers(*mut INET_FIREWALL_APP_CONTAINER);
impl Drop for Containers {
    fn drop(&mut self) {
        // SAFETY: This object uniquely owns the successful enumeration.
        unsafe {
            NetworkIsolationFreeAppContainers(self.0);
        }
    }
}

struct Exemptions(*mut SID_AND_ATTRIBUTES, u32);
impl Drop for Exemptions {
    fn drop(&mut self) {
        // SAFETY: NetworkIsolationGetAppContainerConfig allocates each SID and the
        // enclosing array separately on the process heap.
        unsafe {
            let heap = GetProcessHeap();
            for i in 0..self.1 {
                let sid = (*self.0.add(i as usize)).Sid;
                if !sid.is_null() {
                    HeapFree(heap, 0, sid);
                }
            }
            HeapFree(heap, 0, self.0.cast());
        }
    }
}

fn check(status: u32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

fn exemptions() -> io::Result<BTreeSet<String>> {
    let mut count = 0;
    let mut raw = ptr::null_mut();
    // SAFETY: Both out parameters remain live and writable throughout the call.
    check(unsafe { NetworkIsolationGetAppContainerConfig(&raw mut count, &raw mut raw) })?;
    if raw.is_null() {
        return Ok(BTreeSet::new());
    }
    let owned = Exemptions(raw, count);
    // SAFETY: On success the API returns count entries retained by owned.
    let entries = unsafe { std::slice::from_raw_parts(owned.0, count as usize) };
    entries
        .iter()
        .map(|entry| {
            // SAFETY: Each SID belongs to the retained array.
            unsafe { sid_string(entry.Sid) }
        })
        .collect()
}

unsafe fn label(value: *const u16) -> String {
    if value.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: The caller retains the NUL-terminated AppContainer strings.
    unsafe {
        while *value.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(value, len))
    }
}

fn display_name(display: String, family: &str) -> String {
    if !display.starts_with('@') && !display.trim().is_empty() {
        return display;
    }
    // Resolve package resources only. Do not load indirect file paths.
    if let Some((package, resource)) = display.strip_prefix("@{").and_then(|s| s.split_once('?'))
        && !package.is_empty()
        && package
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
        && resource.starts_with("ms-resource:")
    {
        let source = display.encode_utf16().chain([0]).collect::<Vec<_>>();
        let mut text = [0u16; 512];
        // SAFETY: Source is terminated and the output buffer has the specified size.
        let hr = unsafe {
            windows_sys::Win32::UI::Shell::SHLoadIndirectString(
                source.as_ptr(),
                text.as_mut_ptr(),
                text.len() as u32,
                ptr::null(),
            )
        };
        if hr == 0
            && let Some(end) = text.iter().position(|&c| c == 0)
            && end > 0
        {
            return String::from_utf16_lossy(&text[..end]);
        }
    }
    family.to_owned()
}

/// Read-only inventory, without computing binaries or persisting installed app data.
pub fn inventory() -> Result<Vec<Container>, SysError> {
    let user = current_user_sid()?;
    let allowed = exemptions()?;
    let mut count = 0;
    let mut raw = ptr::null_mut();
    // SAFETY: Both out parameters are writable and the returned buffer has one owner.
    check(unsafe { NetworkIsolationEnumAppContainers(0, &raw mut count, &raw mut raw) })?;
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let owned = Containers(raw);
    // SAFETY: The successful enumeration contains count entries, kept live by owned.
    let entries = unsafe { std::slice::from_raw_parts(owned.0, count as usize) };
    let mut apps = BTreeMap::new();
    for entry in entries {
        if entry.appContainerSid.is_null() || entry.userSid.is_null() {
            continue;
        }
        // SAFETY: Windows owns these SID and string fields until owned drops.
        let (sid, family, display) = unsafe {
            if sid_string(entry.userSid.cast())? != user {
                continue;
            }
            (
                sid_string(entry.appContainerSid.cast())?,
                label(entry.appContainerName),
                label(entry.displayName),
            )
        };
        if family.is_empty() || !sid.starts_with("S-1-15-2-") {
            continue;
        }
        let name = display_name(display, &family);
        apps.insert(
            sid.clone(),
            Container {
                allowed: allowed.contains(&sid),
                sid,
                name,
                family,
            },
        );
    }
    let mut result: Vec<_> = apps.into_values().collect();
    result.sort_by_cached_key(|app| app.name.to_lowercase());
    Ok(result)
}

fn utility() -> io::Result<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: The writable buffer has exactly the supplied capacity.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])).join("CheckNetIsolation.exe"))
}

/// Change one freshly enumerated container, refusing stale selections.
/// The command accepts only an OS-generated SID and a fixed operation.
pub fn change(selected: &Container) -> Result<Vec<Container>, SysError> {
    change_with(selected, inventory, |args| {
        Ok(run_elevated(&utility()?, args)?.success())
    })
}

fn change_with(
    selected: &Container,
    mut read: impl FnMut() -> Result<Vec<Container>, SysError>,
    run: impl FnOnce(&[&str]) -> Result<bool, SysError>,
) -> Result<Vec<Container>, SysError> {
    let live = read()?;
    let Some(target) = live.iter().find(|app| *app == selected) else {
        return Err(SysError::Proxy("AppContainer selection changed".into()));
    };
    let op = if target.allowed { "-d" } else { "-a" };
    let arg = format!("-p={}", target.sid);
    let success = run(&["LoopbackExempt", op, &arg])?;
    let updated = read()?;
    if !success
        || !updated
            .iter()
            .any(|app| app.sid == target.sid && app.allowed != target.allowed)
    {
        return Err(SysError::Proxy("loopback change not verified".into()));
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_app_operations_require_fresh_selection_and_verified_readback() {
        let app = Container {
            sid: "S-1-15-2-123".into(),
            name: "Demo".into(),
            family: "Demo_pkg".into(),
            allowed: false,
        };
        let exempt = Container {
            allowed: true,
            ..app.clone()
        };
        for (before, after, op) in [(&app, &exempt, "-a"), (&exempt, &app, "-d")] {
            let mut reads = [before, after].into_iter();
            let result = change_with(
                before,
                || Ok(vec![reads.next().unwrap().clone()]),
                |args| {
                    assert_eq!(args, ["LoopbackExempt", op, "-p=S-1-15-2-123"]);
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(&result[0], after);
        }
        assert!(change_with(&app, || Ok(vec![exempt.clone()]), |_| panic!()).is_err());
        assert!(change_with(&app, || Ok(vec![app.clone()]), |_| Ok(true)).is_err());
        assert!(change_with(&app, || Ok(vec![app.clone()]), |_| Ok(false)).is_err());
    }

    #[test]
    fn windows_inventory_is_read_only_and_unique() {
        let apps = inventory().unwrap();
        assert_eq!(
            apps.iter()
                .map(Container::sid)
                .collect::<BTreeSet<_>>()
                .len(),
            apps.len()
        );
        assert!(
            apps.iter()
                .all(|a| !a.name.is_empty() && a.sid.starts_with("S-1-15-2-"))
        );
        assert!(utility().unwrap().is_absolute());
    }
}
