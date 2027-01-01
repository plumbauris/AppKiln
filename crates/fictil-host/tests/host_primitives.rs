use fictil_core::{FictilRoot, Settings};
use fictil_host::{
    create_app_shortcuts, ensure_app_icon, inspect_storage_usage, is_generated_fallback_icon,
    prune_disk_saver, read_shortcut_info, remove_shortcuts, sanitize_shortcut_stem,
    AppStorageEntry, DiskSaverReport, HostError, IconSource, ShortcutOptions, ShortcutRequest,
    ShortcutRoots, StorageBreakdown,
};
use fictil_sandbox::{ArchiveType, RuntimeAsset, RuntimeCatalog, RuntimeKind, RuntimeManager};
use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write_test_png(path: &Path, width: u32, height: u32, rgba: [u8; 4]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            pixels.extend_from_slice(&rgba);
        }
        writer.write_image_data(&pixels).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn write_test_ico(path: &Path, size: u32, rgba: [u8; 4]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for _ in 0..(size * size) {
        pixels.extend_from_slice(&rgba);
    }
    let image = ico::IconImage::from_rgba_data(size, size, pixels);
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    dir.add_entry(ico::IconDirEntry::encode(&image).unwrap());
    let mut out = Vec::new();
    dir.write(&mut out).unwrap();
    fs::write(path, out).unwrap();
}

#[cfg(windows)]
fn create_junction(link: &Path, target: &Path) {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &target.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed for {}", link.display());
}

fn is_windows_reserved_device_stem(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem);
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

