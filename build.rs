//! Embeds the app icon and version details in the Windows executable, so Explorer, shortcuts
//! and pinned taskbar entries show the Batch Mover icon (assets/logo/design-note.md).
//! The running window sets its own icon at startup (`ui::icon`).

const ICON: &str = "assets/logo/icon/batch-mover.ico";

fn main() {
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon(ICON)
        .set("ProductName", "Batch Mover")
        .set("FileDescription", "Batch Mover");
    if let Err(error) = resource.compile() {
        panic!("could not embed the Windows icon resource: {error}");
    }
}
