use std::path::PathBuf;

fn main() {
    let manifest_path = PathBuf::from("../../app.manifest");
    let ico_path = PathBuf::from("../../assets/app.ico");
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());

    let canonical_ico = ico_path.canonicalize().unwrap_or(ico_path);
    let attrs = tauri_build::Attributes::new().windows_attributes(
        tauri_build::WindowsAttributes::new()
            .window_icon_path(canonical_ico)
            .app_manifest(include_str!("../../app.manifest")),
    );

    tauri_build::try_build(attrs).expect("failed to run tauri-build");
}