#[test]
fn shortcut_filename_sanitizes_reserved_devices_and_illegal_windows_chars() {
    let con = sanitize_shortcut_stem("CON", "a1b2c3d4");
    assert_eq!(con, "CON-a1b2c3d4");
    assert!(!is_windows_reserved_device_stem(&con));

    let nul = sanitize_shortcut_stem("NUL.", "a1b2c3d4");
    assert!(!is_windows_reserved_device_stem(&nul));
    assert!(!nul.ends_with('.'));

    let com1 = sanitize_shortcut_stem("com1.app", "a1b2c3d4");
    assert!(!is_windows_reserved_device_stem(&com1));

    let evil = sanitize_shortcut_stem("../../../Evil:App*?\"<>|\n\t", "a1b2c3d4");
    assert!(!evil.is_empty());
    assert!(!evil.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']));
    assert!(!evil.chars().any(char::is_control));
    assert!(!evil.contains(".."));

    assert_eq!(sanitize_shortcut_stem("   \t  ", "a1b2c3d4"), "a1b2c3d4");
    assert_eq!(sanitize_shortcut_stem("...", "a1b2c3d4"), "a1b2c3d4");
}

#[test]
fn com_shortcut_roundtrip_writes_exact_target_args_icon_and_aumid() {
    let tmp = tempfile::tempdir().unwrap();
    let desktop = tmp.path().join("Desktop");
    let start_menu = tmp.path().join("Programs").join("Fictil");
    let roots = ShortcutRoots {
        desktop_dir: Some(desktop.clone()),
        start_menu_app_dir: Some(start_menu.clone()),
    };

    let launcher_exe = tmp.path().join("bin").join("fictil-launcher.exe");
    let icon_path = tmp.path().join("sandboxes").join("demo01").join(".fictil").join("icon.ico");
    fs::create_dir_all(launcher_exe.parent().unwrap()).unwrap();
    fs::write(&launcher_exe, b"stub").unwrap();
    write_test_ico(&icon_path, 32, [184, 74, 39, 255]);

    let req = ShortcutRequest {
        app_id: "demo01".into(),
        app_name: "Demo App".into(),
        launcher_exe: launcher_exe.clone(),
        icon_path: icon_path.clone(),
        options: ShortcutOptions {
            create_desktop: true,
            create_start_menu: true,
        },
    };
    let created = create_app_shortcuts(&req, &roots).unwrap();
    assert_eq!(created.len(), 2);
    assert!(created[0].starts_with(&desktop));
    assert!(created[1].starts_with(&start_menu));

    for lnk in &created {
        let info = read_shortcut_info(lnk).unwrap();
        assert_eq!(
            fs::canonicalize(&info.target_path).unwrap(),
            fs::canonicalize(&launcher_exe).unwrap()
        );
        assert_eq!(info.arguments, "--app demo01");
        assert_eq!(
            fs::canonicalize(&info.working_dir).unwrap(),
            fs::canonicalize(launcher_exe.parent().unwrap()).unwrap()
        );
        assert_eq!(
            fs::canonicalize(&info.icon_path).unwrap(),
            fs::canonicalize(&icon_path).unwrap()
        );
        assert_eq!(info.aumid.as_deref(), Some("Fictil.App.demo01"));
    }

    // Creating a second app with the same display name must NOT clobber demo01's shortcuts.
    let req2 = ShortcutRequest {
        app_id: "demo02".into(),
        app_name: "Demo App".into(),
        launcher_exe: launcher_exe.clone(),
        icon_path: icon_path.clone(),
        options: ShortcutOptions {
            create_desktop: true,
            create_start_menu: true,
        },
    };
    let created2 = create_app_shortcuts(&req2, &roots).unwrap();
    assert_eq!(created2.len(), 2);
    assert_ne!(created[0], created2[0]);
    assert_ne!(created[1], created2[1]);
    assert_eq!(read_shortcut_info(&created[0]).unwrap().arguments, "--app demo01");
    assert_eq!(read_shortcut_info(&created2[0]).unwrap().arguments, "--app demo02");
    assert_eq!(
        read_shortcut_info(&created2[0]).unwrap().aumid.as_deref(),
        Some("Fictil.App.demo02")
    );
}

#[test]
fn remove_shortcuts_rejects_paths_outside_allowed_roots_non_lnk_and_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let desktop = tmp.path().join("Desktop");
    let start_menu = tmp.path().join("Programs").join("Fictil");
    let outside = tmp.path().join("Outside");
    fs::create_dir_all(&outside).unwrap();

    let roots = ShortcutRoots {
        desktop_dir: Some(desktop.clone()),
        start_menu_app_dir: Some(start_menu.clone()),
    };

    let launcher_exe = tmp.path().join("fictil-launcher.exe");
    let icon_path = tmp.path().join("icon.ico");
    fs::write(&launcher_exe, b"stub").unwrap();
    write_test_ico(&icon_path, 32, [184, 74, 39, 255]);

    let valid = create_app_shortcuts(
        &ShortcutRequest {
            app_id: "clean01".into(),
            app_name: "CleanMe".into(),
            launcher_exe,
            icon_path,
            options: ShortcutOptions {
                create_desktop: true,
                create_start_menu: true,
            },
        },
        &roots,
    )
    .unwrap();
    assert_eq!(valid.len(), 2);

    let ext_txt = outside.join("keep.txt");
    let ext_lnk = outside.join("external.lnk");
    fs::write(&ext_txt, "stay").unwrap();
    fs::write(&ext_lnk, "external-shortcut").unwrap();

    let desktop_txt = desktop.join("not-a-shortcut.txt");
    fs::write(&desktop_txt, "keep").unwrap();

    // Admin-free NTFS junction named with .lnk inside Desktop pointing to external dir.
    let junc_lnk = desktop.join("evil.lnk");
    #[cfg(windows)]
    create_junction(&junc_lnk, &outside);

    // NTFS junction directory inside Desktop containing an external .lnk.
    let junc_dir = desktop.join("ext_dir");
    #[cfg(windows)]
    create_junction(&junc_dir, &outside);
    let via_junc_lnk = junc_dir.join("external.lnk");

    // Nested .lnk inside a Desktop subfolder and traversal paths containing `..` must be rejected.
    let nested_dir = desktop.join("UserFolder");
    fs::create_dir_all(&nested_dir).unwrap();
    let nested_lnk = nested_dir.join("nested.lnk");
    fs::write(&nested_lnk, "user-subfolder-shortcut").unwrap();
    let traversal_lnk = nested_dir
        .join("..")
        .join(valid[0].file_name().unwrap());

    // Also test a true file symlink if the host allows non-admin symlink creation.
    let mut to_remove = vec![
        ext_txt.clone(),
        ext_lnk.clone(),
        desktop_txt.clone(),
        junc_lnk.clone(),
        via_junc_lnk.clone(),
        nested_lnk.clone(),
        traversal_lnk,
        valid[0].clone(),
        valid[1].clone(),
    ];
    #[cfg(windows)]
    let maybe_file_symlink = {
        let link = desktop.join("sym.lnk");
        if std::os::windows::fs::symlink_file(&ext_lnk, &link).is_ok() {
            to_remove.push(link.clone());
            Some(link)
        } else {
            None
        }
    };

    let removed = remove_shortcuts(&to_remove, &roots).unwrap();
    assert_eq!(removed, valid);

    assert!(ext_txt.exists());
    assert!(ext_lnk.exists());
    assert!(desktop_txt.exists());
    assert!(nested_lnk.exists(), "nested Desktop subfolder .lnk must not be removed");
    #[cfg(windows)]
    {
        assert!(junc_lnk.exists());
        assert!(via_junc_lnk.exists());
        if let Some(link) = maybe_file_symlink {
            assert!(link.exists());
        }
    }
    assert!(!valid[0].exists());
    assert!(!valid[1].exists());
    assert!(!start_menu.exists(), "empty Start Menu Fictil dir must be pruned");
}

