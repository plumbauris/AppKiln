use fictil_agent::importer::{
    ensure_no_reparse_or_escape, import_recipe_from_url_override, validate_git_url,
};
use fictil_agent::{
    find_curated_recipe, list_curated_recipes, parse_catalog_json, scan_workspace,
    CompatibilityVerdict, ImportSource,
};
use fictil_core::manifest::{MANIFEST_SCHEMA_URL, MANIFEST_SCHEMA_VERSION};
use fictil_core::{is_protected_manifest_env_key, validate_app_id, AppKind, FictilManifest, FictilRoot, MirrorConfig};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const ALLOWED_LICENSES: &[&str] = &["MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC"];
const ALLOWED_CATEGORIES: &[&str] = &["frontend_tool", "local_fullstack", "ai_web", "python_gui"];
const TRUSTED_CMD_STEMS: &[&str] = &["pnpm", "npm", "node", "uv", "python"];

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

fn count_sandboxes(root: &FictilRoot) -> usize {
    let dir = root.sandboxes_dir();
    if !dir.exists() {
        return 0;
    }
    fs::read_dir(dir).expect("read sandboxes dir").count()
}

fn create_bare_repo_with_files(base: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
    let work_repo = base.join(format!("{name}-src"));
    let bare_repo = base.join(format!("{name}.git"));
    fs::create_dir_all(&work_repo).unwrap();
    for (rel, content) in files {
        write_file(&work_repo.join(rel), content);
    }
    run_git(&work_repo, &["init", "-b", "main"]);
    run_git(&work_repo, &["add", "."]);
    run_git(&work_repo, &["commit", "-m", "init"]);
    run_git(
        base,
        &[
            "clone",
            "--bare",
            work_repo.to_str().unwrap(),
            bare_repo.to_str().unwrap(),
        ],
    );
    bare_repo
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

fn assert_trusted_cmd(recipe_id: &str, label: &str, cmd: &str) {
    let normalized = cmd.trim().to_ascii_lowercase();
    assert!(
        TRUSTED_CMD_STEMS.contains(&normalized.as_str()),
        "recipe '{recipe_id}' {label} uses untrusted cmd '{cmd}'; expected one of {TRUSTED_CMD_STEMS:?}"
    );
}

#[test]
fn all_curated_recipes_have_valid_manifests_permissive_licenses_and_safe_env() {
    let recipes = list_curated_recipes();
    assert_eq!(recipes.len(), 13, "expected exactly 13 curated recipes");

    let mut ids = HashSet::new();
    let mut categories = HashSet::new();
    let mut has_web = false;
    let mut has_native_gui = false;

    for recipe in &recipes {
        validate_app_id(&recipe.id).expect("valid recipe id");
        assert!(ids.insert(recipe.id.as_str()), "duplicate recipe id {}", recipe.id);
        assert!(
            ALLOWED_CATEGORIES.contains(&recipe.category.as_str()),
            "invalid category {} on {}",
            recipe.category,
            recipe.id
        );
        categories.insert(recipe.category.as_str());
        match recipe.kind {
            AppKind::Web => has_web = true,
            AppKind::NativeGui => has_native_gui = true,
            AppKind::Cli | AppKind::Service => {}
        }

        assert!(!recipe.name_zh.trim().is_empty(), "empty name_zh on {}", recipe.id);
        assert!(!recipe.name_en.trim().is_empty(), "empty name_en on {}", recipe.id);
        assert!(
            !recipe.description_zh.trim().is_empty(),
            "empty description_zh on {}",
            recipe.id
        );
        assert!(
            !recipe.description_en.trim().is_empty(),
            "empty description_en on {}",
            recipe.id
        );
        assert!(!recipe.stack.is_empty(), "empty stack on {}", recipe.id);
        assert!(
            ALLOWED_LICENSES.contains(&recipe.license.as_str()),
            "disallowed license {} on {}",
            recipe.license,
            recipe.id
        );
        assert!(
            recipe.repo_url.starts_with("https://github.com/"),
            "repo_url must be https://github.com/... for {}",
            recipe.id
        );
        validate_git_url(&recipe.repo_url).expect("valid repo_url");

        let (found, manifest) =
            find_curated_recipe(&recipe.id).expect("find_curated_recipe should succeed");
        assert_eq!(&found, recipe);
        assert_eq!(manifest.schema, MANIFEST_SCHEMA_URL);
        assert_eq!(manifest.schema_version, MANIFEST_SCHEMA_VERSION);
        manifest.validate().expect("manifest should validate");
        assert_eq!(manifest.id, recipe.id);
        assert_eq!(manifest.kind, recipe.kind);
        assert_eq!(manifest.build.is_some(), recipe.supports_static_build);
        assert_eq!(!manifest.required_secrets.is_empty(), recipe.requires_secrets);
        assert_eq!(
            manifest.required_secrets.iter().any(|s| s.supports_byok_proxy),
            recipe.supports_byok_proxy
        );
        assert_eq!(manifest.source.source_type, "recipe");
        assert_eq!(manifest.source.url.as_deref(), Some(recipe.repo_url.as_str()));

        let uses_python = manifest.runtimes.python.is_some()
            || recipe.kind == AppKind::NativeGui
            || recipe.stack.iter().any(|s| s.eq_ignore_ascii_case("python"));
        let mut uv_venv_cwds: HashSet<&str> = HashSet::new();

        for (idx, step) in manifest.setup.iter().enumerate() {
            assert_trusted_cmd(&recipe.id, &format!("setup[{idx}]"), &step.cmd);
            let step_cwd = step.cwd.as_deref().unwrap_or(".");
            let cmd_lower = step.cmd.trim().to_ascii_lowercase();
            if uses_python {
                assert_ne!(
                    cmd_lower, "python",
                    "recipe '{}' setup[{idx}] must not invoke bare 'python' outside uv run",
                    recipe.id
                );
            }
            if cmd_lower == "uv" {
                let first = step.args.first().map(|s| s.trim().to_ascii_lowercase());
                let second = step.args.get(1).map(|s| s.trim().to_ascii_lowercase());
                if first.as_deref() == Some("venv") {
                    uv_venv_cwds.insert(step_cwd);
                } else if first.as_deref() == Some("pip") && second.as_deref() == Some("install") {
                    assert!(
                        uv_venv_cwds.contains(step_cwd),
                        "recipe '{}' setup[{idx}] runs 'uv pip install' in cwd '{step_cwd}' without a preceding 'uv venv' step",
                        recipe.id
                    );
                }
            }
            for key in step.env.keys() {
                assert!(
                    !is_protected_manifest_env_key(key),
                    "recipe '{}' setup[{idx}] sets protected env key '{key}'",
                    recipe.id
                );
            }
        }
        assert_trusted_cmd(&recipe.id, "start", &manifest.start.cmd);
        if uses_python {
            assert_ne!(
                manifest.start.cmd.trim().to_ascii_lowercase(),
                "python",
                "recipe '{}' start must not invoke bare 'python' outside uv run",
                recipe.id
            );
        }
        for key in manifest.start.env.keys() {
            assert!(
                !is_protected_manifest_env_key(key),
                "recipe '{}' start sets protected env key '{key}'",
                recipe.id
            );
        }
        if let Some(build) = &manifest.build {
            assert_trusted_cmd(&recipe.id, "build", &build.cmd);
            if uses_python {
                assert_ne!(
                    build.cmd.trim().to_ascii_lowercase(),
                    "python",
                    "recipe '{}' build must not invoke bare 'python' outside uv run",
                    recipe.id
                );
            }
        }
    }

    assert_eq!(categories.len(), 4, "must cover all 4 categories");
    assert!(has_web);
    assert!(has_native_gui);

    let expected_ids: HashSet<&str> = [
        "omni-tools",
        "mermaid-live-editor",
        "excalidraw",
        "regex-vis",
        "svgomg",
        "icones",
        "flatnotes",
        "datasette",
        "sqlite-web",
        "nextchat",
        "streamlit-llm-examples",
        "customtkinter-showcase",
        "ttkbootstrap-showcase",
    ]
    .into_iter()
    .collect();
    assert_eq!(ids, expected_ids);

    let (_, flatnotes_manifest) = find_curated_recipe("flatnotes").unwrap();
    assert!(flatnotes_manifest.userdata_paths.iter().any(|p| p == "data"));
    let flatnotes_pnpm_steps: Vec<_> = flatnotes_manifest
        .setup
        .iter()
        .filter(|s| s.cmd.eq_ignore_ascii_case("pnpm"))
        .collect();
    assert!(
        !flatnotes_pnpm_steps.is_empty(),
        "flatnotes must define pnpm setup steps"
    );
    for step in flatnotes_pnpm_steps {
        assert!(
            matches!(step.cwd.as_deref(), None | Some(".")),
            "flatnotes pnpm step {:?} must run from workspace root ('.'), got cwd {:?}",
            step.args,
            step.cwd
        );
    }
    assert!(
        flatnotes_manifest.start.args.iter().any(|a| a == "main:app")
            && flatnotes_manifest
                .start
                .args
                .windows(2)
                .any(|w| w[0] == "--app-dir" && w[1] == "server"),
        "flatnotes start.args must invoke uvicorn main:app --app-dir server, got {:?}",
        flatnotes_manifest.start.args
    );

    for byok_id in ["nextchat", "streamlit-llm-examples"] {
        let (info, manifest) = find_curated_recipe(byok_id).unwrap();
        assert!(info.requires_secrets);
        assert!(info.supports_byok_proxy);
        assert!(manifest
            .required_secrets
            .iter()
            .any(|s| s.env == "OPENAI_API_KEY" && s.supports_byok_proxy));
    }

    for static_id in ["omni-tools", "mermaid-live-editor", "regex-vis", "svgomg", "icones"] {
        let (info, manifest) = find_curated_recipe(static_id).unwrap();
        assert!(info.supports_static_build);
        assert!(manifest.build.is_some());
    }

    for gui_id in ["customtkinter-showcase", "ttkbootstrap-showcase"] {
        let (gui_info, _) = find_curated_recipe(gui_id).unwrap();
        assert_eq!(gui_info.kind, AppKind::NativeGui);
        assert_eq!(gui_info.category, "python_gui");
    }

    for apache_id in ["streamlit-llm-examples", "datasette"] {
        let (info, _) = find_curated_recipe(apache_id).unwrap();
        assert_eq!(info.license, "Apache-2.0");
    }
}

#[test]
fn catalog_parser_strips_leading_utf8_bom_and_rejects_disallowed_licenses() {
    let valid_with_bom = "\u{feff}[\
        {\
            \"id\": \"sample-tool\",\
            \"name_zh\": \"示例工具\",\
            \"name_en\": \"Sample Tool\",\
            \"description_zh\": \"用于测试 BOM 解析\",\
            \"description_en\": \"Tests BOM stripping\",\
            \"category\": \"frontend_tool\",\
            \"kind\": \"web\",\
            \"stack\": [\"react\"],\
            \"license\": \"MIT\",\
            \"repo_url\": \"https://github.com/example/sample-tool\",\
            \"requires_secrets\": false,\
            \"supports_byok_proxy\": false,\
            \"supports_static_build\": true\
        }\
    ]";
    let parsed = parse_catalog_json(valid_with_bom).expect("BOM-prefixed catalog should parse");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].id, "sample-tool");

    let gpl_catalog = valid_with_bom.replace("\"MIT\"", "\"GPL-3.0\"");
    let err = parse_catalog_json(&gpl_catalog).expect_err("GPL-3.0 must be rejected");
    assert!(
        err.to_string().contains("GPL-3.0"),
        "expected license error mentioning GPL-3.0, got: {err}"
    );

    let non_github_catalog =
        valid_with_bom.replace("https://github.com/example/sample-tool", "https://gitlab.com/a/b");
    assert!(
        parse_catalog_json(&non_github_catalog).is_err(),
        "non-GitHub repo_url must be rejected"
    );

    let duplicate_id_catalog = r#"[
        {
            "id": "dup-app",
            "name_zh": "一",
            "name_en": "One",
            "description_zh": "一",
            "description_en": "One",
            "category": "frontend_tool",
            "kind": "web",
            "stack": ["react"],
            "license": "MIT",
            "repo_url": "https://github.com/example/one",
            "requires_secrets": false,
            "supports_byok_proxy": false,
            "supports_static_build": false
        },
        {
            "id": "dup-app",
            "name_zh": "二",
            "name_en": "Two",
            "description_zh": "二",
            "description_en": "Two",
            "category": "frontend_tool",
            "kind": "web",
            "stack": ["react"],
            "license": "ISC",
            "repo_url": "https://github.com/example/two",
            "requires_secrets": false,
            "supports_byok_proxy": false,
            "supports_static_build": false
        }
    ]"#;
    assert!(
        parse_catalog_json(duplicate_id_catalog).is_err(),
        "duplicate recipe ids must be rejected"
    );
}

