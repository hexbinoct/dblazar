//! Embeds the app icon (assets/dblazar.ico) into dblazar.exe on Windows.

fn main() {
    println!("cargo:rerun-if-changed=assets/dblazar.rc");
    println!("cargo:rerun-if-changed=assets/dblazar.ico");
    // A missing resource compiler only costs the Explorer icon; the window icon is
    // loaded at runtime either way, so warn instead of failing the build.
    if let Err(e) = embed_resource::compile("assets/dblazar.rc", embed_resource::NONE).manifest_optional() {
        println!("cargo:warning=dblazar.exe icon not embedded: {e}");
    }
}
