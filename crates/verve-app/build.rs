//! Embeds the Verve Windows application icon (resource ID `1`, loaded automatically by GPUI for
//! window/taskbar chrome) and PE version metadata into `verve-app.exe`.

fn main() {
    println!("cargo:rerun-if-changed=../../packaging/windows/verve.ico");

    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("../../packaging/windows/verve.ico", "1");
        res.set("ProductName", "Verve");
        res.set("FileDescription", "Verve Desktop Proxy Client");
        res.set("OriginalFilename", "verve-app.exe");
        if let Err(err) = res.compile() {
            panic!("failed to embed Windows resources for verve-app: {err}");
        }
    }
}
