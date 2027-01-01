use fictil_core::FictilManifest;
use fictil_snapshot::{SnapshotEngine, SnapshotError};
use std::path::PathBuf;
use std::process::Command;

#[test]
fn rollback_preserves_upstream_git_seeded_db_and_unlisted_user_files_while_removing_ai_files() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    let userdata = sandbox.join("userdata");
    let wv_ls = sandbox.join("webview2/EBWebView/Default/Local Storage");
    let wv_cache = sandbox.join("webview2/EBWebView/Default/Cache");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join("data")).unwrap();
    std::fs::create_dir_all(&userdata).unwrap();
    std::fs::create_dir_all(&wv_ls).unwrap();
    std::fs::create_dir_all(&wv_cache).unwrap();

    // Upstream repo has its OWN .git directory and a seed DB matching userdataPaths
    assert!(Command::new("git")
        .args(["init"])
        .current_dir(&ws)
        .status()
        .unwrap()
        .success());
    std::fs::write(ws.join("src/app.js"), "console.log('v1');").unwrap();
    std::fs::write(ws.join("data/sample.db"), "seed-db-v1").unwrap();
    std::fs::write(ws.join(".env"), "SECRET=do-not-commit").unwrap();
    std::fs::write(userdata.join("prefs.json"), "{\"theme\":\"light\"}").unwrap();
    std::fs::write(wv_ls.join("leveldb.dat"), "ls-v1").unwrap();
    std::fs::write(wv_cache.join("huge.bin"), vec![0u8; 4096]).unwrap();

    let mut manifest = FictilManifest::sample_web("a1b2c3d4", "Notes");
    manifest.userdata_paths = vec!["data".into(), "*.sqlite".into(), "*.db".into()];

    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("Initial import").unwrap();
    engine.tag_milestone("v1").unwrap();

    // User uses the app: modifies seed DB, writes unlisted runtime file, updates localStorage
    std::fs::write(ws.join("data/sample.db"), "user-real-notes-2-weeks").unwrap();
    std::fs::write(ws.join("my_unlisted_note.txt"), "precious-user-file").unwrap();
    std::fs::write(wv_ls.join("leveldb.dat"), "ls-user-data").unwrap();

    // Pre-AI-edit 3-bucket backup (excludes Cache/)
    let backup = engine
        .backup_runtime_data(&snap1.rev, &manifest, 50 * 1024 * 1024)
        .unwrap();
    assert!(backup.created);
    assert!(!backup
        .backup_dir
        .join("webview2/EBWebView/Default/Cache")
        .exists());

    // AI edit v2: modifies src/app.js, adds src/broken.js, corrupts sample.db
    std::fs::write(ws.join("src/app.js"), "console.log('broken-v2');").unwrap();
    std::fs::write(ws.join("src/broken.js"), "throw new Error();").unwrap();
    let _snap2 = engine.commit_snapshot("AI added feature").unwrap();

    // Rollback CODE ONLY (restore_data = false)
    engine.rollback(&snap1.rev, &manifest, false, &[]).unwrap();
    assert_eq!(
        std::fs::read_to_string(ws.join("src/app.js")).unwrap(),
        "console.log('v1');"
    );
    assert!(
        !ws.join("src/broken.js").exists(),
        "AI-added file must be removed"
    );
    assert!(ws.join(".git").is_dir(), "upstream .git must remain intact");
    assert_eq!(
        std::fs::read_to_string(ws.join("my_unlisted_note.txt")).unwrap(),
        "precious-user-file"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("data/sample.db")).unwrap(),
        "user-real-notes-2-weeks"
    );

    // Simulate DB corruption and rollback WITH restore_data = true
    std::fs::write(ws.join("data/sample.db"), "corrupted-schema").unwrap();
    std::fs::write(wv_ls.join("leveldb.dat"), "ls-corrupted").unwrap();
    engine.rollback(&snap1.rev, &manifest, true, &[]).unwrap();
    assert_eq!(
        std::fs::read_to_string(ws.join("data/sample.db")).unwrap(),
        "user-real-notes-2-weeks"
    );
    assert_eq!(
        std::fs::read_to_string(wv_ls.join("leveldb.dat")).unwrap(),
        "ls-user-data"
    );
}

