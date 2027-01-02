use fictil_core::FictilManifest;
use fictil_snapshot::{SnapshotEngine, UpstreamSyncStatus};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .env("GIT_AUTHOR_NAME", "Upstream")
        .env("GIT_AUTHOR_EMAIL", "up@example.com")
        .env("GIT_COMMITTER_NAME", "Upstream")
        .env("GIT_COMMITTER_EMAIL", "up@example.com")
        .args(args)
        .output()
        .expect("git should run");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn to_file_url(path: &Path) -> String {
    let norm = path.to_string_lossy().replace('\\', "/");
    format!("file:///{norm}")
}

#[test]
fn upstream_sync_three_way_merges_cleanly_detects_conflicts_and_exports_patch() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Create a real local upstream Git repository with v1 content.
    let upstream_repo = tmp.path().join("upstream");
    fs::create_dir_all(&upstream_repo).unwrap();
    run_git(&upstream_repo, &["init", "-b", "main"]);
    fs::write(upstream_repo.join("app.txt"), "line1-base\nline2-base\nline3-base\n").unwrap();
    fs::write(upstream_repo.join("theme.css"), "body { color: black; }\n").unwrap();
    run_git(&upstream_repo, &["add", "."]);
    run_git(&upstream_repo, &["commit", "-m", "v1"]);

    // 2. Seed a Fictil sandbox workspace matching upstream v1 & pin refs/fictil/upstream.
    let sandbox_dir = tmp.path().join("sandbox");
    let ws = sandbox_dir.join("workspace");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("app.txt"), "line1-base\nline2-base\nline3-base\n").unwrap();
    fs::write(ws.join("theme.css"), "body { color: black; }\n").unwrap();

    let manifest = FictilManifest::sample_web("sync-demo", "Sync Demo");
    manifest.save(&ws.join("fictil.manifest.json")).unwrap();
    let engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    engine.commit_snapshot("Initial import").unwrap();
    engine.pin_upstream_ref(None).unwrap();

    // 3. User makes AI customization in `theme.css` AND modifies local `fictil.manifest.json`
    //    (even though upstream doesn't ship `fictil.manifest.json`, sync must preserve it without conflict!).
    fs::write(ws.join("theme.css"), "body { color: coral; }\n").unwrap();
    let mut customized_manifest = manifest.clone();
    customized_manifest.name = "My Custom Sync Demo".into();
    customized_manifest
        .save(&ws.join("fictil.manifest.json"))
        .unwrap();
    engine.commit_snapshot("AI customized theme to coral").unwrap();

    let patch = engine
        .export_upstream_patch()
        .unwrap()
        .expect("should export non-empty customization patch");
    assert!(patch.contains("theme.css"));
    assert!(patch.contains("coral"));

    // 4. Sync when upstream hasn't changed -> AlreadyUpToDate.
    let upstream_url = to_file_url(&upstream_repo);
    let noop = engine
        .sync_upstream_and_merge(&upstream_url, &manifest, &[])
        .unwrap();
    assert_eq!(noop.status, UpstreamSyncStatus::AlreadyUpToDate);

    // 5. Upstream pushes v2 modifying `app.txt` (non-overlapping with user's `theme.css`).
    fs::write(
        upstream_repo.join("app.txt"),
        "line1-base\nline2-v2-feature\nline3-base\n",
    )
    .unwrap();
    fs::write(upstream_repo.join("CHANGELOG.md"), "## v2\n").unwrap();
    run_git(&upstream_repo, &["add", "."]);
    run_git(&upstream_repo, &["commit", "-m", "v2 feature"]);

    let merged = engine
        .sync_upstream_and_merge(&upstream_url, &manifest, &[])
        .unwrap();
    assert_eq!(merged.status, UpstreamSyncStatus::Merged);
    assert!(merged.merged_rev.is_some());
    assert!(merged.conflict_files.is_empty());
    assert!(merged.changed_files.contains(&"app.txt".to_string()));
    assert!(merged.changed_files.contains(&"CHANGELOG.md".to_string()));
    // Both upstream v2 AND user's AI theme edit + customized manifest are preserved!
    assert!(fs::read_to_string(ws.join("app.txt")).unwrap().contains("line2-v2-feature"));
    assert!(fs::read_to_string(ws.join("theme.css")).unwrap().contains("coral"));
    assert!(
        fs::read_to_string(ws.join("fictil.manifest.json"))
            .unwrap()
            .contains("My Custom Sync Demo")
    );
    assert!(ws.join("CHANGELOG.md").is_file());

    // 6. Upstream pushes v3 editing `theme.css` conflicting with user's coral edit -> Conflicts!
    fs::write(upstream_repo.join("theme.css"), "body { color: navy; }\n").unwrap();
    run_git(&upstream_repo, &["add", "."]);
    run_git(&upstream_repo, &["commit", "-m", "v3 theme conflict"]);

    let conflict = engine
        .sync_upstream_and_merge(&upstream_url, &manifest, &[])
        .unwrap();
    assert_eq!(conflict.status, UpstreamSyncStatus::Conflicts);
    assert_eq!(conflict.conflict_files, vec!["theme.css".to_string()]);
    assert!(fs::read_to_string(ws.join("theme.css")).unwrap().contains("<<<<<<<"));

    // 7. 1-click rollback to `conflict.safety_rev` restores user's clean pre-sync state!
    engine
        .rollback(&conflict.safety_rev, &manifest, false, &[])
        .unwrap();
    assert_eq!(
        fs::read_to_string(ws.join("theme.css")).unwrap(),
        "body { color: coral; }\n"
    );
}

