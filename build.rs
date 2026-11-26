// On Windows, embeds the icon into the .exe (Explorer, taskbar, Alt+Tab).
// Does nothing on other platforms.
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Synology Download Station client");
        res.set("FileDescription", "Synology Download Station client");
        if let Err(e) = res.compile() {
            // A missing icon must not break the build
            println!("cargo:warning=Embedding the icon failed: {}", e);
        }
    }
}
