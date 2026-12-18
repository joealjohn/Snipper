fn main() {
    // The app has to be built first; build.ps1 does both in order.
    let exe = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../target/release/snipper.exe");
    println!("cargo:rerun-if-changed={}", exe.display());
    println!("cargo:rerun-if-changed=../assets");
    if !exe.exists() {
        panic!("build the app first: cargo build --release (or run build.ps1)");
    }
    println!("cargo:rustc-env=SNIPPER_EXE={}", exe.canonicalize().unwrap().display());
    embed_resource::compile("../assets/snipper.rc", embed_resource::NONE).manifest_required().unwrap();
}
