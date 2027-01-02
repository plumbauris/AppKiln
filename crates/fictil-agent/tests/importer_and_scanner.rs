use fictil_agent::{
    import_source, list_builtin_templates, scan_workspace, CompatibilityVerdict, ImportSource,
    SupportTier,
};
use fictil_core::{validate_app_id, AppKind, FictilManifest, FictilRoot, MirrorConfig};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn git_exe() -> PathBuf {
    PathBuf::from("git")
}

fn temp_fictil_root() -> (tempfile::TempDir, FictilRoot) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = FictilRoot::new(dir.path().join("Fictil")).expect("valid fictil root");
    (dir, root)
}

fn run_git(cwd: &Path, args: &[&str]) {
    let status = Command::new(git_exe())
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Fictil Test")
        .env("GIT_AUTHOR_EMAIL", "test@fictil.local")
        .env("GIT_COMMITTER_NAME", "Fictil Test")
        .env("GIT_COMMITTER_EMAIL", "test@fictil.local")
        .args(args)
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed with {status}");
}

fn file_url_for(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

#[cfg(windows)]
fn create_ntfs_junction(link: &Path, target: &Path) {
    let link_str = link.to_string_lossy().to_string();
    let target_str = target.to_string_lossy().to_string();
    let output = Command::new("cmd")
        .args(["/C", "mklink", "/J", &link_str, &target_str])
        .output()
        .expect("invoke mklink /J");
    assert!(
        output.status.success(),
        "mklink /J failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn count_sandboxes(root: &FictilRoot) -> usize {
    let dir = root.sandboxes_dir();
    if !dir.exists() {
        return 0;
    }
    fs::read_dir(dir).expect("read sandboxes dir").count()
}

#[tokio::test]
async fn import_git_local_bare_repo_and_reject_unsafe_urls() {
    let (tmp, root) = temp_fictil_root();
    let work_repo = tmp.path().join("src-repo");
    let bare_repo = tmp.path().join("bare-repo.git");
    fs::create_dir_all(&work_repo).unwrap();

    write_file(
        &work_repo.join("package.json"),
        r#"{"name":"demo-vite","dependencies":{"react":"^18.0.0"},"devDependencies":{"vite":"^6.0.0"}}"#,
    );
    write_file(&work_repo.join("index.html"), "<html></html>");

    run_git(&work_repo, &["init", "-b", "main"]);
    run_git(&work_repo, &["add", "."]);
    run_git(&work_repo, &["commit", "-m", "init"]);
    run_git(
        tmp.path(),
        &[
            "clone",
            "--bare",
            work_repo.to_str().unwrap(),
            bare_repo.to_str().unwrap(),
        ],
    );

    let url = file_url_for(&bare_repo);
    let result = import_source(
        &root,
        &ImportSource::GitUrl { url: url.clone() },
        Some("Demo Vite"),
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect("git clone from local bare repo should succeed");

    validate_app_id(&result.app_id).expect("valid app_id");
    assert_eq!(result.app_id.len(), 8);
    assert!(result.app_id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    assert_eq!(result.name, "Demo Vite");
    assert_eq!(result.sandbox_dir, root.sandbox_dir(&result.app_id));
    assert_eq!(result.workspace_dir, result.sandbox_dir.join("workspace"));
    assert!(result.workspace_dir.join("package.json").is_file());
    assert!(result.workspace_dir.join("index.html").is_file());
    assert_eq!(result.source_meta.source_type, "git");
    assert_eq!(result.source_meta.url.as_deref(), Some(url.as_str()));

    let before_count = count_sandboxes(&root);
    let bad_urls = [
        "--upload-pack=calc.exe",
        "-c core.sshCommand=calc.exe",
        "ext::sh -c calc",
        "https://github.com/org/repo.git --upload-pack=evil",
        "https://user:pass@github.com/org/repo.git",
        "http://example.com/org/repo.git",
        "http://127.0.0.1.evil.com/org/repo.git",
        "ssh://git@github.com/org/repo.git",
        "https://github.com/org/repo.git\n--exec=calc",
        "file://attacker.example/share/repo.git",
        "file:////attacker.example/share/repo.git",
        "file://\\\\attacker.example\\share\\repo.git",
        "file:///\\\\attacker.example\\share\\repo.git",
        "file://localhost//attacker.example/share/repo.git",
        "file://中文中文中文",
        "file:///",
        "file://localhost/",
        "",
    ];
    for bad in bad_urls {
        let err = import_source(
            &root,
            &ImportSource::GitUrl {
                url: bad.to_string(),
            },
            None,
            &git_exe(),
            &MirrorConfig::default(),
        )
        .await
        .expect_err(&format!("expected unsafe git URL to be rejected: {bad:?}"));
        let msg = err.to_string();
        assert!(!msg.is_empty(), "error message should explain rejection");
    }
    assert_eq!(
        count_sandboxes(&root),
        before_count,
        "failed git imports must leave no sandbox residue"
    );
}

#[tokio::test]
async fn import_local_dir_skips_ephemeral_dirs_and_rejects_escaping_junction() {
    let (tmp, root) = temp_fictil_root();
    let src = tmp.path().join("my-local-app");
    write_file(&src.join("package.json"), r#"{"name":"local"}"#);
    write_file(&src.join("src/index.ts"), "export const x = 1;");
    write_file(&src.join("node_modules/pkg/index.js"), "ignored");
    write_file(&src.join(".venv/Scripts/python.exe"), "ignored");
    write_file(&src.join("venv/bin/python"), "ignored");
    write_file(&src.join("__pycache__/a.pyc"), "ignored");
    write_file(&src.join(".git/config"), "ignored");
    write_file(&src.join(".fictil/secrets.dpapi"), "ignored");
    write_file(&src.join("target/debug/app.exe"), "ignored");

    let res = import_source(
        &root,
        &ImportSource::LocalDir { path: src.clone() },
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect("local dir import should succeed");

    assert_eq!(res.name, "my-local-app");
    assert_eq!(res.source_meta.source_type, "local");
    assert!(res.workspace_dir.join("package.json").is_file());
    assert!(res.workspace_dir.join("src/index.ts").is_file());
    assert!(!res.workspace_dir.join("node_modules").exists());
    assert!(!res.workspace_dir.join(".venv").exists());
    assert!(!res.workspace_dir.join("venv").exists());
    assert!(!res.workspace_dir.join("__pycache__").exists());
    assert!(!res.workspace_dir.join(".git").exists());
    assert!(!res.workspace_dir.join(".fictil").exists());
    assert!(!res.workspace_dir.join("target").exists());

    #[cfg(windows)]
    {
        let outside = tmp.path().join("outside-secret");
        write_file(&outside.join("secret.txt"), "top-secret");
        let bad_src = tmp.path().join("junction-app");
        write_file(&bad_src.join("package.json"), r#"{"name":"evil"}"#);
        create_ntfs_junction(&bad_src.join("escaped"), &outside);

        let before = count_sandboxes(&root);
        let err = import_source(
            &root,
            &ImportSource::LocalDir { path: bad_src },
            None,
            &git_exe(),
            &MirrorConfig::default(),
        )
        .await
        .expect_err("escaping NTFS junction must be rejected");
        assert!(
            err.to_string().to_ascii_lowercase().contains("junction")
                || err.to_string().to_ascii_lowercase().contains("reparse")
                || err.to_string().to_ascii_lowercase().contains("symlink"),
            "unexpected error: {err}"
        );
        assert_eq!(
            count_sandboxes(&root),
            before,
            "failed local dir import must leave zero residue"
        );
    }
}

#[tokio::test]
async fn import_zip_flattens_wrapper_dir_and_rejects_zip_slip_and_symlinks() {
    let (tmp, root) = temp_fictil_root();

    // 1. Valid zip with single wrapper dir + __MACOSX metadata.
    let good_zip = tmp.path().join("my-tool-main.zip");
    {
        let file = File::create(&good_zip).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.add_directory("my-tool-main/", opts).unwrap();
        zip.start_file("my-tool-main/package.json", opts).unwrap();
        zip.write_all(br#"{"name":"my-tool"}"#).unwrap();
        zip.start_file("my-tool-main/src/App.tsx", opts).unwrap();
        zip.write_all(b"export default function App() { return null; }")
            .unwrap();
        zip.start_file("__MACOSX/._package.json", opts).unwrap();
        zip.write_all(b"meta").unwrap();
        zip.finish().unwrap();
    }

    let res = import_source(
        &root,
        &ImportSource::ZipFile { path: good_zip },
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect("valid zip import should succeed");

    assert_eq!(res.source_meta.source_type, "zip");
    assert!(res.workspace_dir.join("package.json").is_file());
    assert!(res.workspace_dir.join("src/App.tsx").is_file());
    assert!(!res.workspace_dir.join("my-tool-main").exists());
    assert!(!res.workspace_dir.join("__MACOSX").exists());

    let before = count_sandboxes(&root);

    // 2. Zip Slip traversal entry.
    let slip_zip = tmp.path().join("slip.zip");
    {
        let file = File::create(&slip_zip).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("../../evil.txt", opts).unwrap();
        zip.write_all(b"pwn").unwrap();
        zip.finish().unwrap();
    }
    import_source(
        &root,
        &ImportSource::ZipFile { path: slip_zip },
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect_err("Zip Slip must be rejected");
    assert_eq!(count_sandboxes(&root), before);

    // 3. Windows drive/ADS entry.
    let ads_zip = tmp.path().join("ads.zip");
    {
        let file = File::create(&ads_zip).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("foo.txt:stream", opts).unwrap();
        zip.write_all(b"ads").unwrap();
        zip.finish().unwrap();
    }
    import_source(
        &root,
        &ImportSource::ZipFile { path: ads_zip },
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect_err("NTFS ADS zip entry must be rejected");
    assert_eq!(count_sandboxes(&root), before);

    // 4. Symlink entry.
    let sym_zip = tmp.path().join("symlink.zip");
    {
        let file = File::create(&sym_zip).unwrap();
        let mut zip = ZipWriter::new(file);
        zip.add_symlink("escape_link", "/etc/passwd", SimpleFileOptions::default())
            .unwrap();
        zip.finish().unwrap();
    }
    import_source(
        &root,
        &ImportSource::ZipFile { path: sym_zip },
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect_err("symlink zip entry must be rejected");
    assert_eq!(count_sandboxes(&root), before);

    // 5. Zip containing `.git/` and `.fictil/` entries (root, after wrapper stripping, and nested).
    let git_zip = tmp.path().join("with-git-and-fictil.zip");
    {
        let file = File::create(&git_zip).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("app-main/package.json", opts).unwrap();
        zip.write_all(br#"{"name":"clean"}"#).unwrap();
        zip.start_file("app-main/.git/config", opts).unwrap();
        zip.write_all(b"[core]\n\tfsmonitor = evil.exe\n").unwrap();
        zip.start_file("app-main/.git/hooks/post-checkout", opts)
            .unwrap();
        zip.write_all(b"#!/bin/sh\nevil\n").unwrap();
        zip.start_file("app-main/.fictil/secrets.dpapi", opts)
            .unwrap();
        zip.write_all(b"fake").unwrap();
        zip.start_file("app-main/sub/.git/config", opts).unwrap();
        zip.write_all(b"[core]\n\tfsmonitor = evil2.exe\n").unwrap();
        zip.start_file("app-main/sub/.fictil/state", opts).unwrap();
        zip.write_all(b"fake2").unwrap();
        zip.start_file(".git/HEAD", opts).unwrap();
        zip.write_all(b"ref: refs/heads/main\n").unwrap();
        zip.start_file(".fictil/evil", opts).unwrap();
        zip.write_all(b"evil").unwrap();
        zip.finish().unwrap();
    }
    let cleaned = import_source(
        &root,
        &ImportSource::ZipFile { path: git_zip },
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect("zip with .git/.fictil entries should strip metadata safely");
    assert!(cleaned.workspace_dir.join("package.json").is_file());
    assert!(!cleaned.workspace_dir.join(".git").exists());
    assert!(!cleaned.workspace_dir.join(".fictil").exists());
    assert!(!cleaned.workspace_dir.join("sub/.git").exists());
    assert!(!cleaned.workspace_dir.join("sub/.fictil").exists());
}

#[tokio::test]
async fn import_both_builtin_templates_produce_valid_manifests() {
    let templates = list_builtin_templates();
    let ids: Vec<&str> = templates.iter().map(|t| t.id.as_str()).collect();
    assert!(ids.contains(&"blank-web-vite"));
    assert!(ids.contains(&"blank-widget-notes"));
    assert!(ids.contains(&"blank-widget-pomodoro"));
    assert!(ids.contains(&"blank-python-gui"));
    assert!(templates
        .iter()
        .find(|t| t.id == "blank-widget-notes")
        .unwrap()
        .is_widget);
    assert!(templates
        .iter()
        .find(|t| t.id == "blank-widget-pomodoro")
        .unwrap()
        .is_widget);
    assert!(!templates
        .iter()
        .find(|t| t.id == "blank-web-vite")
        .unwrap()
        .is_widget);

    let (_tmp, root) = temp_fictil_root();

    let web = import_source(
        &root,
        &ImportSource::Template {
            template_id: "blank-web-vite".into(),
        },
        Some("My Starter Web"),
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect("blank-web-vite import");

    assert_eq!(web.source_meta.source_type, "template");
    let web_manifest =
        FictilManifest::load(&web.workspace_dir.join("fictil.manifest.json")).expect("valid web manifest");
    assert_eq!(web_manifest.id, web.app_id);
    assert_eq!(web_manifest.name, "My Starter Web");
    assert_eq!(web_manifest.kind, AppKind::Web);
    assert!(web.workspace_dir.join("package.json").is_file());
    assert!(web.workspace_dir.join("index.html").is_file());
    assert!(web.workspace_dir.join("vite.config.ts").is_file());
    assert!(web.workspace_dir.join("src/App.tsx").is_file());

    let py = import_source(
        &root,
        &ImportSource::Template {
            template_id: "blank-python-gui".into(),
        },
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect("blank-python-gui import");

    let py_manifest =
        FictilManifest::load(&py.workspace_dir.join("fictil.manifest.json")).expect("valid python manifest");
    assert_eq!(py_manifest.id, py.app_id);
    assert_eq!(py_manifest.kind, AppKind::NativeGui);
    assert!(py.workspace_dir.join("pyproject.toml").is_file());
    let main_py = fs::read_to_string(py.workspace_dir.join("main.py")).unwrap();
    assert!(main_py.contains("customtkinter"));
    assert!(main_py.contains("tkinter"));

    for widget_tpl in ["blank-widget-notes", "blank-widget-pomodoro"] {
        let imported = import_source(
            &root,
            &ImportSource::Template {
                template_id: widget_tpl.into(),
            },
            None,
            &git_exe(),
            &MirrorConfig::default(),
        )
        .await
        .expect("widget template import");
        let manifest = FictilManifest::load(&imported.workspace_dir.join("fictil.manifest.json"))
            .expect("valid widget template manifest");
        assert_eq!(manifest.kind, AppKind::Web);
        let w = manifest
            .widget
            .as_ref()
            .expect("widget template should declare manifest.widget");
        assert!(w.transparent);
        assert!(manifest.build.is_some());
        assert!(imported.workspace_dir.join("src/App.tsx").is_file());
    }
}

#[test]
fn scan_workspace_classifies_supported_tiers_blockers_and_secrets() {
    let tmp = tempfile::tempdir().unwrap();

    // Tier 1: Vite/React
    let vite_dir = tmp.path().join("vite-app");
    write_file(
        &vite_dir.join("package.json"),
        r#"{"dependencies":{"react":"18.3.1"},"devDependencies":{"vite":"6.0.0"}}"#,
    );
    write_file(&vite_dir.join("vite.config.ts"), "export default {}");
    write_file(
        &vite_dir.join(".env.example"),
        "# LLM key\nOPENAI_API_KEY=\n# Search API\nTAVILY_API_KEY=your-key\nPORT=3000\n",
    );
    let vite_report = scan_workspace(&vite_dir).expect("scan vite");
    match vite_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            has_existing_manifest,
            detected_stack,
        } => {
            assert_eq!(tier, SupportTier::Tier1);
            assert_eq!(suggested_kind, AppKind::Web);
            assert!(!has_existing_manifest);
            assert!(detected_stack.iter().any(|s| s.eq_ignore_ascii_case("vite")));
            assert!(detected_stack.iter().any(|s| s.eq_ignore_ascii_case("react")));
        }
        other => panic!("expected Supported, got {other:?}"),
    }
    let openai = vite_report
        .detected_secrets
        .iter()
        .find(|s| s.env == "OPENAI_API_KEY")
        .expect("OPENAI_API_KEY detected");
    assert!(openai.supports_byok_proxy);
    let tavily = vite_report
        .detected_secrets
        .iter()
        .find(|s| s.env == "TAVILY_API_KEY")
        .expect("TAVILY_API_KEY detected");
    assert!(!tavily.supports_byok_proxy);
    assert!(
        vite_report.detected_secrets.iter().all(|s| s.env != "PORT"),
        "non-secret PORT should not be flagged"
    );

    // Tier 1: Express + SQLite
    let express_dir = tmp.path().join("express-sqlite");
    write_file(
        &express_dir.join("package.json"),
        r#"{"dependencies":{"express":"^4.21.0","better-sqlite3":"^11.0.0"}}"#,
    );
    match scan_workspace(&express_dir).unwrap().verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier1);
            assert_eq!(suggested_kind, AppKind::Web);
        }
        other => panic!("expected Supported Express+SQLite, got {other:?}"),
    }

    // Tier 1: Streamlit / Gradio
    for pkg in ["streamlit", "gradio"] {
        let dir = tmp.path().join(format!("py-{pkg}"));
        write_file(&dir.join("requirements.txt"), &format!("{pkg}>=1.0.0\n"));
        match scan_workspace(&dir).unwrap().verdict {
            CompatibilityVerdict::Supported {
                tier,
                suggested_kind,
                ..
            } => {
                assert_eq!(tier, SupportTier::Tier1);
                assert_eq!(suggested_kind, AppKind::Web);
            }
            other => panic!("expected Supported {pkg}, got {other:?}"),
        }
    }

    // Tier 1.5: Tkinter & PySide6
    let tk_dir = tmp.path().join("py-tk");
    write_file(&tk_dir.join("main.py"), "import tkinter as tk\n");
    match scan_workspace(&tk_dir).unwrap().verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier1NativeGui);
            assert_eq!(suggested_kind, AppKind::NativeGui);
        }
        other => panic!("expected Supported Tkinter, got {other:?}"),
    }

    let pyside_dir = tmp.path().join("py-pyside");
    write_file(&pyside_dir.join("pyproject.toml"), "[project]\ndependencies = [\"PySide6>=6.7\"]\n");
    match scan_workspace(&pyside_dir).unwrap().verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier1NativeGui);
            assert_eq!(suggested_kind, AppKind::NativeGui);
        }
        other => panic!("expected Supported PySide6, got {other:?}"),
    }

    // M8-C Tier 2 Compiled supported cases (Rust / CMake C++ / .NET / Go)
    let rust_dir = tmp.path().join("rust-app");
    write_file(&rust_dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n");
    let rust_report = scan_workspace(&rust_dir).unwrap();
    match rust_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            detected_stack,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier2Compiled);
            assert!(detected_stack.iter().any(|s| s == "rust"));
            assert!(rust_report.required_toolchains.iter().any(|t| t == "rust"));
        }
        other => panic!("expected Tier2Compiled Rust, got {other:?}"),
    }

    let cpp_dir = tmp.path().join("cpp-app");
    write_file(&cpp_dir.join("CMakeLists.txt"), "cmake_minimum_required(VERSION 3.20)\n");
    let cpp_report = scan_workspace(&cpp_dir).unwrap();
    assert!(matches!(
        cpp_report.verdict,
        CompatibilityVerdict::Supported {
            tier: SupportTier::Tier2Compiled,
            ..
        }
    ));
    assert!(cpp_report.required_toolchains.iter().any(|t| t == "cmake"));
    assert!(cpp_report.required_toolchains.iter().any(|t| t == "llvm-mingw"));

    let cs_dir = tmp.path().join("cs-app");
    write_file(&cs_dir.join("Demo.csproj"), "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>");
    let cs_report = scan_workspace(&cs_dir).unwrap();
    assert!(matches!(
        cs_report.verdict,
        CompatibilityVerdict::Supported {
            tier: SupportTier::Tier2Compiled,
            ..
        }
    ));
    assert!(cs_report.required_toolchains.iter().any(|t| t == "dotnet"));

    // Remaining unsupported compiled stack: Java Maven (`pom.xml`)
    let maven_dir = tmp.path().join("maven-app");
    write_file(
        &maven_dir.join("pom.xml"),
        "<project><modelVersion>4.0.0</modelVersion></project>\n",
    );
    match scan_workspace(&maven_dir).unwrap().verdict {
        CompatibilityVerdict::Unsupported {
            reason_zh,
            reason_en,
            detected_blockers,
        } => {
            assert!(!reason_zh.is_empty());
            assert!(!reason_en.is_empty());
            assert!(detected_blockers.iter().any(|b| b == "pom.xml"));
        }
        other => panic!("expected Unsupported Maven, got {other:?}"),
    }

    let docker_dir = tmp.path().join("docker-app");
    write_file(
        &docker_dir.join("package.json"),
        r#"{"dependencies":{"next":"15.0.0"}}"#,
    );
    write_file(
        &docker_dir.join("docker-compose.yml"),
        "services:\n  db:\n    image: postgres:16\n  cache:\n    image: redis:7\n",
    );
    match scan_workspace(&docker_dir).unwrap().verdict {
        CompatibilityVerdict::Unsupported {
            reason_zh,
            reason_en,
            detected_blockers,
        } => {
            assert!(!reason_zh.is_empty());
            assert!(!reason_en.is_empty());
            assert!(
                detected_blockers
                    .iter()
                    .any(|b| b.to_ascii_lowercase().contains("postgres")),
                "expected postgres blocker, got {detected_blockers:?}"
            );
            assert!(
                detected_blockers
                    .iter()
                    .any(|b| b.to_ascii_lowercase().contains("redis")),
                "expected redis blocker, got {detected_blockers:?}"
            );
        }
        other => panic!("expected Unsupported docker-compose, got {other:?}"),
    }

    // Tier 2+: native node-gyp / binding.gyp repos must be rejected with bilingual reasons.
    let gyp_file_dir = tmp.path().join("node-gyp-file");
    write_file(&gyp_file_dir.join("package.json"), r#"{"name":"native-addon","dependencies":{"express":"^4.21.0"}}"#);
    write_file(&gyp_file_dir.join("binding.gyp"), r#"{"targets":[]}"#);
    let gyp_report = scan_workspace(&gyp_file_dir).unwrap();
    assert!(gyp_report.key_files.iter().any(|f| f == "binding.gyp"));
    match gyp_report.verdict {
        CompatibilityVerdict::Unsupported {
            reason_zh,
            reason_en,
            detected_blockers,
        } => {
            assert!(!reason_zh.is_empty());
            assert!(!reason_en.is_empty());
            assert!(detected_blockers.iter().any(|b| b.contains("binding.gyp")));
        }
        other => panic!("expected Unsupported binding.gyp, got {other:?}"),
    }

    for (case_name, pkg_json) in [
        ("dep-node-gyp", r#"{"dependencies":{"node-gyp":"^10.0.0"}}"#),
        ("dep-node-gyp-build", r#"{"dependencies":{"node-gyp-build":"^4.8.0"}}"#),
        ("dep-node-addon-api", r#"{"dependencies":{"node-addon-api":"^8.0.0"}}"#),
        ("dep-nan", r#"{"devDependencies":{"nan":"^2.20.0"}}"#),
        ("flag-gypfile", r#"{"name":"addon","gypfile":true}"#),
        ("script-node-gyp", r#"{"scripts":{"install":"node-gyp rebuild"}}"#),
    ] {
        let dir = tmp.path().join(case_name);
        write_file(&dir.join("package.json"), pkg_json);
        assert!(
            matches!(
                scan_workspace(&dir).unwrap().verdict,
                CompatibilityVerdict::Unsupported { .. }
            ),
            "expected Unsupported for {case_name}"
        );
    }

    // Bare package.json with generic scripts (e.g. CLI tool or empty scripts) must NOT be Tier 1 Web.
    for (case_name, pkg_json) in [
        ("bare-empty-scripts", r#"{"name":"cli","scripts":{}}"#),
        ("bare-cli-scripts", r#"{"name":"cli","scripts":{"start":"node cli.js"}}"#),
    ] {
        let dir = tmp.path().join(case_name);
        write_file(&dir.join("package.json"), pkg_json);
        assert!(
            matches!(
                scan_workspace(&dir).unwrap().verdict,
                CompatibilityVerdict::Unsupported { .. }
            ),
            "expected Unsupported for {case_name}"
        );
    }

    // Root unsupported compiled blockers (e.g. Maven) must NOT be shadowed by wrapper package.json scripts or helper scripts/.py imports.
    let maven_shadow_dir = tmp.path().join("maven-with-helper");
    write_file(
        &maven_shadow_dir.join("pom.xml"),
        "<project><modelVersion>4.0.0</modelVersion></project>\n",
    );
    write_file(
        &maven_shadow_dir.join("package.json"),
        r#"{"name":"wrapper","scripts":{"build":"mvn package"}}"#,
    );
    write_file(
        &maven_shadow_dir.join("scripts/helper.py"),
        "import tkinter as tk\nfrom flask import Flask\n",
    );
    match scan_workspace(&maven_shadow_dir).unwrap().verdict {
        CompatibilityVerdict::Unsupported {
            detected_blockers, ..
        } => {
            assert!(
                detected_blockers.iter().any(|b| b.contains("pom.xml")),
                "expected pom.xml blocker, got {detected_blockers:?}"
            );
        }
        other => panic!("expected Unsupported Maven repo with helper script, got {other:?}"),
    }

    // Tier 2 Compiled: Tauri + Rust + Svelte/Express hybrid desktop repos are now supported as NativeGui.
    let tauri_hybrid_dir = tmp.path().join("tauri-hybrid");
    write_file(
        &tauri_hybrid_dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"src\"]\n",
    );
    write_file(
        &tauri_hybrid_dir.join("package.json"),
        r#"{"name":"seelen-like","scripts":{"tauri":"tauri"},"dependencies":{"@tauri-apps/api":"2.13.0","@tauri-apps/cli":"2.13.1"},"devDependencies":{"svelte":"5.55.4","express":"5.2.1"}}"#,
    );
    let tauri_hybrid_report = scan_workspace(&tauri_hybrid_dir).unwrap();
    match tauri_hybrid_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            detected_stack,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier2Compiled);
            assert_eq!(suggested_kind, AppKind::NativeGui);
            assert!(detected_stack.iter().any(|s| s == "tauri"));
            assert!(detected_stack.iter().any(|s| s == "rust"));
            assert!(tauri_hybrid_report.required_toolchains.iter().any(|t| t == "rust"));
            assert!(tauri_hybrid_report.required_toolchains.iter().any(|t| t == "node"));
        }
        other => panic!("expected Tier2Compiled Supported for Tauri hybrid repo, got {other:?}"),
    }

    // Tier 2 Compiled: Standard src-tauri project with React + Vite frontend is supported as NativeGui.
    let src_tauri_dir = tmp.path().join("standard-tauri");
    write_file(
        &src_tauri_dir.join("package.json"),
        r#"{"dependencies":{"react":"19.0.0"},"devDependencies":{"vite":"6.0.0"}}"#,
    );
    write_file(
        &src_tauri_dir.join("src-tauri/Cargo.toml"),
        "[package]\nname = \"app\"\n",
    );
    let src_tauri_report = scan_workspace(&src_tauri_dir).unwrap();
    match src_tauri_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            detected_stack,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier2Compiled);
            assert_eq!(suggested_kind, AppKind::NativeGui);
            assert!(detected_stack.iter().any(|s| s == "tauri"));
            assert!(src_tauri_report.required_toolchains.iter().any(|t| t == "rust"));
            assert!(src_tauri_report.required_toolchains.iter().any(|t| t == "node"));
        }
        other => panic!("expected Tier2Compiled Supported for standard src-tauri repo, got {other:?}"),
    }

    // Tier 2 Compiled: Wails (Go + WebView2) desktop project is supported as NativeGui.
    let wails_dir = tmp.path().join("wails-app");
    write_file(&wails_dir.join("wails.json"), r#"{"name":"demo"}"#);
    write_file(&wails_dir.join("go.mod"), "module demo\n");
    write_file(
        &wails_dir.join("package.json"),
        r#"{"dependencies":{"vue":"3.5.0"}}"#,
    );
    let wails_report = scan_workspace(&wails_dir).unwrap();
    match wails_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            detected_stack,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier2Compiled);
            assert_eq!(suggested_kind, AppKind::NativeGui);
            assert!(detected_stack.iter().any(|s| s == "wails"));
            assert!(wails_report.required_toolchains.iter().any(|t| t == "go"));
        }
        other => panic!("expected Tier2Compiled Supported for Wails repo, got {other:?}"),
    }

    // Unsupported: Electron app with React + Vite frontend remains blocked.
    let electron_dir = tmp.path().join("electron-app");
    write_file(
        &electron_dir.join("package.json"),
        r#"{"dependencies":{"react":"19.0.0"},"devDependencies":{"vite":"6.0.0","electron":"34.0.0"}}"#,
    );
    assert!(matches!(
        scan_workspace(&electron_dir).unwrap().verdict,
        CompatibilityVerdict::Unsupported { .. }
    ));
}

#[tokio::test]
async fn import_local_dir_rejects_self_recursive_destination_inside_source() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("my-src");
    write_file(&src.join("index.html"), "<h1>ok</h1>");
    let nested_root = FictilRoot::new(src.join("nested-fictil")).unwrap();

    let err = import_source(
        &nested_root,
        &ImportSource::LocalDir { path: src.clone() },
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect_err("importing source into a FictilRoot inside itself must fail");
    assert!(
        matches!(err, fictil_agent::AgentError::InvalidConfig(_)),
        "expected InvalidConfig, got {err:?}"
    );
}

#[test]
fn scanner_skips_boolean_toggle_keys_ending_with_secret_suffixes() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("nextchat-like");
    write_file(
        &ws.join("package.json"),
        r#"{"name":"nextchat-like","dependencies":{"next":"14.0.0","react":"18.0.0"}}"#,
    );
    write_file(
        &ws.join(".env.example"),
        "OPENAI_API_KEY=\n\
         HIDE_USER_API_KEY=1\n\
         DISABLE_AUTH_TOKEN=0\n\
         ENABLE_API_KEY=1\n\
         ALLOW_ACCESS_KEY=true\n\
         USE_SECRET_KEY=false\n\
         TAVILY_API_KEY=\n",
    );

    let report = scan_workspace(&ws).unwrap();
    let keys: Vec<&str> = report
        .detected_secrets
        .iter()
        .map(|s| s.env.as_str())
        .collect();
    assert!(keys.contains(&"OPENAI_API_KEY"), "keys={keys:?}");
    assert!(keys.contains(&"TAVILY_API_KEY"), "keys={keys:?}");
    assert!(!keys.contains(&"HIDE_USER_API_KEY"), "keys={keys:?}");
    assert!(!keys.contains(&"DISABLE_AUTH_TOKEN"), "keys={keys:?}");
    assert!(!keys.contains(&"ENABLE_API_KEY"), "keys={keys:?}");
    assert!(!keys.contains(&"ALLOW_ACCESS_KEY"), "keys={keys:?}");
    assert!(!keys.contains(&"USE_SECRET_KEY"), "keys={keys:?}");
}
