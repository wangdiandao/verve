//! Resolve the primary physical adapter to its Network List Manager profile.

use windows::{
    Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        Networking::NetworkListManager::{INetworkListManager, NetworkListManager},
        System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
        },
    },
    core::{GUID, Result},
};
use windows_sys::Win32::{
    Foundation::ERROR_SUCCESS,
    NetworkManagement::{
        IpHelper::{ConvertInterfaceLuidToGuid, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211},
        Ndis::NET_LUID_LH,
    },
};

use super::{
    PrimaryOutboundFingerprintCandidate, primary_outbound_candidates,
    select_primary_outbound_fingerprint,
};
use crate::{LocalNetworkId, NetworkIdentity, NetworkInterfaceKind};

pub(crate) fn current_network() -> NetworkIdentity {
    let Some(candidates) = primary_outbound_candidates() else {
        return NetworkIdentity::Unavailable;
    };
    resolve(&candidates, read_profile)
}

fn resolve(
    candidates: &[PrimaryOutboundFingerprintCandidate],
    lookup: impl FnOnce(u64, NetworkInterfaceKind) -> NetworkIdentity,
) -> NetworkIdentity {
    let primary = select_primary_outbound_fingerprint(candidates.iter().copied());
    let Some(luid) = primary
        .ipv4
        .map(|v| v.luid)
        .or_else(|| primary.ipv6.map(|v| v.luid))
    else {
        return NetworkIdentity::Offline;
    };
    // The monitor keeps the first minimum per address family. Reversing the
    // order exposes a tied minimum without changing the monitor's behavior.
    if primary.ipv6.is_some_and(|v| v.luid != luid)
        || primary != select_primary_outbound_fingerprint(candidates.iter().rev().copied())
    {
        return NetworkIdentity::Ambiguous;
    }
    let Some(adapter) = candidates.iter().find(|a| a.luid == luid) else {
        return NetworkIdentity::Unavailable;
    };
    let kind = match adapter.if_type {
        IF_TYPE_ETHERNET_CSMACD => NetworkInterfaceKind::Ethernet,
        IF_TYPE_IEEE80211 => NetworkInterfaceKind::Wifi,
        _ => NetworkInterfaceKind::Other,
    };
    lookup(luid, kind)
}

fn read_profile(luid: u64, kind: NetworkInterfaceKind) -> NetworkIdentity {
    let mut adapter = windows_sys::core::GUID::from_u128(0);
    // SAFETY: Both the input LUID and output GUID live through the call.
    if unsafe { ConvertInterfaceLuidToGuid(&NET_LUID_LH { Value: luid }, &mut adapter) }
        != ERROR_SUCCESS
    {
        return NetworkIdentity::Unavailable;
    }
    let adapter = GUID::from_values(adapter.data1, adapter.data2, adapter.data3, adapter.data4);
    // SAFETY: A successful initialization is balanced on this thread after
    // the nested call releases its COM objects. An existing STA stays intact.
    let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if status.is_err() && status != RPC_E_CHANGED_MODE {
        return NetworkIdentity::Unavailable;
    }
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: Only constructed on S_OK or S_FALSE on this thread.
            unsafe { CoUninitialize() }
        }
    }
    let _apartment = if status.is_ok() {
        Some(Apartment)
    } else {
        None
    };
    connected_profiles(adapter, kind).unwrap_or(NetworkIdentity::Unavailable)
}

fn connected_profiles(adapter: GUID, kind: NetworkInterfaceKind) -> Result<NetworkIdentity> {
    // SAFETY: COM is initialized and all interface references stay on this thread.
    let manager: INetworkListManager =
        unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)? };
    // SAFETY: The manager remains alive throughout enumeration.
    let connections = unsafe { manager.GetNetworkConnections()? };
    let mut profiles = Vec::new();
    loop {
        let mut slot = [None];
        let mut fetched = 0;
        // SAFETY: One initialized output slot and a valid count pointer are provided.
        unsafe { connections.Next(&mut slot, Some(&mut fetched))? };
        if fetched == 0 {
            break;
        }
        let Some(connection) = slot[0].take() else {
            return Ok(NetworkIdentity::Unavailable);
        };
        // SAFETY: The connection and returned network are live COM references.
        unsafe {
            if connection.GetAdapterId()? != adapter || !connection.IsConnected()?.as_bool() {
                continue;
            }
            profiles.push(connection.GetNetwork()?.GetNetworkId()?.to_u128());
        }
    }
    Ok(classify(&profiles, kind))
}

