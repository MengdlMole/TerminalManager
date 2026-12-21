fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=../src-tauri/icons/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let result =
        embed_resource::compile_for("app.rc", ["terminal-manager-native"], embed_resource::NONE);
    // Cross-target cargo check can run without a Windows resource compiler.
    if cfg!(windows) {
        result.manifest_required()
    } else {
        result.manifest_optional()
    }
    .expect("failed to embed the Windows application icon");
}
