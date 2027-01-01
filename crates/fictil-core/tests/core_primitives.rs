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
        sync_id: None,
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

#[test]
fn legacy_v01_to_v03_manifest_with_bom_deserializes_with_m8a_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let legacy_json = r#"{
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": "legacy01",
        "name": "Legacy Tool",
        "kind": "web",
        "runtimes": { "node": "22", "python": null },
        "requiredSecrets": [],
        "setup": [],
        "start": { "cmd": "pnpm", "args": ["dev"] },
        "build": { "cmd": "pnpm", "args": ["build"], "staticDist": "dist" },
        "readiness": { "type": "http", "url": "http://127.0.0.1:{{PORT}}/", "timeoutSec": 30 },
        "window": { "width": 1000, "height": 700, "title": "Legacy Tool" },
        "userdataPaths": ["data"],
        "source": { "type": "git", "url": "https://github.com/example/legacy", "importedAt": "2026-12-30T00:00:00Z" }
    }"#;
    let path = tmp.path().join("fictil.manifest.json");
    std::fs::write(&path, format!("\u{feff}{legacy_json}")).unwrap();

    let loaded = FictilManifest::load(&path).unwrap();
    assert_eq!(loaded.app_mode, fictil_core::AppMode::Source);
    assert!(loaded.services.is_empty());
    assert!(loaded.routes.is_empty());
    assert!(loaded.triggers.is_empty());
    assert!(loaded.declared_permissions.is_none());
    let build = loaded.build.as_ref().expect("build present");
    assert_eq!(build.static_dist.as_deref(), Some("dist"));
    assert_eq!(build.output_binary, None);
    let tc = loaded.runtimes.effective_toolchains();
    assert_eq!(tc.get("node").map(String::as_str), Some("22"));
    assert!(!tc.contains_key("python"));
}

#[test]
fn compiled_multi_service_manifest_validates_output_binary_routes_and_triggers() {
    let mut manifest = FictilManifest::sample_web("gofull1", "Go Fullstack");
    manifest.runtimes.node = None;
    manifest.runtimes.toolchains.insert("go".into(), "1.24".into());
    manifest.build = Some(fictil_core::BuildSpec {
        cmd: "go".into(),
        args: vec!["build".into(), "-o".into(), "bin/app.exe".into(), ".".into()],
        static_dist: None,
        output_binary: Some("bin/app.exe".into()),
    });
    manifest.services.push(fictil_core::ServiceSpec {
        name: "api".into(),
        cmd: "bin/app.exe".into(),
        args: vec!["--port".into(), "{{PORT:api}}".into()],
        cwd: Some(".".into()),
        env: std::collections::BTreeMap::new(),
        readiness: Some(fictil_core::ReadinessSpec::Http {
            url: "http://127.0.0.1:{{PORT:api}}/health".into(),
            timeout_sec: 15,
        }),
        depends_on: vec![],
    });
    manifest.routes.push(fictil_core::RouteRule {
        path_prefix: "/api".into(),
        service: Some("api".into()),
        static_dist: None,
        strip_prefix: false,
    });
    manifest.declared_permissions = Some(fictil_core::DeclaredPermissions {
        isolation_level: fictil_core::IsolationLevel::AppContainer,
        network_policy: fictil_core::NetworkPolicy::Allowlist,
        allowed_domains: vec!["api.github.com".into(), "*.example.com".into()],
        capabilities: fictil_core::CapabilitySet::default(),
        file_associations: vec![".sqlite".into()],
        oauth_schemes: vec!["fictil-demo".into()],
    });
    manifest.triggers.push(fictil_core::TriggerRule {
        id: "open-sqlite".into(),
        label: Some("Open SQLite DB".into()),
        input: fictil_core::TriggerInputKind::FileExtensions {
            extensions: vec![".sqlite".into(), ".db".into()],
        },
    });
    manifest.shutdown = Some(fictil_core::ShutdownSpec {
        graceful_close_timeout_sec: 5,
    });
    manifest.validate().unwrap();

    // Reject build with neither staticDist nor outputBinary.
    let mut bad_build = manifest.clone();
    bad_build.build = Some(fictil_core::BuildSpec {
        cmd: "go".into(),
        args: vec![],
        static_dist: None,
        output_binary: None,
    });
    assert!(matches!(
        bad_build.validate(),
        Err(FictilCoreError::InvalidManifest(_))
    ));

    // Reject escaping outputBinary path.
    let mut bad_bin = manifest.clone();
    bad_bin.build.as_mut().unwrap().output_binary = Some("../outside.exe".into());
    assert!(matches!(
        bad_bin.validate(),
        Err(FictilCoreError::InvalidManifest(_))
    ));

    // Reject route referencing unknown service.
    let mut bad_route = manifest.clone();
    bad_route.routes[0].service = Some("missing".into());
    assert!(matches!(
        bad_route.validate(),
        Err(FictilCoreError::InvalidManifest(_))
    ));

    // Reject empty file-extension trigger.
    let mut bad_trigger = manifest.clone();
    bad_trigger.triggers[0].input = fictil_core::TriggerInputKind::FileExtensions {
        extensions: vec![],
    };
    assert!(matches!(
        bad_trigger.validate(),
        Err(FictilCoreError::InvalidManifest(_))
    ));
}

