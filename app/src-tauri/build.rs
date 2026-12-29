fn main() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let config_path = manifest.join("tauri.conf.json");
    println!("cargo:rerun-if-changed={}", config_path.display());

    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).expect("read tauri.conf.json"))
            .expect("parse tauri.conf.json");
    let configured = config["version"].as_str().expect("tauri version string");
    let package_version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        configured, package_version,
        "tauri.conf.json version ({configured}) must match workspace Cargo.toml ({package_version})"
    );

    tauri_build::build()
}