#[test]
fn upstream_sync_supports_local_directory_and_skips_build_artifacts() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Plain local source folder (no .git needed) with build artifacts that must be skipped.
    let local_src = tmp.path().join("local_source");
    fs::create_dir_all(local_src.join("src")).unwrap();
    fs::create_dir_all(local_src.join("target/release")).unwrap();
    fs::create_dir_all(local_src.join("node_modules/pkg")).unwrap();
    fs::write(local_src.join("src/main.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
    fs::write(local_src.join("theme.css"), "body { color: black; }\n").unwrap();
    fs::write(local_src.join("target/release/huge.bin"), "build-artifact").unwrap();
    fs::write(local_src.join("node_modules/pkg/index.js"), "ignored").unwrap();

    // 2. Seed sandbox workspace matching v1 & pin refs/fictil/upstream.
    let sandbox_dir = tmp.path().join("sandbox");
    let ws = sandbox_dir.join("workspace");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(ws.join("src/main.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
    fs::write(ws.join("theme.css"), "body { color: black; }\n").unwrap();

    let manifest = FictilManifest::sample_web("local-sync-demo", "Local Sync Demo");
    manifest.save(&ws.join("fictil.manifest.json")).unwrap();
    let engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    engine.commit_snapshot("Initial local import").unwrap();
    engine.pin_upstream_ref(None).unwrap();

    // 3. User customizes theme.css inside Fictil sandbox.
    fs::write(ws.join("theme.css"), "body { color: coral; }\n").unwrap();
    engine.commit_snapshot("Local AI customization").unwrap();

    let local_src_str = local_src.to_string_lossy().to_string();

    // 4. Unchanged local source -> AlreadyUpToDate.
    let noop = engine
        .sync_upstream_and_merge(&local_src_str, &manifest, &[])
        .unwrap();
    assert_eq!(noop.status, UpstreamSyncStatus::AlreadyUpToDate);

    // 5. Local source updates src/main.rs and adds a new file.
    fs::write(local_src.join("src/main.rs"), "fn main() { println!(\"v2\"); }\n").unwrap();
    fs::write(local_src.join("src/extra.rs"), "pub fn extra() {}\n").unwrap();

    let merged = engine
        .sync_upstream_and_merge(&local_src_str, &manifest, &[])
        .unwrap();
    assert_eq!(merged.status, UpstreamSyncStatus::Merged);
    assert!(merged.conflict_files.is_empty());
    assert!(merged.changed_files.contains(&"src/main.rs".to_string()));
    assert!(merged.changed_files.contains(&"src/extra.rs".to_string()));
    assert!(fs::read_to_string(ws.join("src/main.rs")).unwrap().contains("v2"));
    assert!(fs::read_to_string(ws.join("theme.css")).unwrap().contains("coral"));
    assert!(!ws.join("target/release/huge.bin").exists());
    assert!(!ws.join("node_modules/pkg/index.js").exists());

    // 6. Reject local upstream directory overlapping the sandbox itself.
    let overlap_err = engine
        .sync_upstream_and_merge(&ws.to_string_lossy(), &manifest, &[])
        .unwrap_err();
    assert!(
        overlap_err.to_string().contains("overlap"),
        "expected overlap error, got: {overlap_err}"
    );
}
