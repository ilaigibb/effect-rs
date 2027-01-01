//! Hands the plugin's permissions to the app's `tauri-build`, as `tauri-plugin`'s build helper
//! does, without building that helper and its dependencies.

use std::path::Path;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let permissions = Path::new(&manifest_dir).join("permissions/default.toml");
    let list = Path::new(&std::env::var("OUT_DIR").unwrap()).join("rsfx-permission-files");
    // A JSON array of paths: Tauri reads it with serde_json.
    let path = permissions
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    std::fs::write(&list, format!("[\"{path}\"]")).unwrap();
    println!("cargo:rerun-if-changed=permissions");
    println!("cargo:PERMISSION_FILES_PATH={}", list.display());

    // The dialog plugin calls `TaskDialogIndirect`, which exists only in Common Controls v6. An
    // app's `tauri-build` asks for it in the app's manifest; our example must too, or Windows
    // refuses to start it. The published crate has no example, and Cargo fails a build script that
    // links one that is not there.
    let has_examples = Path::new(&manifest_dir).join("examples").exists();
    if has_examples && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-examples=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-examples=/MANIFESTDEPENDENCY:type='win32' \
             name='Microsoft.Windows.Common-Controls' version='6.0.0.0' \
             processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
