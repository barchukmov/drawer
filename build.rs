// Embeds drawer's icon (resource 1), so Explorer, the taskbar and the
// settings window show the same logo as the tray. No manifest here: GPUI
// already embeds one (Common Controls v6, per-monitor DPI).
fn main() {
    println!("cargo:rerun-if-changed=assets/drawer.rc");
    println!("cargo:rerun-if-changed=assets/drawer.ico");
    embed_resource::compile("assets/drawer.rc", embed_resource::NONE).manifest_optional().unwrap();
}