#[test]
fn icon_pipeline_extracts_ico_converts_png_generates_fallback_and_blocks_symlink_escape() {
    let tmp = tempfile::tempdir().unwrap();

    // (a) Valid workspace public/favicon.ico -> ExtractedIco
    let sb_ico = tmp.path().join("sb_ico");
    write_test_ico(&sb_ico.join("workspace/public/favicon.ico"), 32, [10, 120, 200, 255]);
    let res_ico = ensure_app_icon(&sb_ico, "icoapp1", "IcoApp", None).unwrap();
    assert_eq!(res_ico.source, IconSource::ExtractedIco);
    assert_eq!(res_ico.icon_path, sb_ico.join(".fictil/icon.ico"));
    let parsed_ico = ico::IconDir::read(Cursor::new(fs::read(&res_ico.icon_path).unwrap())).unwrap();
    assert!(!parsed_ico.entries().is_empty());

    // (b) Valid workspace icon.png -> ConvertedPng with >= 2 sizes
    let sb_png = tmp.path().join("sb_png");
    write_test_png(&sb_png.join("workspace/icon.png"), 128, 128, [220, 80, 40, 255]);
    let res_png = ensure_app_icon(&sb_png, "pngapp1", "PngApp", None).unwrap();
    assert_eq!(res_png.source, IconSource::ConvertedPng);
    let parsed_png = ico::IconDir::read(Cursor::new(fs::read(&res_png.icon_path).unwrap())).unwrap();
    assert!(parsed_png.entries().len() >= 2);

    // (c) Empty workspace -> GeneratedFallback with 16, 32, 48, 256 px
    let sb_empty = tmp.path().join("sb_empty");
    fs::create_dir_all(sb_empty.join("workspace")).unwrap();
    let res_fb = ensure_app_icon(&sb_empty, "fbapp01", "FallbackApp", None).unwrap();
    assert_eq!(res_fb.source, IconSource::GeneratedFallback);
    let parsed_fb = ico::IconDir::read(Cursor::new(fs::read(&res_fb.icon_path).unwrap())).unwrap();
    let mut dims: Vec<u32> = parsed_fb.entries().iter().map(|e| e.width()).collect();
    dims.sort();
    assert_eq!(dims, vec![16, 32, 48, 256]);

    // (d) NTFS junction escaping workspace -> skipped on auto-discovery, rejected on explicit custom path
    let external = tmp.path().join("external_icons");
    write_test_ico(&external.join("favicon.ico"), 32, [255, 0, 255, 255]);
    let sb_escape = tmp.path().join("sb_escape");
    fs::create_dir_all(sb_escape.join("workspace")).unwrap();
    #[cfg(windows)]
    create_junction(&sb_escape.join("workspace").join("public"), &external);

    let res_skip = ensure_app_icon(&sb_escape, "escapp1", "EscapeApp", None).unwrap();
    assert_eq!(
        res_skip.source,
        IconSource::GeneratedFallback,
        "auto-discovery must skip NTFS junction public/favicon.ico"
    );

    let err_explicit = ensure_app_icon(
        &sb_escape,
        "escapp1",
        "EscapeApp",
        Some("public/favicon.ico"),
    )
    .unwrap_err();
    assert!(
        matches!(err_explicit, HostError::PathEscape(_)),
        "expected PathEscape, got {err_explicit:?}"
    );

    // Explicit traversal must also be rejected
    let err_traversal =
        ensure_app_icon(&sb_empty, "fbapp01", "FallbackApp", Some("../external_icons/favicon.ico"))
            .unwrap_err();
    assert!(matches!(err_traversal, HostError::PathEscape(_)));

    // (e) Nested package icon (e.g. CustomTkinter_icon_Windows.ico) is discovered automatically
    let sb_nested = tmp.path().join("sb_nested");
    let nested_ico = sb_nested.join("workspace/customtkinter/assets/icons/CustomTkinter_icon_Windows.ico");
    write_test_ico(&nested_ico, 32, [20, 110, 220, 255]);
    // Wide banner logo must not beat a real nested .ico
    write_test_png(
        &sb_nested.join("workspace/documentation_images/CustomTkinter_logo_dark.png"),
        400,
        100,
        [30, 30, 30, 255],
    );
    let res_nested = ensure_app_icon(&sb_nested, "ctkapp1", "CustomTkinter", None).unwrap();
    assert_eq!(res_nested.source, IconSource::ExtractedIco);
    assert!(!is_generated_fallback_icon(&sb_nested, "ctkapp1"));
    assert!(is_generated_fallback_icon(&sb_empty, "fbapp01"));

    // Exact serde snake_case contract
    assert_eq!(
        serde_json::to_value(IconSource::ExtractedIco).unwrap(),
        serde_json::json!("extracted_ico")
    );
    assert_eq!(
        serde_json::to_value(IconSource::ConvertedPng).unwrap(),
        serde_json::json!("converted_png")
    );
    assert!(
        serde_json::to_value(IconSource::GeneratedFallback).unwrap()
            == serde_json::json!("generated_fallback")
    );
}

