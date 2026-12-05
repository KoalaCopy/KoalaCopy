fn main() {
    // Remove stale Windows resource archive before `llvm-ar` updates it in-place
    if let Ok(out_dir) = std::env::var("OUT_DIR") {
        let _ = std::fs::remove_file(std::path::Path::new(&out_dir).join("libresource.a"));
    }
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=icons/icon.png");
    println!("cargo:rerun-if-changed=icons/128x128.png");
    println!("cargo:rerun-if-changed=icons/32x32.png");
    tauri_build::build()
}
