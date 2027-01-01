use fictil_core::{
    validate_app_id, AiConfig, AiProviderKind, AppKind, AppRecord, AppState, FictilCoreError,
    FictilManifest, FictilRoot, MirrorPreset, RegistryDb, SecretRedactor, SecretStore, Settings,
    UiLanguage, MAX_APP_ID_LEN,
};
use std::path::{Path, PathBuf};

#[test]
fn rejects_non_ascii_and_whitespace_fictil_root_paths() {
    for invalid in [
        r"",
        r"D:\软陶\Fictil",
        r"D:\App Fictil",
        "D:\\App\tFictil",
        "D:\\App\nFictil",
        "D:\\App\x01Fictil",
        "D:\\App\x7fFictil",
        r"Fictil",
        r"D:foo",
        r"\Fictil",
        r"\\server\share\Fictil",
        r"D:\App<Fictil>",
        r#"D:\App"Fictil"#,
        r"D:\App|Fictil",
        r"D:\App?Fictil",
        r"D:\App*Fictil",
        r"D:\App:Fictil",
        r"D:\Fictil\..\Other",
    ] {
        assert!(
            matches!(
                FictilRoot::validate_path(Path::new(invalid)),
                Err(FictilCoreError::InvalidRootPath(_))
            ),
            "expected {invalid:?} to be rejected"
        );
    }

    assert!(FictilRoot::validate_path(Path::new(r"D:\Fictil")).is_ok());
    assert!(matches!(
        FictilRoot::validate_path(Path::new(r"\\?\D:\Fictil\..\Other")),
        Err(FictilCoreError::InvalidRootPath(_))
    ));
    assert!(matches!(
        FictilRoot::validate_path(Path::new(r"\\?\D:\App/Fictil")),
        Err(FictilCoreError::InvalidRootPath(_))
    ));
    assert!(FictilRoot::validate_path(Path::new(r"D:/Fictil")).is_ok());
    assert!(FictilRoot::validate_path(Path::new(r"\\?\D:\Fictil")).is_ok());

    let too_long = format!(r"D:\{}", "a".repeat(120));
    assert!(matches!(
        FictilRoot::validate_path(Path::new(&too_long)),
        Err(FictilCoreError::InvalidRootPath(_))
    ));
    let exactly_max = format!(r"D:\{}", "a".repeat(117));
    assert_eq!(exactly_max.len(), 120);
    assert!(FictilRoot::validate_path(Path::new(&exactly_max)).is_ok());
}