#[test]
fn sqlite_backup_expands_wal_and_shm_and_clears_stale_wal_on_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    let userdata = sandbox.join("userdata");
    let wv_idb = sandbox.join("webview2/EBWebView/Default/IndexedDB");
    let wv_code_cache = sandbox.join("webview2/EBWebView/Default/Code Cache");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&userdata).unwrap();
    std::fs::create_dir_all(&wv_idb).unwrap();
    std::fs::create_dir_all(&wv_code_cache).unwrap();

    std::fs::write(ws.join("index.js"), "console.log('ok');").unwrap();
    std::fs::write(ws.join("app.sqlite"), "sqlite-clean").unwrap();
    std::fs::write(ws.join("app.sqlite-wal"), "wal-clean").unwrap();
    std::fs::write(ws.join("app.sqlite-shm"), "shm-clean").unwrap();
    std::fs::write(ws.join("standalone.db"), "db-no-wal").unwrap();
    std::fs::write(wv_idb.join("idb.dat"), "idb-v1").unwrap();
    std::fs::write(wv_code_cache.join("cached.js"), "skip-me").unwrap();

    let mut manifest = FictilManifest::sample_web("wal12345", "WalApp");
    manifest.userdata_paths = vec!["*.sqlite".into(), "*.db".into()];

    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("Initial").unwrap();

    let backup = engine
        .backup_runtime_data(&snap1.rev, &manifest, 10 * 1024 * 1024)
        .unwrap();
    assert!(backup.created);
    assert!(backup.backup_dir.join("workspace/app.sqlite").exists());
    assert!(backup.backup_dir.join("workspace/app.sqlite-wal").exists());
    assert!(backup.backup_dir.join("workspace/app.sqlite-shm").exists());
    assert!(backup.backup_dir.join("workspace/standalone.db").exists());
    assert!(backup
        .backup_dir
        .join("webview2/EBWebView/Default/IndexedDB/idb.dat")
        .exists());
    assert!(!backup
        .backup_dir
        .join("webview2/EBWebView/Default/Code Cache")
        .exists());

    // Corrupt DBs and introduce a stale WAL/SHM for standalone.db (which had none at backup time)
    std::fs::write(ws.join("app.sqlite"), "sqlite-corrupt").unwrap();
    std::fs::write(ws.join("app.sqlite-wal"), "wal-corrupt").unwrap();
    std::fs::write(ws.join("app.sqlite-shm"), "shm-corrupt").unwrap();
    std::fs::write(ws.join("standalone.db"), "db-corrupt").unwrap();
    std::fs::write(ws.join("standalone.db-wal"), "stale-wal").unwrap();
    std::fs::write(ws.join("standalone.db-shm"), "stale-shm").unwrap();
    std::fs::write(wv_idb.join("extra-corrupt.dat"), "corrupt").unwrap();

    let report = engine.rollback(&snap1.rev, &manifest, true, &[]).unwrap();
    assert!(report.restored_data);
    assert_eq!(
        std::fs::read_to_string(ws.join("app.sqlite")).unwrap(),
        "sqlite-clean"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("app.sqlite-wal")).unwrap(),
        "wal-clean"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("app.sqlite-shm")).unwrap(),
        "shm-clean"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("standalone.db")).unwrap(),
        "db-no-wal"
    );
    assert!(!ws.join("standalone.db-wal").exists());
    assert!(!ws.join("standalone.db-shm").exists());
    assert!(!wv_idb.join("extra-corrupt.dat").exists());
}

#[test]
fn backup_respects_max_bytes_and_prunes_to_ten_rolling_slots() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    let userdata = sandbox.join("userdata");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&userdata).unwrap();
    std::fs::write(ws.join("app.js"), "v1").unwrap();
    std::fs::write(userdata.join("blob.bin"), vec![42u8; 2048]).unwrap();

    let manifest = FictilManifest::sample_web("rot12345", "Rotate");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap = engine.commit_snapshot("Initial").unwrap();

    // Exceeds max_bytes -> skipped cleanly
    let skipped = engine.backup_runtime_data(&snap.rev, &manifest, 512).unwrap();
    assert!(!skipped.created);
    assert!(skipped.total_bytes >= 2048);

    // Create 12 backups -> only 10 most recent directories remain
    for _ in 0..12 {
        let res = engine
            .backup_runtime_data(&snap.rev, &manifest, 1024 * 1024)
            .unwrap();
        assert!(res.created);
    }

    let backups_root = sandbox.join(".fictil/data-backups");
    let entries: Vec<_> = std::fs::read_dir(&backups_root)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .collect();
    assert_eq!(entries.len(), 10);
}

