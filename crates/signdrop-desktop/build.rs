fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    #[cfg(target_os = "windows")]
    {
        // Note: `gpui-pre` already embeds the Windows DPI-aware / asInvoker manifest via `gpui.lib`,
        // so we only embed the application icon and PE version metadata here to avoid duplicate MANIFEST resources.
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon.ico");
        res.set("ProductName", "SignDrop");
        res.set(
            "FileDescription",
            "SignDrop — 100% Offline Smart Signature Desktop Utility",
        );
        res.set("OriginalFilename", "SignDrop.exe");
        res.set("CompanyName", "SignDrop Contributors");
        res.set(
            "LegalCopyright",
            "Copyright (c) 2026 SignDrop Contributors (Apache-2.0)",
        );
        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource compile skipped: {e}");
        }
    }
}