#[test]
fn validate_app_id_and_sandbox_dir_reject_invalid_ids() {
    let max_ok = "a".repeat(MAX_APP_ID_LEN);
    for ok in ["a1b2c3d4", "Demo-App_1", "m0demo", max_ok.as_str()] {
        assert!(validate_app_id(ok).is_ok(), "expected {ok:?} to be valid");
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    let too_long = "a".repeat(MAX_APP_ID_LEN + 1);
    for bad in ["", "..", "a..b", "a b", "-lead", "_lead", "a/b", "a\\b", too_long.as_str()] {
        assert!(
            matches!(validate_app_id(bad), Err(FictilCoreError::InvalidAppId(_))),
            "expected validate_app_id({bad:?}) to fail"
        );
        assert!(
            matches!(root.try_sandbox_dir(bad), Err(FictilCoreError::InvalidAppId(_))),
            "expected try_sandbox_dir({bad:?}) to fail"
        );
        let mut manifest = FictilManifest::sample_web(bad, "Bad");
        manifest.id = bad.to_string();
        assert!(
            matches!(manifest.validate(), Err(FictilCoreError::InvalidManifest(_))),
            "expected manifest validation for {bad:?} to fail"
        );
    }

    let ok_manifest = FictilManifest::sample_web("demo-app_1", "Demo");
    assert!(ok_manifest.validate().is_ok());
    assert_eq!(
        root.try_sandbox_dir("demo-app_1").unwrap(),
        tmp.path().join("Fictil").join("sandboxes").join("demo-app_1")
    );
}

#[test]
fn fictil_root_bootstrap_and_layout_creation_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("Fictil");
    let bootstrap_file = tmp.path().join("bootstrap.json");

    assert_eq!(FictilRoot::load_bootstrap(&bootstrap_file).unwrap(), None);
    FictilRoot::save_bootstrap(&bootstrap_file, &root_dir).unwrap();
    assert_eq!(
        FictilRoot::load_bootstrap(&bootstrap_file).unwrap(),
        Some(root_dir.clone())
    );

    let root = FictilRoot::new(root_dir.clone()).unwrap();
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
    if let Some(suggested) = FictilRoot::suggest_default() {
        assert!(FictilRoot::validate_path(&suggested).is_ok());
    }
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
    let path = tmp.path().join("fictil.manifest.json");
    let manifest = FictilManifest::sample_web("a1b2c3d4", "Demo Tool");
    manifest.save(&path).unwrap();

    let raw = std::fs::read_to_string(&path).unwrap();
    let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(json.get("$schema").is_some());
    assert_eq!(json.get("schemaVersion").and_then(|v| v.as_u64()), Some(1));
    assert!(json.get("requiredSecrets").is_some());
    assert!(json.get("userdataPaths").is_some());

    let loaded = FictilManifest::load(&path).unwrap();
    assert_eq!(loaded.schema_version, 1);
    assert_eq!(loaded.id, "a1b2c3d4");
    assert_eq!(loaded.kind, AppKind::Web);
    assert_eq!(loaded, manifest);

    let mut bad_version = manifest.clone();
    bad_version.schema_version = 2;
    assert!(matches!(
        bad_version.validate(),
        Err(FictilCoreError::InvalidManifest(_))
    ));

    let mut bad_id = manifest.clone();
    bad_id.id = "bad-id!".into();
    assert!(matches!(
        bad_id.validate(),
        Err(FictilCoreError::InvalidManifest(_))
    ));

    // Validate optional `byokBaseUrlEnv` roundtrip & protected-key rejection.
    let mut with_alias = manifest.clone();
    with_alias.required_secrets.push(fictil_core::SecretRequirement {
        env: "OPENAI_API_KEY".into(),
        label: "OpenAI API Key".into(),
        optional: false,
        supports_byok_proxy: true,
        byok_base_url_env: Some("BASE_URL".into()),
    });
    with_alias.validate().unwrap();
    let alias_json = serde_json::to_value(&with_alias).unwrap();
    assert_eq!(
        alias_json["requiredSecrets"][0]["byokBaseUrlEnv"].as_str(),
        Some("BASE_URL")
    );
    let alias_roundtrip: FictilManifest = serde_json::from_value(alias_json).unwrap();
    assert_eq!(
        alias_roundtrip.required_secrets[0].byok_base_url_env.as_deref(),
        Some("BASE_URL")
    );

    for bad_alias in [
        "",
        "PATH",
        "NODE_OPTIONS",
        "PNPM_CONFIG_PM_ON_FAIL",
        "123_BAD",
        "BAD-KEY",
        "HAS SPACE",
    ] {
        let mut bad = manifest.clone();
        bad.required_secrets.push(fictil_core::SecretRequirement {
            env: "OPENAI_API_KEY".into(),
            label: "OpenAI API Key".into(),
            optional: false,
            supports_byok_proxy: true,
            byok_base_url_env: Some(bad_alias.into()),
        });
        assert!(
            matches!(bad.validate(), Err(FictilCoreError::InvalidManifest(_))),
            "expected byokBaseUrlEnv={bad_alias:?} to be rejected"
        );
    }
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
        sandbox_path: PathBuf::from(r"D:\Fictil\sandboxes\a1b2c3d4"),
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

#[test]
fn settings_deserializes_legacy_m0_json_and_roundtrips_ai_config() {
    let tmp = tempfile::tempdir().unwrap();
    let legacy_path = tmp.path().join("legacy_settings.json");
    let legacy_json = r#"{
        "language": "en",
        "mirrorPreset": "global",
        "inheritSystemProxy": true,
        "idleExitSecs": 15,
        "trayKeepAlive": false,
        "borderWidthPx": 2,
        "borderVisible": true
    }"#;
    std::fs::write(&legacy_path, legacy_json).unwrap();

    let loaded = Settings::load_or_default(&legacy_path).unwrap();
    assert_eq!(loaded.language, UiLanguage::En);
    assert_eq!(loaded.ai.provider, AiProviderKind::OpenAiCompatible);
    assert!(loaded.ai.providers.is_empty());
    assert_eq!(loaded.ai.model, "");
    assert_eq!(loaded.ai.base_url, None);

    assert_eq!(
        AiProviderKind::OpenAiCompatible.secret_key_name(),
        "OPENAI_API_KEY"
    );
    assert_eq!(
        AiProviderKind::Anthropic.secret_key_name(),
        "ANTHROPIC_API_KEY"
    );
    assert_eq!(AiProviderKind::Gemini.secret_key_name(), "GEMINI_API_KEY");

    assert_eq!(
        serde_json::to_string(&AiProviderKind::OpenAiCompatible).unwrap(),
        "\"openai_compatible\""
    );
    assert_eq!(
        serde_json::to_string(&AiProviderKind::Anthropic).unwrap(),
        "\"anthropic\""
    );
    assert_eq!(
        serde_json::to_string(&AiProviderKind::Gemini).unwrap(),
        "\"gemini\""
    );

    let mut s = loaded;
    s.ai = AiConfig::from_legacy(
        AiProviderKind::Anthropic,
        "claude-sonnet-4-20250514",
        Some("https://proxy.example/anthropic".into()),
    );
    let roundtrip_path = tmp.path().join("ai_settings.json");
    s.save(&roundtrip_path).unwrap();
    let raw_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&roundtrip_path).unwrap()).unwrap();
    assert_eq!(raw_json["ai"]["provider"], "anthropic");
    assert_eq!(raw_json["ai"]["baseUrl"], "https://proxy.example/anthropic");
    assert_eq!(Settings::load_or_default(&roundtrip_path).unwrap(), s);

    s.ai = AiConfig::from_legacy(
        AiProviderKind::Gemini,
        "gemini-2.5-flash",
        Some("https://proxy.example/gemini".into()),
    );
    s.save(&roundtrip_path).unwrap();
    assert_eq!(Settings::load_or_default(&roundtrip_path).unwrap(), s);
}

