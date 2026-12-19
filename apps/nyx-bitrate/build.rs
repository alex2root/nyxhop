//! The NyxHop icon into the Windows exe (Explorer, shortcuts, the taskbar before the window opens).
fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/nyxhop.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // no resource compiler on this machine: the exe builds without its icon
        if let Err(e) = embed_resource::compile("app.rc", embed_resource::NONE).manifest_optional() {
            println!("cargo:warning=exe icon left out: {e}");
        }
    }
}
