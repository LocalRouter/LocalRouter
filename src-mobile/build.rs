fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "android" {
        // Phones with memory pages of 16 KB load no other libraries.
        println!("cargo:rustc-link-arg=-Wl,-z,max-page-size=16384");
        if std::env::var("PROFILE").as_deref() == Ok("release") {
            // The symbols are half of its size.
            println!("cargo:rustc-link-arg=-Wl,--strip-all");
        }
    }
    if ["android", "ios"].contains(&os.as_str()) {
        tauri_build::build();
    }
}