#[test]
fn app_local_state_atomic_roundtrip_and_bom_tolerance() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    let state_path = root.try_app_local_state_path("demo1").unwrap();
    assert_eq!(
        state_path,
        tmp.path()
            .join("Fictil")
            .join("sandboxes")
            .join("demo1")
            .join(".fictil")
            .join("local-state.json")
    );
    assert_eq!(
        fictil_core::AppLocalState::load_or_default(&state_path).unwrap(),
        fictil_core::AppLocalState::default()
    );

    let mut state = fictil_core::AppLocalState::default();
    state.driver_id = Some("win-appcontainer".into());
    state.appcontainer_sid = Some("S-1-15-2-12345".into());
    state.granted_folders.push(fictil_core::GrantedFolder {
        path: r"D:\MyNotes".into(),
        mode: fictil_core::FolderAccessMode::ReadWrite,
    });
    state.save(&state_path).unwrap();

    let raw = std::fs::read_to_string(&state_path).unwrap();
    std::fs::write(&state_path, format!("\u{feff}{raw}")).unwrap();
    let loaded = fictil_core::AppLocalState::load_or_default(&state_path).unwrap();
    assert_eq!(loaded, state);
}

#[test]
fn registry_db_migrates_legacy_apps_sync_id_and_cascades_permissions_and_audit() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("legacy_registry.db");

    // Seed a legacy v0.1-v0.3 database without `sync_id`, `app_permissions`, or `network_audit_events`.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE apps (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                state TEXT NOT NULL,
                kind TEXT NOT NULL,
                sandbox_path TEXT NOT NULL,
                shortcut_paths_json TEXT NOT NULL,
                installed_tag TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            INSERT INTO apps VALUES (
                'legacy1', 'Legacy', 'installed', 'web', 'D:\\Fictil\\sandboxes\\legacy1',
                '[]', 'v1', '2026-12-30T00:00:00Z', '2026-12-30T00:00:00Z'
            );",
        )
        .unwrap();
    }

    let db = RegistryDb::open(&db_path).unwrap();
    let legacy = db.get_app("legacy1").unwrap().expect("migrated legacy app");
    let assigned_sync_id = legacy.sync_id.clone().expect("sync_id backfilled");
    assert!(!assigned_sync_id.is_empty());

    // Re-opening preserves existing sync_id idempotently.
    drop(db);
    let db = RegistryDb::open(&db_path).unwrap();
    assert_eq!(
        db.get_app("legacy1").unwrap().unwrap().sync_id.as_deref(),
        Some(assigned_sync_id.as_str())
    );

    let perms = fictil_core::AppPermissionsRecord {
        app_id: "legacy1".into(),
        isolation_level: fictil_core::IsolationLevel::AppContainer,
        network_policy: fictil_core::NetworkPolicy::Allowlist,
        allowed_domains: vec!["api.github.com".into()],
        granted_folders: vec![fictil_core::GrantedFolder {
            path: r"D:\Notes".into(),
            mode: fictil_core::FolderAccessMode::ReadOnly,
        }],
        capabilities: fictil_core::CapabilitySet::default(),
        appcontainer_sid: Some("S-1-15-2-999".into()),
        security_audit_json: Some(r#"{"risk":"low"}"#.into()),
        updated_at: "2027-01-02T00:00:00Z".into(),
    };
    db.upsert_app_permissions(&perms).unwrap();
    assert_eq!(db.get_app_permissions("legacy1").unwrap(), Some(perms));

    // Verify ring-buffer retention cap (200 events per app).
    for i in 0..205u32 {
        db.record_network_audit_event(&fictil_core::NetworkAuditEvent {
            id: 0,
            app_id: "legacy1".into(),
            timestamp: format!("2027-01-02T00:00:{:02}Z", i % 60),
            host: format!("host-{i}.example.com"),
            port: Some(443),
            decision: fictil_core::NetworkAuditDecision::Blocked,
            reason: Some("not in allowlist".into()),
        })
        .unwrap();
    }
    let events = db.list_network_audit_events("legacy1", 250).unwrap();
    assert_eq!(events.len(), 200);
    assert_eq!(events[0].host, "host-204.example.com");

    // Deleting app cascades to both app_permissions and network_audit_events.
    db.delete_app("legacy1").unwrap();
    assert!(db.get_app_permissions("legacy1").unwrap().is_none());
    assert!(db.list_network_audit_events("legacy1", 10).unwrap().is_empty());
}

#[test]
fn portable_settings_strips_machine_local_paths_and_autostart() {
    let mut settings = Settings::default();
    settings.language = UiLanguage::ZhCn;
    settings.download_dir = Some(r"D:\PrivateDownloads".into());
    settings.autostart_enabled = true;
    settings.skipped_update_version = Some("v0.3.0-beta.1".into());
    settings.ai.providers.push(fictil_core::AiProviderProfile {
        id: "claude-cli".into(),
        display_name: "Claude Code CLI".into(),
        protocol: AiProviderKind::ClaudeCli,
        base_url: None,
        cli_path: Some(r"C:\Users\alice\AppData\Roaming\npm\claude.cmd".into()),
        secret_key_name: "CLAUDE_CLI_AUTH".into(),
        retry_policy: fictil_core::AiRetryPolicy::DefaultTransient,
        template_id: Some("claude-cli".into()),
        models: vec![],
    });

    let portable = settings.to_portable();
    assert_eq!(portable.language, UiLanguage::ZhCn);
    let json = serde_json::to_string(&portable).unwrap();
    assert!(!json.contains("PrivateDownloads"));
    assert!(!json.contains("autostartEnabled"));
    assert!(!json.contains("claude.cmd"));
    assert!(!json.contains("skippedUpdateVersion"));
}

#[test]
fn secret_vault_backend_dpapi_roundtrip() {
    use fictil_core::{SecretVaultBackend, WinDpapiVault};
    let vault = WinDpapiVault;
    let plaintext = b"super-secret-payload-v04";
    let ciphertext = vault.protect(plaintext).unwrap();
    assert_ne!(ciphertext.as_slice(), plaintext);
    let recovered = vault.unprotect(&ciphertext).unwrap();
    assert_eq!(recovered.as_slice(), plaintext);
}