#[test]
fn ensure_app_icon_rejects_valid_header_corrupt_payload_ico() {
    let tmp = tempfile::tempdir().unwrap();

    // Build a structurally valid single-entry .ico, then corrupt its image payload bytes
    // while keeping the 6-byte ICONDIR header and 16-byte ICONDIRENTRY intact.
    let valid_ico_path = tmp.path().join("valid.ico");
    write_test_ico(&valid_ico_path, 32, [10, 120, 200, 255]);
    let mut corrupt_ico = fs::read(&valid_ico_path).unwrap();
    assert!(corrupt_ico.len() > 22, "expected header + entry + payload");
    for byte in &mut corrupt_ico[22..] {
        *byte = 0xFF;
    }
    assert!(
        ico::IconDir::read(Cursor::new(&corrupt_ico)).is_ok_and(|d| !d.entries().is_empty()),
        "test fixture must keep a valid ICO directory header"
    );
    assert!(
        ico::IconDir::read(Cursor::new(&corrupt_ico))
            .unwrap()
            .entries()[0]
            .decode()
            .is_err(),
        "test fixture payload must fail decode"
    );

    // (a) Auto-discovery with corrupt public/favicon.ico + valid icon.png falls back to PNG.
    let sb_with_png = tmp.path().join("sb_corrupt_with_png");
    fs::create_dir_all(sb_with_png.join("workspace/public")).unwrap();
    fs::write(sb_with_png.join("workspace/public/favicon.ico"), &corrupt_ico).unwrap();
    write_test_png(
        &sb_with_png.join("workspace/icon.png"),
        64,
        64,
        [220, 80, 40, 255],
    );
    let res_png = ensure_app_icon(&sb_with_png, "corruptpng", "CorruptIcoWithPng", None).unwrap();
    assert_eq!(res_png.source, IconSource::ConvertedPng);

    // (b) Auto-discovery with corrupt public/favicon.ico and no PNG falls back to generated icon.
    let sb_no_png = tmp.path().join("sb_corrupt_no_png");
    fs::create_dir_all(sb_no_png.join("workspace/public")).unwrap();
    fs::write(sb_no_png.join("workspace/public/favicon.ico"), &corrupt_ico).unwrap();
    let res_fb = ensure_app_icon(&sb_no_png, "corruptfb", "CorruptIcoFallback", None).unwrap();
    assert_eq!(res_fb.source, IconSource::GeneratedFallback);

    // (c) Explicit custom_icon_rel pointing at corrupt .ico fails fast with HostError::Icon.
    let err = ensure_app_icon(
        &sb_no_png,
        "corruptfb",
        "CorruptIcoFallback",
        Some("public/favicon.ico"),
    )
    .unwrap_err();
    assert!(
        matches!(err, HostError::Icon(_)),
        "expected HostError::Icon for corrupt custom .ico, got {err:?}"
    );
}