#[test]
fn rollback_removes_uncommitted_ai_paths_rejects_escapes_and_supports_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside.txt");
    std::fs::write(&outside, "keep-me").unwrap();

    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    std::fs::write(ws.join(".git/config"), "upstream-git-config").unwrap();
    std::fs::write(ws.join("src/app.js"), "v1").unwrap();

    let manifest = FictilManifest::sample_web("esc12345", "Escape");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("v1").unwrap();

    // Committed v2
    std::fs::write(ws.join("src/app.js"), "v2").unwrap();
    std::fs::write(ws.join("src/feat.js"), "export const ok = true;").unwrap();
    let snap2 = engine.commit_snapshot("v2").unwrap();

    // Aborted uncommitted AI edit
    std::fs::write(ws.join("src/temp_ai.js"), "half-written").unwrap();

    // Escape paths must fail cleanly with zero side effects
    let err = engine
        .rollback(&snap1.rev, &manifest, false, &[PathBuf::from("../outside.txt")])
        .unwrap_err();
    assert!(matches!(err, SnapshotError::PathEscape(_)));
    assert!(outside.exists());
    assert!(ws.join("src/temp_ai.js").exists());
    assert_eq!(std::fs::read_to_string(ws.join("src/app.js")).unwrap(), "v2");

    let abs_err = engine
        .rollback(&snap1.rev, &manifest, false, &[outside.clone()])
        .unwrap_err();
    assert!(matches!(abs_err, SnapshotError::PathEscape(_)));

    let git_err = engine
        .rollback(&snap1.rev, &manifest, false, &[PathBuf::from(".git/config")])
        .unwrap_err();
    assert!(matches!(git_err, SnapshotError::PathEscape(_)));
    assert_eq!(
        std::fs::read_to_string(ws.join(".git/config")).unwrap(),
        "upstream-git-config"
    );

    // Valid rollback removes uncommitted AI file and saves a safety recovery revision
    let report = engine
        .rollback(&snap1.rev, &manifest, false, &[PathBuf::from("src/temp_ai.js")])
        .unwrap();
    assert!(!ws.join("src/temp_ai.js").exists());
    assert!(!ws.join("src/feat.js").exists());
    assert_eq!(std::fs::read_to_string(ws.join("src/app.js")).unwrap(), "v1");
    let safety_rev = report.safety_rev.expect("safety_rev must be recorded");

    // Undo rollback using safety_rev restores v2 + temp_ai.js
    engine.rollback(&safety_rev, &manifest, false, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("src/app.js")).unwrap(), "v2");
    assert_eq!(
        std::fs::read_to_string(ws.join("src/temp_ai.js")).unwrap(),
        "half-written"
    );
    assert_ne!(safety_rev, snap1.rev);
    assert_ne!(safety_rev, snap2.rev);
}

#[test]
fn env_excluded_pretracked_seed_protected_and_nested_git_unicode_safe() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join("data")).unwrap();
    std::fs::create_dir_all(ws.join("vendor/sub/.git")).unwrap();

    std::fs::write(ws.join("vendor/sub/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(ws.join("src/笔记.js"), "console.log('你好-v1');").unwrap();
    std::fs::write(ws.join(".env"), "API_KEY=super-secret").unwrap();
    std::fs::write(ws.join(".env.local"), "TOKEN=local-secret").unwrap();
    std::fs::write(ws.join("data/seed.dat"), "initial-seed").unwrap();

    // Initially userdata_paths does NOT include "data", so data/seed.dat gets tracked in snap1
    let mut manifest = FictilManifest::sample_web("uni12345", "Unicode");
    manifest.userdata_paths = vec!["*.sqlite".into()];

    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("Initial import").unwrap();
    engine.tag_milestone("v1").unwrap();

    // Verify .env files were never committed to shadow git
    let ls = Command::new("git")
        .args([
            format!("--git-dir={}", sandbox.join(".fictil/history.git").display()),
            format!("--work-tree={}", ws.display()),
            "ls-files".into(),
        ])
        .output()
        .unwrap();
    let tracked = String::from_utf8_lossy(&ls.stdout);
    assert!(!tracked.contains(".env"));
    assert!(!tracked.contains("vendor/sub/.git"));

    // Now add "data" to userdata_paths and re-sync; user edits data/seed.dat
    manifest.userdata_paths.push("data".into());
    engine.init_or_sync(&manifest).unwrap();
    std::fs::write(ws.join("data/seed.dat"), "user-modified-data").unwrap();
    std::fs::write(ws.join("src/笔记.js"), "console.log('你好-v2');").unwrap();
    let _snap2 = engine.commit_snapshot("Update unicode").unwrap();

    let snaps = engine.list_snapshots().unwrap();
    assert_eq!(snaps.len(), 2);
    assert!(snaps.iter().any(|s| s.rev == snap1.rev && s.tags.contains(&"v1".to_string())));

    // Rollback to v1 by tag must restore unicode file, leave nested .git intact, and NOT overwrite data/seed.dat
    engine.rollback("v1", &manifest, false, &[]).unwrap();
    assert_eq!(
        std::fs::read_to_string(ws.join("src/笔记.js")).unwrap(),
        "console.log('你好-v1');"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("data/seed.dat")).unwrap(),
        "user-modified-data"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("vendor/sub/.git/HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
}

#[test]
fn rollback_restore_data_without_backup_fails_without_modifying_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("app.js"), "v1").unwrap();

    let manifest = FictilManifest::sample_web("nobak123", "NoBackup");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("v1").unwrap();

    std::fs::write(ws.join("app.js"), "v2").unwrap();
    std::fs::write(ws.join("new.js"), "new").unwrap();
    engine.commit_snapshot("v2").unwrap();

    let err = engine.rollback(&snap1.rev, &manifest, true, &[]).unwrap_err();
    assert!(matches!(err, SnapshotError::BackupNotFound(_)));
    assert_eq!(std::fs::read_to_string(ws.join("app.js")).unwrap(), "v2");
    assert!(ws.join("new.js").exists());
}

