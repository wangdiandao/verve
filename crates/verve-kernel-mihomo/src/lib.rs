//! Mihomo kernel adapter over Named Pipe / Unix Domain Socket and CLI preflight.

mod client;
mod discovery;
mod preflight;
mod schema;
mod transport;

pub use client::{
    DEFAULT_PREFLIGHT_TIMEOUT, DEFAULT_RELOAD_TIMEOUT, DEFAULT_REQUEST_TIMEOUT, MihomoKernel,
    MihomoKernelConfig,
};
pub use discovery::{MihomoBinaryResolution, discover_mihomo_binary, resolve_mihomo_binary};
