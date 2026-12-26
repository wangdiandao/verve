//! Device-local identity of the primary physical network.

use std::{fmt, num::NonZeroU128};

/// Opaque local network profile key. Keep this value out of logs and exports.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct LocalNetworkId(NonZeroU128);

impl LocalNetworkId {
    /// A zero GUID does not identify a profile.
    pub fn from_u128(value: u128) -> Option<Self> {
        NonZeroU128::new(value).map(Self)
    }

    /// Returns the profile key for local persistence.
    pub fn as_u128(self) -> u128 {
        self.0.get()
    }
}

impl fmt::Debug for LocalNetworkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalNetworkId([redacted])")
    }
}

/// Physical interface carrying the primary route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkInterfaceKind {
    /// Wireless LAN.
    Wifi,
    /// Wired LAN.
    Ethernet,
    /// Another physical medium.
    Other,
}

/// Result of a single read of the current physical network.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkIdentity {
    /// A unique local profile is associated with the primary adapter.
    Connected {
        /// Device-local network profile.
        id: LocalNetworkId,
        /// Physical adapter type.
        kind: NetworkInterfaceKind,
    },
    /// No usable primary physical route.
    Offline,
    /// Multiple primary adapters or profiles.
    Ambiguous,
    /// The system failed to supply a usable identity.
    Unavailable,
}

/// Read-only network identity source.
pub trait NetworkIdentityBackend: Send + Sync {
    /// Blocking query intended for a worker thread.
    fn current_network(&self) -> NetworkIdentity;
}

/// Queries the local operating system.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsNetworkIdentityBackend;

impl NetworkIdentityBackend for OsNetworkIdentityBackend {
    fn current_network(&self) -> NetworkIdentity {
        #[cfg(windows)]
        {
            crate::platform::netinfo::network_identity::current_network()
        }
        #[cfg(not(windows))]
        {
            NetworkIdentity::Unavailable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_profile_is_nonzero_and_redacted() {
        assert_eq!(LocalNetworkId::from_u128(0), None);
        let id = LocalNetworkId::from_u128(12345).unwrap();
        assert_eq!(id.as_u128(), 12345);
        let result = NetworkIdentity::Connected {
            id,
            kind: NetworkInterfaceKind::Wifi,
        };
        assert_eq!(
            format!("{result:?}"),
            "Connected { id: LocalNetworkId([redacted]), kind: Wifi }"
        );
    }
}