#[test]
fn code_only_rollback_preserves_sqlite_wal_and_shm_sidecars() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(ws.join("src")).unwrap();

    std::fs::write(ws.join("src/app.js"), "v1").unwrap();
    // Pre-existing SQLite DB with sidecars before snap1 (tracked before *.sqlite added)
    std::fs::write(ws.join("pre.sqlite"), "pre-v1").unwrap();
    std::fs::write(ws.join("pre.sqlite-wal"), "pre-wal-v1").unwrap();
    std::fs::write(ws.join("pre.sqlite-shm"), "pre-shm-v1").unwrap();

    let mut manifest = FictilManifest::sample_web("sidecar1", "Sidecar");
    manifest.userdata_paths = vec!["*.db".into()];

    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("Initial").unwrap();

    // Now add *.sqlite to userdata_paths and re-sync so pre.sqlite* get --skip-worktree
    manifest.userdata_paths.push("*.sqlite".into());
    engine.init_or_sync(&manifest).unwrap();

    // Create excluded DBs + sidecars and update pre.sqlite* sidecars after snap1
    std::fs::write(ws.join("pre.sqlite"), "pre-user-latest").unwrap();
    std::fs::write(ws.join("pre.sqlite-wal"), "pre-wal-user-latest").unwrap();
    std::fs::write(ws.join("pre.sqlite-shm"), "pre-shm-user-latest").unwrap();
    std::fs::write(ws.join("app.sqlite"), "app-user-latest").unwrap();
    std::fs::write(ws.join("app.sqlite-wal"), "app-wal-user-latest").unwrap();
    std::fs::write(ws.join("app.sqlite-shm"), "app-shm-user-latest").unwrap();
    std::fs::write(ws.join("seed.db"), "seed-user-latest").unwrap();
    std::fs::write(ws.join("seed.db-wal"), "seed-wal-user-latest").unwrap();
    std::fs::write(ws.join("seed.db-shm"), "seed-shm-user-latest").unwrap();

    // AI edit v2
    std::fs::write(ws.join("src/app.js"), "v2-broken").unwrap();
    std::fs::write(ws.join("src/broken.js"), "boom").unwrap();
    let _snap2 = engine.commit_snapshot("AI edit").unwrap();

    // Verify new SQLite files and sidecars were never tracked in shadow git
    let ls = Command::new("git")
        .args([
            format!("--git-dir={}", sandbox.join(".fictil/history.git").display()),
            format!("--work-tree={}", ws.display()),
            "ls-files".into(),
        ])
        .output()
        .unwrap();
    let tracked = String::from_utf8_lossy(&ls.stdout);
    assert!(!tracked.contains("app.sqlite"));
    assert!(!tracked.contains("seed.db"));

    // Code-only rollback must preserve ALL sidecars intact
    engine.rollback(&snap1.rev, &manifest, false, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("src/app.js")).unwrap(), "v1");
    assert!(!ws.join("src/broken.js").exists());
    assert_eq!(
        std::fs::read_to_string(ws.join("pre.sqlite")).unwrap(),
        "pre-user-latest"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("pre.sqlite-wal")).unwrap(),
        "pre-wal-user-latest"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("pre.sqlite-shm")).unwrap(),
        "pre-shm-user-latest"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("app.sqlite")).unwrap(),
        "app-user-latest"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("app.sqlite-wal")).unwrap(),
        "app-wal-user-latest"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("app.sqlite-shm")).unwrap(),
        "app-shm-user-latest"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("seed.db")).unwrap(),
        "seed-user-latest"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("seed.db-wal")).unwrap(),
        "seed-wal-user-latest"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("seed.db-shm")).unwrap(),
        "seed-shm-user-latest"
    );
}

