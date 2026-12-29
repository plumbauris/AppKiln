use kiln_core::{
    AppKind, AppRecord, AppState, KilnCoreError, KilnManifest, KilnRoot, MirrorPreset,
    RegistryDb, SecretStore, Settings, UiLanguage,
};
use std::path::{Path, PathBuf};

#[test]
fn rejects_non_ascii_and_whitespace_kiln_root_paths() {
    assert!(matches!(
        KilnRoot::validate_path(Path::new(r"D:\软陶\AppKiln")),
        Err(KilnCoreError::InvalidRootPath(_))
    ));
    assert!(matches!(
        KilnRoot::validate_path(Path::new(r"D:\App Kiln")),
        Err(KilnCoreError::InvalidRootPath(_))
    ));
    assert!(KilnRoot::validate_path(Path::new(r"D:\AppKiln")).is_ok());

    let too_long = format!(r"D:\{}", "a".repeat(120));
    assert!(matches!(
        KilnRoot::validate_path(Path::new(&too_long)),
        Err(KilnCoreError::InvalidRootPath(_))
    ));
    let exactly_max = format!(r"D:\{}", "a".repeat(117));
    assert_eq!(exactly_max.len(), 120);
    assert!(KilnRoot::validate_path(Path::new(&exactly_max)).is_ok());
}

#[test]
fn kiln_root_bootstrap_and_layout_creation_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("AppKiln");
    let bootstrap_file = tmp.path().join("bootstrap.json");

    assert_eq!(KilnRoot::load_bootstrap(&bootstrap_file).unwrap(), None);
    KilnRoot::save_bootstrap(&bootstrap_file, &root_dir).unwrap();
    assert_eq!(
        KilnRoot::load_bootstrap(&bootstrap_file).unwrap(),
        Some(root_dir.clone())
    );

    let root = KilnRoot::new(root_dir.clone()).unwrap();
    root.ensure_layout().unwrap();
    for expected in [
        root.config_dir(),
        root.runtimes_dir(),
        root.store_dir(),
        root.shims_dir(),
        root.sandboxes_dir(),
        root.temp_dir(),
    ] {
        assert!(expected.is_dir(), "missing dir: {}", expected.display());
    }
    assert_eq!(root.secrets_path(), root_dir.join("config").join("secrets.dpapi"));
    assert_eq!(root.registry_path(), root_dir.join("registry.db"));
    assert_eq!(
        root.sandbox_dir("a1b2c3d4"),
        root_dir.join("sandboxes").join("a1b2c3d4")
    );
    let suggested = KilnRoot::suggest_default();
    assert!(KilnRoot::validate_path(&suggested).is_ok());
}

#[test]
fn dpapi_secret_store_encrypts_at_rest_and_roundtrips() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("secrets.dpapi");
    let secret = "sk-test-super-secret-value-987654";

    assert!(SecretStore::list_keys(&file).unwrap().is_empty());
    assert!(SecretStore::load_all(&file).unwrap().is_empty());
    assert_eq!(SecretStore::get_secret(&file, "openai_api_key").unwrap(), None);

    SecretStore::set_secret(&file, "openai_api_key", secret).unwrap();
    let raw_bytes = std::fs::read(&file).unwrap();
    assert!(!String::from_utf8_lossy(&raw_bytes).contains(secret));
    assert_eq!(
        SecretStore::get_secret(&file, "openai_api_key")
            .unwrap()
            .as_deref(),
        Some(secret)
    );

    SecretStore::set_secret(&file, "anthropic_api_key", "sk-ant-test").unwrap();
    assert_eq!(
        SecretStore::list_keys(&file).unwrap(),
        vec!["anthropic_api_key".to_string(), "openai_api_key".to_string()]
    );
    let all = SecretStore::load_all(&file).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all.get("anthropic_api_key").map(String::as_str), Some("sk-ant-test"));

    SecretStore::delete_secret(&file, "openai_api_key").unwrap();
    assert_eq!(SecretStore::get_secret(&file, "openai_api_key").unwrap(), None);
    assert_eq!(
        SecretStore::get_secret(&file, "anthropic_api_key")
            .unwrap()
            .as_deref(),
        Some("sk-ant-test")
    );
}