#[test]
fn storage_inspection_and_disk_saver_skip_running_app_temp_and_ntfs_junctions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();

    // Populate caches/store/runtimes/temp/sandboxes
    fs::create_dir_all(root.store_dir().join("pnpm-store")).unwrap();
    fs::write(root.store_dir().join("pnpm-store/blob"), vec![1u8; 100]).unwrap();
    fs::create_dir_all(root.store_dir().join("uv-cache")).unwrap();
    fs::write(root.store_dir().join("uv-cache/wheel"), vec![2u8; 200]).unwrap();
    fs::create_dir_all(root.store_dir().join("uv-python")).unwrap();
    fs::write(root.store_dir().join("uv-python/py"), vec![3u8; 300]).unwrap();
    fs::create_dir_all(root.runtimes_dir().join("node")).unwrap();
    fs::write(root.runtimes_dir().join("node/node.exe"), vec![4u8; 400]).unwrap();

    let root_old_tmp = root.temp_dir().join("old.tmp");
    fs::write(&root_old_tmp, vec![5u8; 500]).unwrap();

    let run_temp = root.sandbox_dir("runapp").join("temp");
    let run_keep = run_temp.join("keep.tmp");
    fs::create_dir_all(&run_temp).unwrap();
    fs::write(&run_keep, vec![6u8; 600]).unwrap();

    let stop_dir = root.sandbox_dir("stopapp");
    let stop_clean = stop_dir.join("temp/clean.tmp");
    let stop_stay = stop_dir.join("userdata/stay.txt");
    fs::create_dir_all(stop_clean.parent().unwrap()).unwrap();
    fs::create_dir_all(stop_stay.parent().unwrap()).unwrap();
    fs::write(&stop_clean, vec![7u8; 700]).unwrap();
    fs::write(&stop_stay, vec![8u8; 800]).unwrap();

    // External folder linked via NTFS junction inside root temp/
    let external = tmp.path().join("external_target");
    fs::create_dir_all(&external).unwrap();
    let ext_file = external.join("huge.bin");
    fs::write(&ext_file, vec![9u8; 10_000]).unwrap();
    #[cfg(windows)]
    create_junction(&root.temp_dir().join("ext_link"), &external);

    let before: StorageBreakdown = inspect_storage_usage(&root).unwrap();
    assert_eq!(before.pnpm_store_bytes, 100);
    assert_eq!(before.uv_cache_bytes, 200);
    assert_eq!(before.uv_python_bytes, 300);
    assert_eq!(before.runtimes_bytes, 400);
    assert_eq!(before.sandboxes_total_bytes, 600 + 700 + 800);
    assert_eq!(before.temp_bytes, 500 + 600 + 700);
    assert_eq!(before.total_bytes, 100 + 200 + 300 + 400 + 500 + 600 + 700 + 800);
    assert_eq!(
        before.per_app_bytes,
        vec![
            AppStorageEntry {
                app_id: "runapp".into(),
                total_bytes: 600,
                temp_bytes: 600,
            },
            AppStorageEntry {
                app_id: "stopapp".into(),
                total_bytes: 1500,
                temp_bytes: 700,
            },
        ]
    );

    let runtimes = RuntimeManager::new(root.clone(), RuntimeCatalog::from_assets(vec![]));
    let report: DiskSaverReport =
        prune_disk_saver(&root, &runtimes, &Settings::default(), &["runapp".into()]).unwrap();
    assert_eq!(report.before_bytes, before.total_bytes);
    assert_eq!(report.temp_cleaned_bytes, 500 + 700);
    assert_eq!(report.reclaimed_bytes, 500 + 700);
    assert_eq!(report.after_bytes, before.total_bytes - (500 + 700));
    assert!(!report.pnpm_pruned);
    assert!(!report.uv_pruned);

    assert!(!root_old_tmp.exists());
    assert!(!stop_clean.exists());
    assert!(run_keep.exists(), "running app temp must be preserved");
    assert!(stop_stay.exists(), "stopped app userdata must be preserved");
    assert!(ext_file.exists(), "NTFS junction target must never be deleted");

    // Verify exact snake_case JSON serialization
    let breakdown_json = serde_json::to_value(&before).unwrap();
    assert!(breakdown_json.get("pnpm_store_bytes").is_some());
    assert!(breakdown_json.get("uv_cache_bytes").is_some());
    assert!(breakdown_json.get("uv_python_bytes").is_some());
    assert!(breakdown_json.get("runtimes_bytes").is_some());
    assert!(breakdown_json.get("sandboxes_total_bytes").is_some());
    assert!(breakdown_json.get("temp_bytes").is_some());
    assert!(breakdown_json.get("per_app_bytes").is_some());
    assert!(breakdown_json["per_app_bytes"][0].get("app_id").is_some());
    assert!(breakdown_json["per_app_bytes"][0].get("total_bytes").is_some());
    assert!(breakdown_json["per_app_bytes"][0].get("temp_bytes").is_some());

    let report_json = serde_json::to_value(&report).unwrap();
    assert!(report_json.get("reclaimed_bytes").is_some());
    assert!(report_json.get("before_bytes").is_some());
    assert!(report_json.get("after_bytes").is_some());
    assert!(report_json.get("pnpm_pruned").is_some());
    assert!(report_json.get("uv_pruned").is_some());
    assert!(report_json.get("temp_cleaned_bytes").is_some());
    assert!(report_json.get("warnings").is_some());

    // Avoid unused PathBuf warning when non-windows
    let _ = PathBuf::new();
}

