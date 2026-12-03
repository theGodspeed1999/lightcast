// Puts assets/icon.ico into lightcast.exe so Explorer, the taskbar and shortcuts show it.
// If no resource compiler is installed (e.g. the GNU toolchain here), the build still works;
// the window icon is also set at run time from assets/icon.png.
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon.rc");
    #[cfg(windows)]
    let _ = embed_resource::compile("assets/icon.rc", embed_resource::NONE).manifest_optional();
}
