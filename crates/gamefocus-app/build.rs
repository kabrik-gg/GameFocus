use std::path::PathBuf;

fn main() {
    let manifest_path = PathBuf::from("../../app.manifest");
    let ico_path = PathBuf::from("../../assets/app.ico");
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());
    println!("cargo:rerun-if-env-changed=GAMEFOCUS_VERSION");

    let app_ver = std::env::var("GAMEFOCUS_VERSION")
        .ok()
        .map(|s| s.trim().trim_start_matches(['v', 'V']).to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    println!("cargo:rustc-env=GAMEFOCUS_APP_VERSION={}", app_ver);

    let parts: Vec<_> = app_ver.split('.').collect();
    assert!(
        parts.len() == 3 && parts.iter().all(|part| {
            part.parse::<u16>().is_ok_and(|value| value.to_string() == *part)
        }),
        "GAMEFOCUS_VERSION must be MAJOR.MINOR.PATCH with each component in 0..=65535"
    );

    // Tauri uses this version for the Win32 file and product version resources.
    let mut config: serde_json::Value = match std::env::var("TAURI_CONFIG") {
        Ok(config) => serde_json::from_str(&config).expect("invalid TAURI_CONFIG JSON"),
        Err(_) => serde_json::json!({}),
    };
    config.as_object_mut().expect("TAURI_CONFIG must be a JSON object")
        .insert("version".into(), app_ver.into());
    let config = config.to_string();
    std::env::set_var("TAURI_CONFIG", &config);
    println!("cargo:rustc-env=TAURI_CONFIG={config}");

    let canonical_ico = ico_path.canonicalize().unwrap_or(ico_path);
    let attrs = tauri_build::Attributes::new().windows_attributes(
        tauri_build::WindowsAttributes::new()
            .window_icon_path(canonical_ico)
            .app_manifest(include_str!("../../app.manifest")),
    );

    tauri_build::try_build(attrs).expect("failed to run tauri-build");
}
