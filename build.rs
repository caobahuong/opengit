// Embeds the app icon into the Windows executable (shown in Explorer and the taskbar).
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/icon.ico");
        if let Err(error) = resource.compile() {
            println!("cargo:warning=could not embed the exe icon: {error}");
        }
    }
    println!("cargo:rerun-if-changed=assets/icon.ico");
}