#[tokio::test]
async fn import_recipe_clones_local_mirror_seeds_manifest_and_blocks_symlink_escape() {
    let (tmp, root) = temp_fictil_root();

    // Verify serde wire format of ImportSource::Recipe.
    let src = ImportSource::Recipe {
        recipe_id: "omni-tools".into(),
    };
    let wire = serde_json::to_value(&src).unwrap();
    assert_eq!(wire["type"], "recipe");
    assert_eq!(wire["recipe_id"], "omni-tools");
    let decoded: ImportSource = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded, src);

    // 1. Unknown recipe ID fails without leaking any sandbox directory.
    assert!(import_recipe_from_url_override(
        &root,
        "does-not-exist",
        "https://github.com/example/repo",
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .is_err());
    assert_eq!(count_sandboxes(&root), 0);

    // 2. Clean local bare repo seeds normalized recipe fictil.manifest.json and scans as Supported.
    let bare_repo = create_bare_repo_with_files(
        tmp.path(),
        "omni-tools-mirror",
        &[
            (
                "package.json",
                r#"{"name":"omni-tools","dependencies":{"react":"^18.0.0"},"devDependencies":{"vite":"^6.0.0"}}"#,
            ),
            ("index.html", "<html><body>omni</body></html>"),
        ],
    );
    let imported = import_recipe_from_url_override(
        &root,
        "omni-tools",
        &file_url_for(&bare_repo),
        Some("My Omni Tools"),
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect("recipe clone from local mirror should succeed");

    validate_app_id(&imported.app_id).unwrap();
    assert_eq!(imported.name, "My Omni Tools");
    assert_eq!(imported.source_meta.source_type, "recipe");
    assert_eq!(
        imported.source_meta.url.as_deref(),
        Some("https://github.com/iib0011/omni-tools")
    );

    let seeded_manifest =
        FictilManifest::load(&imported.workspace_dir.join("fictil.manifest.json"))
            .expect("seeded manifest should load cleanly");
    assert_eq!(seeded_manifest.id, imported.app_id);
    assert_eq!(seeded_manifest.name, "My Omni Tools");
    assert_eq!(seeded_manifest.window.title, "My Omni Tools");
    assert_eq!(seeded_manifest.source.source_type, "recipe");
    assert_eq!(
        seeded_manifest.source.url.as_deref(),
        Some("https://github.com/iib0011/omni-tools")
    );
    assert!(seeded_manifest.build.is_some());

    let report = scan_workspace(&imported.workspace_dir).expect("scan seeded workspace");
    match report.verdict {
        CompatibilityVerdict::Supported {
            has_existing_manifest,
            suggested_kind,
            ..
        } => {
            assert!(has_existing_manifest);
            assert_eq!(suggested_kind, AppKind::Web);
        }
        other => panic!("expected Supported verdict, got {other:?}"),
    }

    // 3. Upstream repo with an existing valid fictil.manifest.json keeps upstream manifest intact.
    let upstream_manifest = serde_json::to_string_pretty(&FictilManifest::sample_web(
        "upstreamid",
        "Upstream Custom Name",
    ))
    .unwrap();
    let repo_with_manifest = create_bare_repo_with_files(
        tmp.path(),
        "omni-tools-upstream-manifest",
        &[("fictil.manifest.json", &upstream_manifest)],
    );
    let imported_existing = import_recipe_from_url_override(
        &root,
        "omni-tools",
        &file_url_for(&repo_with_manifest),
        None,
        &git_exe(),
        &MirrorConfig::default(),
    )
    .await
    .expect("recipe clone with existing manifest should succeed");
    let kept = FictilManifest::load(&imported_existing.workspace_dir.join("fictil.manifest.json"))
        .expect("upstream manifest should stay readable");
    assert_eq!(kept.id, "upstreamid");
    assert_eq!(kept.name, "Upstream Custom Name");
    assert_eq!(kept.source.source_type, "template");

    // 4. Symlink / NTFS junction escape check blocks escaping directories.
    #[cfg(windows)]
    {
        let outside = tmp.path().join("outside-secret");
        fs::create_dir_all(&outside).unwrap();
        write_file(&outside.join("secret.txt"), "do-not-read");
        let fake_ws = tmp.path().join("fake-cloned-ws");
        fs::create_dir_all(&fake_ws).unwrap();
        create_ntfs_junction(&fake_ws.join("escape"), &outside);
        assert!(
            ensure_no_reparse_or_escape(&fake_ws).is_err(),
            "NTFS junction escaping cloned workspace must be rejected"
        );
    }
}