fn classify(profiles: &[u128], kind: NetworkInterfaceKind) -> NetworkIdentity {
    let Some((&first, rest)) = profiles.split_first() else {
        return NetworkIdentity::Unavailable;
    };
    if profiles.contains(&0) {
        return NetworkIdentity::Unavailable;
    }
    if rest.iter().any(|&raw| raw != first) {
        return NetworkIdentity::Ambiguous;
    }
    LocalNetworkId::from_u128(first).map_or(NetworkIdentity::Unavailable, |id| {
        NetworkIdentity::Connected { id, kind }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NetworkIdentityBackend, OsNetworkIdentityBackend};
    use std::net::Ipv4Addr;

    fn wifi(luid: u64, metric: u32) -> PrimaryOutboundFingerprintCandidate {
        PrimaryOutboundFingerprintCandidate {
            luid,
            if_type: IF_TYPE_IEEE80211,
            ipv4_metric: metric,
            ipv4: Some((Ipv4Addr::new(192, 168, 1, 2), Ipv4Addr::new(192, 168, 1, 1))),
            ipv6_metric: metric,
            ipv6: Some(([0x20, 1, 0xd, 0xb8, 0, 0, 0, 1], "fe80::1".parse().unwrap())),
        }
    }

    #[test]
    fn no_route_and_ambiguous_routes_skip_lookup() {
        let no_lookup = |_, _| panic!("unexpected profile lookup");
        assert_eq!(resolve(&[], no_lookup), NetworkIdentity::Offline);
        let a = wifi(1, 5);
        let mut b = wifi(2, 5);
        assert_eq!(resolve(&[a, b], no_lookup), NetworkIdentity::Ambiguous);
        b.ipv4_metric = 10;
        assert_eq!(resolve(&[a, b], no_lookup), NetworkIdentity::Ambiguous);
        b.ipv6_metric = 1;
        assert_eq!(resolve(&[a, b], no_lookup), NetworkIdentity::Ambiguous);
    }

    #[test]
    fn lower_metric_ethernet_wins_and_ipv6_only_wifi_is_supported() {
        let mut wired = wifi(1, 5);
        wired.if_type = IF_TYPE_ETHERNET_CSMACD;
        let mut wireless = wifi(2, 10);
        let lookup = |luid: u64, kind| classify(&[u128::from(luid)], kind);
        assert_eq!(
            resolve(&[wireless, wired], lookup),
            classify(&[1], NetworkInterfaceKind::Ethernet)
        );
        wireless.ipv4 = None;
        assert_eq!(
            resolve(&[wireless], lookup),
            classify(&[2], NetworkInterfaceKind::Wifi)
        );
    }

    #[test]
    fn same_named_wifi_on_same_adapter_uses_only_profile_key() {
        let route = wifi(1, 5);
        let read = |profiles: &[u128]| resolve(&[route], |_, kind| classify(profiles, kind));
        let first = read(&[123]);
        assert!(matches!(
            first,
            NetworkIdentity::Connected {
                kind: NetworkInterfaceKind::Wifi,
                ..
            }
        ));
        assert_eq!(first, read(&[123, 123]));
        assert_ne!(first, read(&[456]));
        assert_eq!(read(&[123, 456]), NetworkIdentity::Ambiguous);
        assert_eq!(read(&[]), NetworkIdentity::Unavailable);
        assert_eq!(read(&[123, 0]), NetworkIdentity::Unavailable);
    }

    #[test]
    #[ignore = "requires a stable connected Windows host"]
    fn live_network_identity_is_stable() {
        let backend: &dyn NetworkIdentityBackend = &OsNetworkIdentityBackend;
        let result = backend.current_network();
        assert!(
            matches!(result, NetworkIdentity::Connected { .. }),
            "{result:?}"
        );
        assert_eq!(backend.current_network(), result);
    }
}