#[cfg(windows)]
fn compile_stub_exe(src: &str, out_exe: &Path) {
    if let Some(parent) = out_exe.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let src_path = out_exe.with_extension("rs");
    fs::write(&src_path, src).unwrap();
    let output = Command::new("rustc")
        .args(["--edition", "2021", "-O", "-o"])
        .arg(out_exe)
        .arg(&src_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "rustc stub compile failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(windows)]
#[test]
fn disk_saver_executes_prune_subprocesses_with_isolated_env_and_captures_warnings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("FictilPrune")).unwrap();
    root.ensure_layout().unwrap();
    fs::create_dir_all(root.store_dir().join("pnpm-store")).unwrap();
    fs::create_dir_all(root.store_dir().join("uv-cache")).unwrap();

    let env_dump = tmp.path().join("pnpm_env.txt");
    let pnpm_dir = root.runtimes_dir().join("pnpm");
    let pnpm_exe = pnpm_dir.join("pnpm.exe");
    let pnpm_stub = format!(
        r#"
use std::env;
use std::fs;
fn main() {{
    let args: Vec<String> = env::args().skip(1).collect();
    let mut lines = vec![format!("ARGS={{}}", args.join(" "))];
    for (k, v) in env::vars() {{
        lines.push(format!("{{k}}={{v}}"));
    }}
    fs::write(r"{}", lines.join("\n")).unwrap();
}}
"#,
        env_dump.display()
    );
    compile_stub_exe(&pnpm_stub, &pnpm_exe);
    fs::write(pnpm_dir.join(".version"), "test-1").unwrap();

    let uv_dir = root.runtimes_dir().join("uv");
    let uv_exe = uv_dir.join("uv.exe");
    let uv_stub = r#"
fn main() {
    eprintln!("simulated uv prune warning detail");
    std::process::exit(3);
}
"#;
    compile_stub_exe(uv_stub, &uv_exe);
    fs::write(uv_dir.join(".version"), "test-1").unwrap();

    let catalog = RuntimeCatalog::from_assets(vec![
        RuntimeAsset {
            kind: RuntimeKind::Pnpm,
            version: "test-1".into(),
            urls_global: vec![],
            urls_china: vec![],
            sha256: "0".repeat(64),
            archive_type: ArchiveType::RawBinary,
            binary_rel_path: "pnpm.exe".into(),
        },
        RuntimeAsset {
            kind: RuntimeKind::Uv,
            version: "test-1".into(),
            urls_global: vec![],
            urls_china: vec![],
            sha256: "0".repeat(64),
            archive_type: ArchiveType::RawBinary,
            binary_rel_path: "uv.exe".into(),
        },
    ]);
    let runtimes = RuntimeManager::new(root.clone(), catalog);

    let report = prune_disk_saver(&root, &runtimes, &Settings::default(), &[]).unwrap();
    assert!(report.pnpm_pruned, "expected pnpm_pruned=true, got {report:?}");
    assert!(!report.uv_pruned, "expected uv_pruned=false, got {report:?}");
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("simulated uv prune warning detail")),
        "expected uv stderr warning in {:?}",
        report.warnings
    );

    let raw_env = fs::read_to_string(&env_dump).unwrap();
    let mut vars = HashMap::new();
    for line in raw_env.lines() {
        if let Some((k, v)) = line.split_once('=') {
            vars.insert(k.to_ascii_uppercase(), v.to_string());
        }
    }
    assert_eq!(vars.get("ARGS").map(String::as_str), Some("store prune"));

    let expected_root = root.root().to_string_lossy().to_ascii_lowercase();
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "PNPM_STORE_DIR",
        "UV_CACHE_DIR",
        "UV_PYTHON_INSTALL_DIR",
    ] {
        let val = vars
            .get(key)
            .unwrap_or_else(|| panic!("missing env var {key} in {raw_env}"));
        assert!(
            val.to_ascii_lowercase().starts_with(&expected_root),
            "expected {key}={val} to be isolated under {expected_root}"
        );
    }
    assert!(vars.contains_key("HOMEDRIVE"));
    assert!(vars.contains_key("HOMEPATH"));
    assert!(vars.get("PATH").is_some_and(|p| p.contains("System32")));
}
