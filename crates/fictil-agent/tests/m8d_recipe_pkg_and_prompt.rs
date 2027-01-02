use fictil_agent::{
    export_fictil_package, import_source, inspect_fictil_package, select_starter_for_prompt,
    ImportSource, PromptSurfaceHint,
};
use fictil_core::{AppKind, FictilManifest, FictilRoot, MirrorConfig};
use std::fs::{self, File};
use std::path::Path;
use zip::ZipArchive;

#[tokio::test]
async fn fictil_package_export_strips_all_secrets_and_userdata_and_roundtrips_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("FictilRoot")).unwrap();
    root.ensure_layout().unwrap();

    // Seed a sandbox with legitimate source files PLUS sensitive secrets, DB, cookies, and local-state.
    let src_sb = tmp.path().join("src-sandbox");
    let src_ws = src_sb.join("workspace");
    fs::create_dir_all(src_ws.join("src")).unwrap();
    fs::create_dir_all(src_ws.join("data")).unwrap();
    fs::create_dir_all(src_ws.join("node_modules/pkg")).unwrap();
    fs::create_dir_all(src_sb.join(".fictil")).unwrap();
    fs::create_dir_all(src_sb.join("userdata")).unwrap();
    fs::create_dir_all(src_sb.join("webview2")).unwrap();

    fs::write(src_ws.join("index.html"), "<h1>Shareable Recipe</h1>").unwrap();
    fs::write(src_ws.join("src/app.js"), "console.log('clean');").unwrap();
    fs::write(src_ws.join(".env.example"), "API_KEY=\n").unwrap();

    // Sensitive items that MUST NEVER appear in exported `.fictil`!
    fs::write(src_ws.join(".env"), "OPENAI_API_KEY=sk-top-secret\n").unwrap();
    fs::write(src_ws.join(".env.local"), "SECRET=leaked\n").unwrap();
    fs::write(src_ws.join("private.key"), "PRIVATE KEY").unwrap();
    fs::write(src_ws.join("notes.sqlite"), b"SQLite format 3\0").unwrap();
    fs::write(src_ws.join("data/personal.json"), r#"{"diary":"private"}"#).unwrap();
    fs::write(src_ws.join("node_modules/pkg/index.js"), "dep").unwrap();
    fs::write(src_sb.join(".fictil/local-state.json"), r#"{"driverId":"x"}"#).unwrap();
    fs::write(src_sb.join("userdata/session.txt"), "cookie").unwrap();
    fs::write(src_sb.join("webview2/Cookies"), "browser-cookie").unwrap();

    let mut manifest = FictilManifest::sample_web("orig-app", "Shareable Demo");
    manifest.userdata_paths = vec!["data".into()];
    manifest
        .save(&src_sb.join("fictil.manifest.json"))
        .unwrap();

    // Export `.fictil` package.
    let pkg_path = tmp.path().join("shareable.fictil");
    let export_report =
        export_fictil_package(&src_sb, Path::new("git"), &pkg_path).expect("export .fictil");
    assert!(pkg_path.is_file());
    assert_eq!(export_report.meta.app_name, "Shareable Demo");

    // Verify archive contents directly: ZERO secrets, userdata, DBs, node_modules, or local-state!
    let archive = ZipArchive::new(File::open(&pkg_path).unwrap()).unwrap();
    let names: Vec<String> = (0..archive.len())
        .map(|i| archive.name_for_index(i).unwrap().to_string())
        .collect();
    assert!(names.contains(&"fictil.package.json".to_string()));
    assert!(names.contains(&"fictil.manifest.json".to_string()));
    assert!(names.contains(&"workspace/index.html".to_string()));
    assert!(names.contains(&"workspace/src/app.js".to_string()));
    assert!(names.contains(&"workspace/.env.example".to_string()));

    assert!(!names.iter().any(|n| n.ends_with("/.env") || n == ".env"));
    for forbidden in [
        ".env.local",
        "private.key",
        "notes.sqlite",
        "personal.json",
        "node_modules",
        "local-state.json",
        "session.txt",
        "Cookies",
    ] {
        assert!(
            !names.iter().any(|n| n.ends_with(forbidden) || n.contains(forbidden)),
            "exported .fictil leaked forbidden entry '{forbidden}': {names:?}"
        );
    }

    // Inspect `.fictil` package -> returns manifest + static security audit.
    let inspected = inspect_fictil_package(&pkg_path).expect("inspect .fictil");
    assert_eq!(inspected.meta.app_name, "Shareable Demo");
    assert_eq!(inspected.manifest.name, "Shareable Demo");

    // Re-import `.fictil` package via `import_source`!
    let imported = import_source(
        &root,
        &ImportSource::FictilPackage { path: pkg_path },
        Some("Imported Recipe"),
        Path::new("git"),
        &MirrorConfig::default(),
    )
    .await
    .expect("import .fictil package");
    assert_eq!(imported.name, "Imported Recipe");
    assert_eq!(imported.source_meta.source_type, "fictil_package");
    assert!(imported.workspace_dir.join("index.html").is_file());
    assert!(imported.workspace_dir.join("src/app.js").is_file());
    assert!(!imported.workspace_dir.join(".env").exists());
}

#[test]
fn select_starter_for_prompt_routes_widgets_timers_and_web_tools_cleanly() {
    let pomodoro =
        select_starter_for_prompt("帮我做一个极简桌面番茄钟倒计时小组件", PromptSurfaceHint::Auto, None)
            .unwrap();
    assert_eq!(pomodoro.template_id, "blank-widget-pomodoro");
    assert!(pomodoro.is_widget);
    assert_eq!(pomodoro.kind, AppKind::Web);
    assert_eq!(pomodoro.suggested_name, "极简桌面番茄钟倒计时小组件");

    let sticky =
        select_starter_for_prompt("做一个透明磨砂桌面便签", PromptSurfaceHint::Auto, None).unwrap();
    assert_eq!(sticky.template_id, "blank-widget-notes");
    assert!(sticky.is_widget);

    let web_tool = select_starter_for_prompt(
        "做一个 JSON 格式化与 Diff 对比工具",
        PromptSurfaceHint::WebWindow,
        None,
    )
    .unwrap();
    assert_eq!(web_tool.template_id, "blank-web-vite");
    assert!(!web_tool.is_widget);
    assert_eq!(web_tool.suggested_name, "JSON 格式化与 Diff 对比工具");

    let forced_widget = select_starter_for_prompt(
        "实时汇率换算卡片",
        PromptSurfaceHint::DesktopWidget,
        Some("汇率卡片"),
    )
    .unwrap();
    assert_eq!(forced_widget.template_id, "blank-widget-notes");
    assert!(forced_widget.is_widget);
    assert_eq!(forced_widget.suggested_name, "汇率卡片");

    assert!(select_starter_for_prompt("   ", PromptSurfaceHint::Auto, None).is_err());
}