#[test]
fn rollback_rejects_userdata_and_nested_git_dirs_in_uncommitted_ai_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(ws.join("data")).unwrap();
    std::fs::create_dir_all(ws.join("vendor/sub/.git")).unwrap();
    std::fs::write(ws.join("app.js"), "v1").unwrap();
    std::fs::write(ws.join("data/notes.db"), "precious").unwrap();
    std::fs::write(ws.join("app.sqlite-wal"), "precious-wal").unwrap();
    std::fs::write(ws.join("vendor/sub/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(ws.join("vendor/ai.js"), "temp").unwrap();

    let mut manifest = FictilManifest::sample_web("prot1234", "Protected");
    manifest.userdata_paths = vec!["data".into(), "*.sqlite".into()];

    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("v1").unwrap();

    for bad in ["data", "data/notes.db", "app.sqlite-wal", "vendor"] {
        let err = engine
            .rollback(&snap1.rev, &manifest, false, &[PathBuf::from(bad)])
            .unwrap_err();
        assert!(
            matches!(err, SnapshotError::PathEscape(_)),
            "expected PathEscape for {bad}, got {err:?}"
        );
    }

    assert_eq!(
        std::fs::read_to_string(ws.join("data/notes.db")).unwrap(),
        "precious"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("app.sqlite-wal")).unwrap(),
        "precious-wal"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("vendor/sub/.git/HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
    assert!(ws.join("vendor/ai.js").exists());
}

#[test]
fn snapshot_and_rollback_handle_bracketed_literal_pathspecs() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    let note_page = ws.join("app/notes/[id]/page.tsx");
    let post_page = ws.join("app/posts/[slug]/page.tsx");
    std::fs::create_dir_all(note_page.parent().unwrap()).unwrap();
    std::fs::write(&note_page, "export default function NoteV1() {}").unwrap();

    let manifest = FictilManifest::sample_web("lit12345", "NextApp");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("Initial Next routes").unwrap();

    std::fs::create_dir_all(post_page.parent().unwrap()).unwrap();
    std::fs::write(&note_page, "export default function NoteV2() {}").unwrap();
    std::fs::write(&post_page, "export default function Post() {}").unwrap();
    let _snap2 = engine.commit_snapshot("Update dynamic routes").unwrap();

    engine.rollback(&snap1.rev, &manifest, false, &[]).unwrap();
    assert_eq!(
        std::fs::read_to_string(&note_page).unwrap(),
        "export default function NoteV1() {}"
    );
    assert!(!post_page.exists());
}

#[test]
fn rollback_restore_data_does_not_match_stale_mutable_head_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("app.js"), "v1").unwrap();

    let manifest = FictilManifest::sample_web("head1234", "MutableHead");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let _snap1 = engine.commit_snapshot("v1").unwrap();

    // Backup taken using mutable "HEAD" while HEAD points to snap1
    let backup = engine
        .backup_runtime_data("HEAD", &manifest, 10 * 1024 * 1024)
        .unwrap();
    assert!(backup.created);

    // Advance HEAD to snap2
    std::fs::write(ws.join("app.js"), "v2").unwrap();
    let snap2 = engine.commit_snapshot("v2").unwrap();

    // Rolling back "HEAD" with restore_data = true must NOT reuse snap1's "HEAD" backup
    let err = engine.rollback("HEAD", &manifest, true, &[]).unwrap_err();
    assert!(
        matches!(err, SnapshotError::BackupNotFound(ref rev) if rev == &snap2.rev),
        "expected BackupNotFound({}) got {err:?}",
        snap2.rev
    );
}

