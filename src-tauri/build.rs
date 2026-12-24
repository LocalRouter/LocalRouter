// Build script for LocalRouter
//
// Catalog generation has been moved to crates/lr-catalog/build.rs

fn main() {
    println!("cargo:rustc-check-cfg=cfg(desktop)");
    println!("cargo:rustc-check-cfg=cfg(mobile)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if ["android", "ios"].contains(&os.as_str()) {
        // Only the library is used there. `src-mobile` builds the app.
        println!("cargo:rustc-cfg=mobile");
        return;
    }
    // Run Tauri build
    tauri_build::build()
}