#[test]
fn manifest_v1_validation_and_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("kiln.manifest.json");
    let manifest = KilnManifest::sample_web("a1b2c3d4", "Demo Tool");
    manifest.save(&path).unwrap();

    let raw = std::fs::read_to_string(&path).unwrap();
    let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(json.get("$schema").is_some());
    assert_eq!(json.get("schemaVersion").and_then(|v| v.as_u64()), Some(1));
    assert!(json.get("requiredSecrets").is_some());
    assert!(json.get("userdataPaths").is_some());

    let loaded = KilnManifest::load(&path).unwrap();
    assert_eq!(loaded.schema_version, 1);
    assert_eq!(loaded.id, "a1b2c3d4");
    assert_eq!(loaded.kind, AppKind::Web);
    assert_eq!(loaded, manifest);

    let mut bad_version = manifest.clone();
    bad_version.schema_version = 2;
    assert!(matches!(
        bad_version.validate(),
        Err(KilnCoreError::InvalidManifest(_))
    ));

    let mut bad_id = manifest;
    bad_id.id = "bad-id!".into();
    assert!(matches!(
        bad_id.validate(),
        Err(KilnCoreError::InvalidManifest(_))
    ));
}

#[test]
fn settings_and_registry_sqlite_wal_crud() {
    let tmp = tempfile::tempdir().unwrap();
    let settings_path = tmp.path().join("settings.json");
    let mut settings = Settings::load_or_default(&settings_path).unwrap();
    assert_eq!(settings.language, UiLanguage::Auto);
    assert_eq!(settings.mirror_preset, MirrorPreset::Global);
    assert!(settings.inherit_system_proxy);
    assert_eq!(settings.idle_exit_secs, 10);
    assert!(!settings.tray_keep_alive);
    assert_eq!(settings.border_width_px, 2);
    assert!(settings.border_visible);

    settings.language = UiLanguage::ZhCn;
    settings.mirror_preset = MirrorPreset::China;
    settings.save(&settings_path).unwrap();
    let reloaded = Settings::load_or_default(&settings_path).unwrap();
    assert_eq!(reloaded.mirror_preset, MirrorPreset::China);
    assert_eq!(reloaded.language, UiLanguage::ZhCn);

    let db_path = tmp.path().join("registry.db");
    let db = RegistryDb::open(&db_path).unwrap();
    let check_conn = rusqlite::Connection::open(&db_path).unwrap();
    let journal_mode: String = check_conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    drop(check_conn);

    let mut rec = AppRecord {
        id: "a1b2c3d4".into(),
        name: "Demo".into(),
        state: AppState::Draft,
        kind: AppKind::Web,
        sandbox_path: PathBuf::from(r"D:\AppKiln\sandboxes\a1b2c3d4"),
        shortcut_paths: vec![],
        installed_tag: None,
        created_at: "2026-12-30T00:00:00Z".into(),
        updated_at: "2026-12-30T00:00:00Z".into(),
    };
    db.upsert_app(&rec).unwrap();
    assert_eq!(db.get_app("a1b2c3d4").unwrap().unwrap().name, "Demo");
    assert_eq!(db.list_apps().unwrap().len(), 1);

    rec.name = "Demo v2".into();
    rec.state = AppState::Installed;
    rec.installed_tag = Some("v1".into());
    rec.shortcut_paths = vec![r"C:\Users\demo\Desktop\Demo.lnk".into()];
    rec.created_at = "2099-01-01T00:00:00Z".into();
    rec.updated_at = "2026-12-30T01:00:00Z".into();
    db.upsert_app(&rec).unwrap();
    let updated = db.get_app("a1b2c3d4").unwrap().unwrap();
    assert_eq!(updated.name, "Demo v2");
    assert_eq!(updated.state, AppState::Installed);
    assert_eq!(updated.installed_tag.as_deref(), Some("v1"));
    assert_eq!(updated.shortcut_paths.len(), 1);
    assert_eq!(updated.created_at, "2026-12-30T00:00:00Z");
    assert_eq!(updated.updated_at, "2026-12-30T01:00:00Z");

    db.delete_app("a1b2c3d4").unwrap();
    assert!(db.get_app("a1b2c3d4").unwrap().is_none());
}