#[test]
fn backup_skips_non_source_dirs_and_windows_ntfs_junctions() {
    let tmp = tempfile::tempdir().unwrap();
    let external = tmp.path().join("external");
    std::fs::create_dir_all(&external).unwrap();
    std::fs::write(external.join("secret.db"), "do-not-backup").unwrap();

    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    for dir in [
        "node_modules/pkg",
        ".venv/lib",
        "__pycache__",
        "dist",
        ".next",
    ] {
        std::fs::create_dir_all(ws.join(dir)).unwrap();
    }
    std::fs::write(ws.join("app.db"), "real-app-db").unwrap();
    std::fs::write(ws.join("node_modules/pkg/fixture.db"), "fixture").unwrap();
    std::fs::write(ws.join(".venv/lib/test.db"), "venv-db").unwrap();
    std::fs::write(ws.join("__pycache__/x.db"), "pycache-db").unwrap();
    std::fs::write(ws.join("dist/bundle.sqlite"), "dist-db").unwrap();
    std::fs::write(ws.join(".next/cache.db"), "next-db").unwrap();

    #[cfg(windows)]
    {
        let junction = ws.join("ext_link");
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &external.to_string_lossy(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
    }

    let mut manifest = FictilManifest::sample_web("skip1234", "SkipDirs");
    manifest.userdata_paths = vec!["*.db".into(), "*.sqlite".into()];

    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("Initial").unwrap();

    let backup = engine
        .backup_runtime_data(&snap1.rev, &manifest, 10 * 1024 * 1024)
        .unwrap();
    assert!(backup.created);
    assert!(backup.backup_dir.join("workspace/app.db").exists());
    assert!(!backup
        .backup_dir
        .join("workspace/node_modules/pkg/fixture.db")
        .exists());
    assert!(!backup
        .backup_dir
        .join("workspace/.venv/lib/test.db")
        .exists());
    assert!(!backup
        .backup_dir
        .join("workspace/__pycache__/x.db")
        .exists());
    assert!(!backup
        .backup_dir
        .join("workspace/dist/bundle.sqlite")
        .exists());
    assert!(!backup
        .backup_dir
        .join("workspace/.next/cache.db")
        .exists());
    assert!(!backup
        .backup_dir
        .join("workspace/ext_link/secret.db")
        .exists());
}

#[test]
fn rollback_preserves_unlisted_user_file_created_after_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/app.js"), "v1").unwrap();

    let manifest = FictilManifest::sample_web("postbak1", "PostBackup");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("v1").unwrap();

    let backup = engine
        .backup_runtime_data(&snap1.rev, &manifest, 10 * 1024 * 1024)
        .unwrap();
    assert!(backup.created);

    // AI commits v2 adding src/broken.js
    std::fs::write(ws.join("src/app.js"), "v2-broken").unwrap();
    std::fs::write(ws.join("src/broken.js"), "boom").unwrap();
    let _snap2 = engine.commit_snapshot("v2").unwrap();

    // User creates an unlisted runtime file AFTER backup_runtime_data() (not in preserved-untracked.json)
    std::fs::write(ws.join("user_after_backup.txt"), "must-survive-100%").unwrap();

    engine.rollback(&snap1.rev, &manifest, false, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("src/app.js")).unwrap(), "v1");
    assert!(!ws.join("src/broken.js").exists());
    assert_eq!(
        std::fs::read_to_string(ws.join("user_after_backup.txt")).unwrap(),
        "must-survive-100%"
    );
}

#[test]
fn rollback_preserves_unlisted_user_file_with_no_prior_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/app.js"), "v1").unwrap();

    let manifest = FictilManifest::sample_web("nobakusr", "NoPriorBackup");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("v1").unwrap();

    // AI commits v2 without ever calling backup_runtime_data()
    std::fs::write(ws.join("src/app.js"), "v2-broken").unwrap();
    std::fs::write(ws.join("src/ai_added.js"), "remove-me").unwrap();
    let _snap2 = engine.commit_snapshot("v2").unwrap();

    // User creates an unlisted runtime file (no preserved-untracked.json exists at all)
    std::fs::write(ws.join("user_no_backup.txt"), "keep-me-forever").unwrap();

    engine.rollback(&snap1.rev, &manifest, false, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("src/app.js")).unwrap(), "v1");
    assert!(!ws.join("src/ai_added.js").exists());
    assert_eq!(
        std::fs::read_to_string(ws.join("user_no_backup.txt")).unwrap(),
        "keep-me-forever"
    );
}