#[test]
fn fictil_root_app_secret_and_log_paths_validate_app_id() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("Fictil");
    let root = FictilRoot::new(root_dir.clone()).unwrap();

    assert_eq!(
        root.try_app_secrets_path("demo1").unwrap(),
        root_dir
            .join("sandboxes")
            .join("demo1")
            .join(".fictil")
            .join("secrets.dpapi")
    );
    assert_eq!(
        root.try_app_logs_dir("demo1").unwrap(),
        root_dir
            .join("sandboxes")
            .join("demo1")
            .join(".fictil")
            .join("logs")
    );
    assert!(matches!(
        root.try_app_secrets_path("../evil"),
        Err(FictilCoreError::InvalidAppId(_))
    ));
    assert!(matches!(
        root.try_app_logs_dir("../evil"),
        Err(FictilCoreError::InvalidAppId(_))
    ));
}

#[test]
fn secret_redactor_scrubs_longest_first_and_percent_encoded_and_ignores_short() {
    let redactor = SecretRedactor::new([
        "sk-1234567890".into(),
        "sk-1234".into(),
        "abc".into(),
        "tok+a/b=c".into(),
        "SECRET".into(),
    ]);

    let input = "Authorization: Bearer sk-1234567890 key=tok%2Ba%2Fb%3Dc abc";
    assert_eq!(
        redactor.redact(input),
        "Authorization: Bearer [REDACTED_SECRET] key=[REDACTED_SECRET] abc"
    );

    // Raw form of encoded secret is also scrubbed, and shorter prefix still works independently.
    assert_eq!(
        redactor.redact("raw=tok+a/b=c short=sk-1234"),
        "raw=[REDACTED_SECRET] short=[REDACTED_SECRET]"
    );

    // Placeholder itself must not be recursively corrupted when a secret is a substring of it.
    assert_eq!(
        redactor.redact("value=sk-1234567890"),
        "value=[REDACTED_SECRET]"
    );

    // Debug output must never leak raw secret material.
    let dbg = format!("{redactor:?}");
    assert!(!dbg.contains("sk-1234567890"));
    assert!(!dbg.contains("tok+a/b=c"));
}

#[test]
fn json_loaders_accept_utf8_bom_prefixed_files() {
    let tmp = tempfile::tempdir().unwrap();

    // Windows PowerShell Set-Content -Encoding UTF8 writes a leading UTF-8 BOM (EF BB BF).
    let manifest = FictilManifest::sample_web("bomdemo", "BOM Demo");
    let manifest_json = serde_json::to_string_pretty(&manifest).unwrap();
    let manifest_path = tmp.path().join("fictil.manifest.json");
    std::fs::write(&manifest_path, format!("\u{feff}{manifest_json}")).unwrap();
    assert_eq!(FictilManifest::load(&manifest_path).unwrap(), manifest);

    let settings = Settings::default();
    let settings_json = serde_json::to_string_pretty(&settings).unwrap();
    let settings_path = tmp.path().join("settings.json");
    std::fs::write(&settings_path, format!("\u{feff}{settings_json}")).unwrap();
    assert_eq!(Settings::load_or_default(&settings_path).unwrap(), settings);

    let bootstrap_path = tmp.path().join("bootstrap.json");
    let root_path = tmp.path().join("Fictil");
    let bootstrap_json = serde_json::json!({ "root": root_path }).to_string();
    std::fs::write(&bootstrap_path, format!("\u{feff}{bootstrap_json}")).unwrap();
    assert_eq!(
        FictilRoot::load_bootstrap(&bootstrap_path).unwrap(),
        Some(root_path)
    );
}
