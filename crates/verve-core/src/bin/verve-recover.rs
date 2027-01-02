//! NSIS-only proxy restoration. No desktop, database, kernel or service startup.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use verve_config::{ConfigManager, instance_app_id};
    use verve_sys::{OsSystemProxyBackend, SingleInstanceGuard, SystemProxyManager};

    let _guard =
        SingleInstanceGuard::try_acquire(instance_app_id())?.ok_or("Verve is still running")?;
    let data = ConfigManager::default_data_dir().ok_or("missing default data directory")?;
    SystemProxyManager::<OsSystemProxyBackend>::new(data.join("runtime"))
        .recover_for_maintenance()?;
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