#[test]
fn list_snapshots_reports_has_data_backup_and_changed_files_between() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    let userdata = sandbox.join("userdata");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&userdata).unwrap();
    std::fs::write(ws.join("package.json"), r#"{"name":"demo","version":"1.0.0"}"#).unwrap();
    std::fs::write(ws.join("app.js"), "console.log('v1');").unwrap();
    std::fs::write(userdata.join("state.json"), r#"{"count":1}"#).unwrap();

    let manifest = FictilManifest::sample_web("meta1234", "MetaApp");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let v1 = engine.commit_snapshot("v1").unwrap();
    assert!(!v1.has_data_backup);
    assert!(!engine.has_data_backup(&v1.rev).unwrap());

    let backup = engine
        .backup_runtime_data(&v1.rev, &manifest, 10 * 1024 * 1024)
        .unwrap();
    assert!(backup.created);
    assert!(engine.has_data_backup(&v1.rev).unwrap());

    std::fs::write(ws.join("package.json"), r#"{"name":"demo","version":"2.0.0"}"#).unwrap();
    let v2 = engine.commit_snapshot("v2").unwrap();
    assert!(!v2.has_data_backup);
    assert!(!engine.has_data_backup(&v2.rev).unwrap());

    let snaps = engine.list_snapshots().unwrap();
    assert_eq!(snaps.len(), 2);
    let snap_v1 = snaps.iter().find(|s| s.rev == v1.rev).unwrap();
    let snap_v2 = snaps.iter().find(|s| s.rev == v2.rev).unwrap();
    assert!(snap_v1.has_data_backup);
    assert!(!snap_v2.has_data_backup);

    let json_val = serde_json::to_value(snap_v1).unwrap();
    assert_eq!(json_val.get("hasDataBackup"), Some(&serde_json::Value::Bool(true)));
    assert_eq!(
        json_val.get("shortRev"),
        Some(&serde_json::Value::String(snap_v1.short_rev.clone()))
    );

    let changed = engine.changed_files_between(&v1.rev, &v2.rev).unwrap();
    assert_eq!(changed, vec!["package.json".to_string()]);
}

#[test]
fn backup_runtime_data_skips_exclusively_locked_webview2_lock_sentinel() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    let leveldb_dir = sandbox.join("webview2/EBWebView/Default/Local Storage/leveldb");
    let idb_dir = sandbox.join("webview2/EBWebView/Default/IndexedDB/app.leveldb");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&leveldb_dir).unwrap();
    std::fs::create_dir_all(&idb_dir).unwrap();
    std::fs::write(ws.join("app.js"), "console.log('ok');").unwrap();
    std::fs::write(leveldb_dir.join("000003.log"), "real-ls-data").unwrap();
    std::fs::write(leveldb_dir.join("LOG.old"), "stale-log").unwrap();
    std::fs::write(idb_dir.join("000004.log"), "real-idb-data").unwrap();

    let lock_path = leveldb_dir.join("LOCK");
    #[cfg(windows)]
    let _lock_guard = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&lock_path)
            .unwrap()
    };
    #[cfg(not(windows))]
    {
        std::fs::write(&lock_path, "").unwrap();
    }

    let manifest = FictilManifest::sample_web("lock1234", "LockApp");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap = engine.commit_snapshot("v1").unwrap();

    let result = engine
        .backup_runtime_data(&snap.rev, &manifest, 10 * 1024 * 1024)
        .unwrap();
    assert!(result.created);
    assert!(result
        .backup_dir
        .join("webview2/EBWebView/Default/Local Storage/leveldb/000003.log")
        .exists());
    assert!(result
        .backup_dir
        .join("webview2/EBWebView/Default/IndexedDB/app.leveldb/000004.log")
        .exists());
    assert!(!result
        .backup_dir
        .join("webview2/EBWebView/Default/Local Storage/leveldb/LOCK")
        .exists());
    assert!(!result
        .backup_dir
        .join("webview2/EBWebView/Default/Local Storage/leveldb/LOG.old")
        .exists());
}

#[test]
fn backup_meta_and_preserved_untracked_with_utf8_bom_parse_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    let userdata = sandbox.join("userdata");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&userdata).unwrap();
    std::fs::write(ws.join("app.js"), "v1").unwrap();
    std::fs::write(userdata.join("state.json"), "{}").unwrap();

    let manifest = FictilManifest::sample_web("bom12345", "BomApp");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let v1 = engine.commit_snapshot("v1").unwrap();
    std::fs::write(ws.join("untracked.txt"), "keep").unwrap();
    let backup = engine
        .backup_runtime_data(&v1.rev, &manifest, 10 * 1024 * 1024)
        .unwrap();
    assert!(backup.created);

    // Prepend UTF-8 BOM to both backup-meta.json and preserved-untracked.json
    let meta_path = backup.backup_dir.join("backup-meta.json");
    let meta_raw = std::fs::read_to_string(&meta_path).unwrap();
    std::fs::write(&meta_path, format!("\u{feff}{meta_raw}")).unwrap();

    let preserved_path = sandbox.join(".fictil/preserved-untracked.json");
    let preserved_raw = std::fs::read_to_string(&preserved_path).unwrap();
    std::fs::write(&preserved_path, format!("\u{feff}{preserved_raw}")).unwrap();

    assert!(engine.has_data_backup(&v1.rev).unwrap());
    let snaps = engine.list_snapshots().unwrap();
    assert_eq!(snaps.len(), 1);
    assert!(snaps[0].has_data_backup);

    std::fs::write(ws.join("app.js"), "v2").unwrap();
    let v2 = engine.commit_snapshot("v2").unwrap();
    assert!(!v2.has_data_backup);
}

