use kiln_core::KilnManifest;
use kiln_snapshot::{SnapshotEngine, SnapshotError};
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

    let mut manifest = KilnManifest::sample_web("a1b2c3d4", "Notes");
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

    let mut manifest = KilnManifest::sample_web("wal12345", "WalApp");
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

    let manifest = KilnManifest::sample_web("rot12345", "Rotate");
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

    let backups_root = sandbox.join(".kiln/data-backups");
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

    let manifest = KilnManifest::sample_web("esc12345", "Escape");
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
    let mut manifest = KilnManifest::sample_web("uni12345", "Unicode");
    manifest.userdata_paths = vec!["*.sqlite".into()];

    let engine = SnapshotEngine::new(sandbox.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let snap1 = engine.commit_snapshot("Initial import").unwrap();
    engine.tag_milestone("v1").unwrap();

    // Verify .env files were never committed to shadow git
    let ls = Command::new("git")
        .args([
            format!("--git-dir={}", sandbox.join(".kiln/history.git").display()),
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

    let manifest = KilnManifest::sample_web("nobak123", "NoBackup");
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