#[test]
fn ensure_milestone_tag_is_idempotent_and_preserves_original_v1() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("app.js"), "console.log('v1');").unwrap();

    let manifest = FictilManifest::sample_web("tag12345", "TagApp");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let v1 = engine.commit_snapshot("Initial v1").unwrap();

    assert!(engine.ensure_milestone_tag("v1").unwrap());

    std::fs::write(ws.join("app.js"), "console.log('v2');").unwrap();
    let v2 = engine.commit_snapshot("Updated v2").unwrap();
    assert_ne!(v1.rev, v2.rev);

    assert!(!engine.ensure_milestone_tag("v1").unwrap());

    let snaps = engine.list_snapshots().unwrap();
    let snap_v1 = snaps.iter().find(|s| s.rev == v1.rev).unwrap();
    let snap_v2 = snaps.iter().find(|s| s.rev == v2.rev).unwrap();
    assert!(snap_v1.tags.contains(&"v1".to_string()));
    assert!(!snap_v2.tags.contains(&"v1".to_string()));
}

#[test]
fn commit_if_dirty_commits_unborn_and_dirty_trees_and_skips_clean_head() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("app.js"), "console.log('initial');").unwrap();

    let manifest = FictilManifest::sample_web("dirty123", "DirtyApp");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));

    // Unborn repository -> commits initial snapshot.
    let rev1 = engine
        .commit_if_dirty("Initial commit", &manifest)
        .unwrap()
        .expect("unborn repo should create a commit");
    assert_eq!(engine.list_snapshots().unwrap().len(), 1);

    // Clean working tree -> returns None without adding an empty commit.
    assert!(engine
        .commit_if_dirty("No-op commit", &manifest)
        .unwrap()
        .is_none());
    assert_eq!(engine.list_snapshots().unwrap().len(), 1);

    // Dirty working tree -> commits changes and returns new revision.
    std::fs::write(ws.join("app.js"), "console.log('dirty-edit');").unwrap();
    let rev2 = engine
        .commit_if_dirty("Install milestone v1", &manifest)
        .unwrap()
        .expect("dirty tree should create a commit");
    assert_ne!(rev1, rev2);
    assert_eq!(engine.list_snapshots().unwrap().len(), 2);
}

#[test]
fn pin_upstream_ref_anchors_initial_commit_idempotently_across_edits_and_rollbacks() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = tmp.path().join("sb");
    let ws = sandbox.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("app.js"), "console.log('upstream-v1');").unwrap();

    let manifest = FictilManifest::sample_web("upstr123", "UpstreamApp");
    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    assert_eq!(engine.upstream_rev(), None);

    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("Imported source").unwrap();
    let pinned1 = engine.pin_upstream_ref(None).unwrap();
    assert_eq!(pinned1, snap1.rev);
    assert_eq!(engine.upstream_rev().as_deref(), Some(snap1.rev.as_str()));
    assert_eq!(fictil_snapshot::UPSTREAM_REF, "refs/fictil/upstream");

    // Subsequent user/AI edits and re-pinning must never drift refs/fictil/upstream.
    std::fs::write(ws.join("app.js"), "console.log('custom-v2');").unwrap();
    let snap2 = engine.commit_snapshot("AI tweak").unwrap();
    assert_ne!(snap2.rev, snap1.rev);
    let pinned2 = engine.pin_upstream_ref(None).unwrap();
    assert_eq!(pinned2, snap1.rev);
    assert_eq!(engine.upstream_rev().as_deref(), Some(snap1.rev.as_str()));

    // list_snapshots and rollback remain unaffected by the extra ref.
    let snaps = engine.list_snapshots().unwrap();
    assert_eq!(snaps.len(), 2);
    engine.rollback(&snap1.rev, &manifest, false, &[]).unwrap();
    assert_eq!(engine.upstream_rev().as_deref(), Some(snap1.rev.as_str()));
    assert_eq!(
        std::fs::read_to_string(ws.join("app.js")).unwrap(),
        "console.log('upstream-v1');"
    );
}
