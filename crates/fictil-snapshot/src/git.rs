use crate::{
    SnapshotEngine, SnapshotError, SnapshotInfo, UpstreamSyncReport, UpstreamSyncStatus,
};
use fictil_core::FictilManifest;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use uuid::Uuid;

const MAX_EXPORT_PATCH_BYTES: usize = 2 * 1024 * 1024;

const AUTHOR_NAME: &str = "Fictil";
const AUTHOR_EMAIL: &str = "snapshot@fictil.local";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(crate) const SQLITE_EXTENSIONS: &[&str] = &[".db", ".sqlite", ".sqlite3", ".db3"];
pub(crate) const SQLITE_SIDECAR_SUFFIXES: &[&str] = &["-wal", "-shm"];

pub(crate) const MANDATORY_EXCLUDES: &[&str] = &[
    "node_modules/",
    "target/",
    ".venv/",
    "venv/",
    "__pycache__/",
    "dist/",
    ".next/",
    ".env",
    ".env.*",
    ".git/",
    "**/.git/",
];

pub(crate) struct GitRunner<'a> {
    engine: &'a SnapshotEngine,
}

impl<'a> GitRunner<'a> {
    pub(crate) fn new(engine: &'a SnapshotEngine) -> Self {
        Self { engine }
    }

    fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.engine.git_exe);
        // Disable global GPG signing and git hooks so host config never breaks Shadow Git.
        cmd.args(["-c", "commit.gpgsign=false", "-c", "core.hooksPath="]);
        // Isolate from any inherited repository environment variables.
        cmd.env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
            .env_remove("GIT_COMMON_DIR")
            .env("GIT_AUTHOR_NAME", AUTHOR_NAME)
            .env("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL)
            .env("GIT_COMMITTER_NAME", AUTHOR_NAME)
            .env("GIT_COMMITTER_EMAIL", AUTHOR_EMAIL);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    fn shadow_command(&self) -> Command {
        let mut cmd = self.base_command();
        cmd.arg(format!("--git-dir={}", self.engine.history_dir().display()))
            .arg(format!("--work-tree={}", self.engine.workspace_dir().display()))
            .args(["-c", "core.autocrlf=false", "-c", "core.quotepath=false"]);
        let ws = self.engine.workspace_dir();
        if ws.is_dir() {
            cmd.current_dir(ws);
        }
        cmd
    }

    pub(crate) fn run(&self, args: &[&str]) -> Result<Output, SnapshotError> {
        let output = self.shadow_command().args(args).output()?;
        ensure_success(args, output)
    }

    pub(crate) fn run_with_stdin(
        &self,
        args: &[&str],
        stdin_bytes: &[u8],
    ) -> Result<Output, SnapshotError> {
        let mut child = self
            .shadow_command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_bytes)?;
        }
        let output = child.wait_with_output()?;
        ensure_success(args, output)
    }

    pub(crate) fn run_raw(&self, args: &[&str]) -> Result<Output, SnapshotError> {
        Ok(self.shadow_command().args(args).output()?)
    }

    pub(crate) fn init_bare(&self) -> Result<(), SnapshotError> {
        let history_dir = self.engine.history_dir();
        if let Some(parent) = history_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        let history_str = history_dir.to_string_lossy().into_owned();
        let args = ["-c", "init.defaultBranch=main", "init", "--bare", &history_str];
        let output = self.base_command().args(args).output()?;
        ensure_success(&args, output)?;
        Ok(())
    }

    pub(crate) fn has_head(&self) -> Result<bool, SnapshotError> {
        if !self.engine.history_dir().join("HEAD").is_file() {
            return Ok(false);
        }
        let output = self.run_raw(&["rev-parse", "--verify", "--quiet", "HEAD"])?;
        Ok(output.status.success())
    }

    pub(crate) fn resolve_commit(&self, rev: &str) -> Result<String, SnapshotError> {
        let trimmed = rev.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            return Err(SnapshotError::InvalidInput(format!(
                "invalid revision specifier: {rev:?}"
            )));
        }
        let spec = format!("{trimmed}^{{commit}}");
        let output = self.run_raw(&["rev-parse", "--verify", "--quiet", &spec])?;
        if !output.status.success() {
            return Err(SnapshotError::RevisionNotFound(trimmed.to_string()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub(crate) fn resolve_commit_optional(&self, rev: &str) -> Option<String> {
        if !self.engine.history_dir().join("HEAD").is_file() {
            return None;
        }
        self.resolve_commit(rev).ok()
    }

    pub(crate) fn list_tracked_files(&self) -> Result<Vec<String>, SnapshotError> {
        if !self.engine.history_dir().join("index").is_file() {
            return Ok(Vec::new());
        }
        let output = self.run(&["ls-files", "-z"])?;
        Ok(split_nul_strings(&output.stdout))
    }

    pub(crate) fn list_tree_files(&self, rev: &str) -> Result<Vec<String>, SnapshotError> {
        let output = self.run(&["ls-tree", "-r", "--name-only", "-z", rev])?;
        Ok(split_nul_strings(&output.stdout))
    }

    pub(crate) fn list_untracked_files(&self) -> Result<Vec<String>, SnapshotError> {
        if !self.engine.history_dir().join("HEAD").is_file()
            || !self.engine.workspace_dir().is_dir()
        {
            return Ok(Vec::new());
        }
        let output = self.run(&["ls-files", "--others", "--exclude-standard", "-z"])?;
        Ok(split_nul_strings(&output.stdout))
    }

    pub(crate) fn mark_skip_worktree(&self, paths: &[String]) -> Result<(), SnapshotError> {
        if paths.is_empty() {
            return Ok(());
        }
        let payload = join_nul_strings(paths);
        self.run_with_stdin(&["update-index", "--skip-worktree", "-z", "--stdin"], &payload)?;
        Ok(())
    }

    pub(crate) fn stage_workspace_changes(&self, engine: &SnapshotEngine) -> Result<(), SnapshotError> {
        // 1. Stage modifications/deletions for already-tracked files (--skip-worktree files are skipped by git).
        self.run(&["add", "-u"])?;

        // 2. Stage new untracked non-excluded files EXCEPT pre-existing user runtime files
        // captured at backup_runtime_data time and any .git metadata path.
        let preserved = load_preserved_untracked(engine)?;
        let untracked = self.list_untracked_files()?;
        let to_add: Vec<String> = untracked
            .into_iter()
            .filter(|rel| !has_git_component(rel) && !preserved.contains(rel))
            .collect();
        if !to_add.is_empty() {
            let payload = join_nul_strings(&to_add);
            self.run_with_stdin(
                &[
                    "--literal-pathspecs",
                    "add",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                &payload,
            )?;
        }
        Ok(())
    }

    pub(crate) fn has_staged_changes(&self) -> Result<bool, SnapshotError> {
        if !self.has_head()? {
            return Ok(true);
        }
        let output = self.run_raw(&["diff", "--cached", "--quiet"])?;
        match output.status.code() {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            code => Err(SnapshotError::Git {
                args: "diff --cached --quiet".to_string(),
                code,
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }),
        }
    }

    pub(crate) fn commit_with_message(
        &self,
        summary: &str,
        allow_empty: bool,
    ) -> Result<SnapshotInfo, SnapshotError> {
        if allow_empty {
            self.run(&["commit", "--allow-empty", "-m", summary])?;
        } else {
            self.run(&["commit", "-m", summary])?;
        }
        self.head_snapshot_info()
    }

    pub(crate) fn head_snapshot_info(&self) -> Result<SnapshotInfo, SnapshotError> {
        let output = self.run(&["show", "--no-patch", "--format=%H%x1f%cI%x1f%s", "HEAD"])?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut parts = text.trim_end_matches(&['\r', '\n'][..]).splitn(3, '\x1f');
        let rev = parts
            .next()
            .ok_or_else(|| SnapshotError::InvalidInput("missing commit sha from git show".into()))?
            .to_string();
        let timestamp = parts.next().unwrap_or_default().to_string();
        let summary = parts.next().unwrap_or_default().to_string();
        let tags_by_rev = self.load_tags_by_commit()?;
        let tags = tags_by_rev.get(&rev).cloned().unwrap_or_default();
        let has_data_backup = crate::backup::list_backed_up_revs(self.engine)?.contains(&rev);
        Ok(SnapshotInfo {
            short_rev: short_sha(&rev),
            tags,
            rev,
            summary,
            timestamp,
            has_data_backup,
        })
    }

    pub(crate) fn load_tags_by_commit(&self) -> Result<HashMap<String, Vec<String>>, SnapshotError> {
        let output = self.run(&[
            "for-each-ref",
            "--format=%(objectname)%09%(*objectname)%09%(refname:short)",
            "refs/tags",
        ])?;
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if line.is_empty() {
                continue;
            }
            let mut parts = line.splitn(3, '\t');
            let obj = parts.next().unwrap_or_default();
            let peeled = parts.next().unwrap_or_default();
            let tag = parts.next().unwrap_or_default();
            if tag.is_empty() {
                continue;
            }
            let target = if !peeled.is_empty() { peeled } else { obj };
            if !target.is_empty() {
                map.entry(target.to_string())
                    .or_default()
                    .push(tag.to_string());
            }
        }
        for tags in map.values_mut() {
            tags.sort();
            tags.dedup();
        }
        Ok(map)
    }

    pub(crate) fn diff_name_status_no_renames(
        &self,
        from_rev: &str,
        to_rev: &str,
    ) -> Result<Vec<(String, String)>, SnapshotError> {
        let output = self.run(&["diff", "--no-renames", "--name-status", "-z", from_rev, to_rev])?;
        let tokens = split_nul_strings(&output.stdout);
        let mut entries = Vec::with_capacity(tokens.len() / 2);
        let mut iter = tokens.into_iter();
        while let (Some(status), Some(path)) = (iter.next(), iter.next()) {
            entries.push((status, path));
        }
        Ok(entries)
    }

    pub(crate) fn checkout_paths(
        &self,
        rev: &str,
        paths: &[String],
    ) -> Result<(), SnapshotError> {
        if paths.is_empty() {
            return Ok(());
        }
        let payload = join_nul_strings(paths);
        self.run_with_stdin(
            &[
                "--literal-pathspecs",
                "checkout",
                rev,
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            &payload,
        )?;
        Ok(())
    }

    pub(crate) fn update_ref(&self, ref_name: &str, rev: &str) -> Result<(), SnapshotError> {
        self.run(&["update-ref", ref_name, rev])?;
        Ok(())
    }

    pub(crate) fn reset_mixed(&self, rev: &str) -> Result<(), SnapshotError> {
        self.run(&["reset", "--mixed", rev])?;
        Ok(())
    }
}

pub(crate) fn init_or_sync(
    engine: &SnapshotEngine,
    manifest: &FictilManifest,
) -> Result<(), SnapshotError> {
    let history_dir = engine.history_dir();
    let runner = engine.git();
    if !history_dir.join("HEAD").is_file() {
        runner.init_bare()?;
    }

    write_exclude_file(&history_dir.join("info/exclude"), &manifest.userdata_paths)?;

    // Protect any already-tracked seed files matching userdata_paths so checkout never overwrites them.
    if !manifest.userdata_paths.is_empty() {
        let tracked = runner.list_tracked_files()?;
        let seed_paths: Vec<String> = tracked
            .into_iter()
            .filter(|rel| matches_any_userdata_pattern(rel, &manifest.userdata_paths))
            .collect();
        runner.mark_skip_worktree(&seed_paths)?;
    }
    Ok(())
}

pub(crate) fn commit_snapshot(
    engine: &SnapshotEngine,
    summary: &str,
) -> Result<SnapshotInfo, SnapshotError> {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return Err(SnapshotError::InvalidInput(
            "snapshot summary must not be empty".into(),
        ));
    }
    let runner = engine.git();
    if !engine.history_dir().join("HEAD").is_file() {
        return Err(SnapshotError::InvalidInput(
            "shadow git repository is not initialized; call init_or_sync first".into(),
        ));
    }
    runner.stage_workspace_changes(engine)?;
    runner.commit_with_message(trimmed, true)
}

pub(crate) fn commit_if_dirty(
    engine: &SnapshotEngine,
    message: &str,
    manifest: &FictilManifest,
) -> Result<Option<String>, SnapshotError> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err(SnapshotError::InvalidInput(
            "snapshot summary must not be empty".into(),
        ));
    }
    init_or_sync(engine, manifest)?;
    let runner = engine.git();
    let had_head = runner.has_head()?;
    runner.stage_workspace_changes(engine)?;
    if had_head && !runner.has_staged_changes()? {
        return Ok(None);
    }
    let info = runner.commit_with_message(trimmed, !had_head)?;
    Ok(Some(info.rev))
}

fn validate_milestone_tag(tag: &str) -> Result<&str, SnapshotError> {
    let trimmed = tag.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(SnapshotError::InvalidInput(format!(
            "invalid milestone tag: {tag:?}"
        )));
    }
    Ok(trimmed)
}

pub(crate) fn upstream_rev(engine: &SnapshotEngine) -> Option<String> {
    engine.git().resolve_commit_optional(crate::UPSTREAM_REF)
}

pub(crate) fn pin_upstream_ref(
    engine: &SnapshotEngine,
    rev: Option<&str>,
) -> Result<String, SnapshotError> {
    let runner = engine.git();
    if let Some(existing) = runner.resolve_commit_optional(crate::UPSTREAM_REF) {
        return Ok(existing);
    }
    let target = rev.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("HEAD");
    let commit_sha = runner.resolve_commit(target)?;
    runner.update_ref(crate::UPSTREAM_REF, &commit_sha)?;
    Ok(commit_sha)
}

pub(crate) fn export_upstream_patch(
    engine: &SnapshotEngine,
) -> Result<Option<String>, SnapshotError> {
    let runner = engine.git();
    let Some(upstream) = runner.resolve_commit_optional(crate::UPSTREAM_REF) else {
        return Ok(None);
    };
    if !runner.has_head()? {
        return Ok(None);
    }
    let range = format!("{upstream}..HEAD");
    let output = runner.run(&["diff", "--no-color", "--no-ext-diff", &range])?;
    if output.stdout.is_empty() {
        return Ok(None);
    }
    if output.stdout.len() > MAX_EXPORT_PATCH_BYTES {
        return Err(SnapshotError::InvalidInput(format!(
            "upstream customization patch exceeds {MAX_EXPORT_PATCH_BYTES} bytes"
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(text))
    }
}

struct TempDirCleanup(PathBuf);
impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn sync_upstream_and_merge(
    engine: &SnapshotEngine,
    repo_url: &str,
    manifest: &FictilManifest,
    proxy_env: &[(String, String)],
) -> Result<UpstreamSyncReport, SnapshotError> {
    let url = repo_url.trim();
    if url.is_empty() || url.starts_with('-') || url.contains('\0') {
        return Err(SnapshotError::InvalidInput(format!(
            "invalid upstream repo URL: {repo_url:?}"
        )));
    }
    let is_file = url.starts_with("file://");
    let is_http = url.starts_with("https://") || url.starts_with("http://127.0.0.1");
    let is_local_dir = !url.contains("://") && Path::new(url).is_absolute();
    if !is_file && !is_http && !is_local_dir {
        return Err(SnapshotError::InvalidInput(format!(
            "unsupported upstream URL scheme: {repo_url:?}"
        )));
    }

    init_or_sync(engine, manifest)?;
    let runner = engine.git();
    if !runner.has_head()? {
        let _ = commit_snapshot(engine, "Initial workspace snapshot")?;
    }

    // 1. Always create a pre-sync safety snapshot commit so the user can 1-click rollback.
    let _ = commit_if_dirty(engine, "Auto safety snapshot before upstream sync", manifest)?;
    let safety_rev = runner.resolve_commit("HEAD")?;

    // Ensure `refs/fictil/upstream` exists (default to earliest root commit if missing).
    let upstream_rev = if let Some(existing) = runner.resolve_commit_optional(crate::UPSTREAM_REF) {
        existing
    } else {
        let root_out = runner.run(&["rev-list", "--max-parents=0", "HEAD"])?;
        let root_sha = String::from_utf8_lossy(&root_out.stdout)
            .lines()
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&safety_rev)
            .to_string();
        runner.update_ref(crate::UPSTREAM_REF, &root_sha)?;
        root_sha
    };

    // 2. Stage latest upstream into an isolated scratch folder:
    //    - Local source directory: safely copy non-ignored regular files (zero symlinks/reparse).
    //    - Git URL (`https://`, `http://127.0.0.1`, `file://`): shallow clone with hardened git flags.
    let stage_root = engine
        .sandbox_dir
        .join(".fictil")
        .join(format!("tmp-upstream-sync-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&stage_root)?;
    let _stage_cleanup = TempDirCleanup(stage_root.clone());
    let clone_dir = stage_root.join("clone");

    if is_local_dir {
        copy_local_upstream_tree(Path::new(url), &engine.sandbox_dir, &clone_dir, manifest)?;
    } else {
        let mut clone_cmd = runner.base_command();
        let allow_proto = if is_file { "file" } else { "https:http" };
        let file_allow = if is_file { "always" } else { "never" };
        clone_cmd
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .env("GIT_ALLOW_PROTOCOL", allow_proto);
        if !is_file {
            for (k, v) in proxy_env {
                clone_cmd.env(k, v);
            }
        }
        clone_cmd
            .args([
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.symlinks=false",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "protocol.ext.allow=never",
                "-c",
                &format!("protocol.file.allow={file_allow}"),
                "clone",
                "--depth",
                "1",
                "--no-recurse-submodules",
                "--",
                url,
            ])
            .arg(&clone_dir);
        let clone_out = clone_cmd.output()?;
        ensure_success(&["clone", url], clone_out)?;
    }

    // Reject symlinks/reparse points inside freshly cloned upstream tree.
    let rel_files = collect_safe_clone_files(&clone_dir, manifest)?;

    // 3. Build an exact Git tree object for the incoming upstream snapshot using a scratch index.
    let temp_index = stage_root.join("incoming.idx");
    let mut stage_cmd = runner.base_command();
    stage_cmd
        .arg(format!("--git-dir={}", engine.history_dir().display()))
        .arg(format!("--work-tree={}", clone_dir.display()))
        .args(["-c", "core.autocrlf=false", "-c", "core.quotepath=false"])
        .env("GIT_INDEX_FILE", &temp_index)
        .current_dir(&clone_dir);

    if !rel_files.is_empty() {
        let payload = join_nul_strings(&rel_files);
        let mut child = stage_cmd
            .args([
                "--literal-pathspecs",
                "add",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&payload)?;
        }
        let add_out = child.wait_with_output()?;
        ensure_success(&["add", "(incoming upstream)"], add_out)?;
    }

    // Carry forward `fictil.manifest.json` and any protected `userdata_paths` blobs that
    // already existed in `refs/fictil/upstream` so Git's 3-way merge treats them as unchanged
    // by upstream instead of deleting them or reporting spurious modify/delete conflicts.
    preserve_protected_base_entries(
        &runner,
        &engine.history_dir(),
        &temp_index,
        &upstream_rev,
        manifest,
    )?;

    let write_tree_out = runner
        .base_command()
        .arg(format!("--git-dir={}", engine.history_dir().display()))
        .env("GIT_INDEX_FILE", &temp_index)
        .args(["write-tree"])
        .output()?;
    let write_tree_ok = ensure_success(&["write-tree"], write_tree_out)?;
    let incoming_tree = String::from_utf8_lossy(&write_tree_ok.stdout)
        .trim()
        .to_string();

    let upstream_tree_spec = format!("{upstream_rev}^{{tree}}");
    let upstream_tree_out = runner.run(&["rev-parse", &upstream_tree_spec])?;
    let upstream_tree = String::from_utf8_lossy(&upstream_tree_out.stdout)
        .trim()
        .to_string();

    if incoming_tree == upstream_tree {
        return Ok(UpstreamSyncReport {
            status: UpstreamSyncStatus::AlreadyUpToDate,
            safety_rev,
            merged_rev: None,
            upstream_rev,
            incoming_rev: None,
            changed_files: Vec::new(),
            conflict_files: Vec::new(),
        });
    }

    // 4. Create synthetic upstream commit parented on `refs/fictil/upstream` so Git performs
    //    an exact three-way merge preserving user's AI customizations between `upstream..HEAD`.
    let commit_tree_out = runner.run(&[
        "commit-tree",
        &incoming_tree,
        "-p",
        &upstream_rev,
        "-m",
        "Incoming upstream snapshot",
    ])?;
    let incoming_commit = String::from_utf8_lossy(&commit_tree_out.stdout)
        .trim()
        .to_string();

    let changed_files = changed_files_between(engine, &upstream_rev, &incoming_commit)?;

    // 5. Execute three-way merge (`--no-commit --no-ff`).
    let merge_out = runner.run_raw(&["merge", "--no-commit", "--no-ff", &incoming_commit])?;
    if merge_out.status.success() {
        let info = runner.commit_with_message("Sync upstream updates", true)?;
        runner.update_ref(crate::UPSTREAM_REF, &incoming_commit)?;
        return Ok(UpstreamSyncReport {
            status: UpstreamSyncStatus::Merged,
            safety_rev,
            merged_rev: Some(info.rev),
            upstream_rev: incoming_commit,
            incoming_rev: None,
            changed_files,
            conflict_files: Vec::new(),
        });
    }

    // Collect unmerged conflict paths and clear MERGE_HEAD via `reset --mixed HEAD`
    // while keeping conflict markers in workspace for Companion AI resolution or 1-click rollback.
    let conflict_out = runner.run_raw(&["diff", "--name-only", "--diff-filter=U", "-z"])?;
    let conflict_files = split_nul_strings(&conflict_out.stdout);
    let _ = runner.run_raw(&["reset", "--mixed", "HEAD"]);
    // Also remove leftover MERGE_* metadata files inside `.fictil/history.git`.
    for meta_file in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE", "ORIG_HEAD"] {
        let _ = fs::remove_file(engine.history_dir().join(meta_file));
    }

    if conflict_files.is_empty() {
        return Err(SnapshotError::Git {
            args: format!("merge --no-commit --no-ff {incoming_commit}"),
            code: merge_out.status.code(),
            stderr: String::from_utf8_lossy(&merge_out.stderr).trim().to_string(),
        });
    }

    Ok(UpstreamSyncReport {
        status: UpstreamSyncStatus::Conflicts,
        safety_rev,
        merged_rev: None,
        upstream_rev,
        incoming_rev: Some(incoming_commit),
        changed_files,
        conflict_files,
    })
}

fn is_reparse_or_symlink_meta(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn is_protected_manifest_or_userdata(rel_str: &str, manifest: &FictilManifest) -> bool {
    rel_str.eq_ignore_ascii_case("fictil.manifest.json")
        || manifest
            .userdata_paths
            .iter()
            .any(|pat| matches_userdata_pattern(rel_str, pat))
}

fn preserve_protected_base_entries(
    runner: &GitRunner,
    history_dir: &Path,
    temp_index: &Path,
    upstream_rev: &str,
    manifest: &FictilManifest,
) -> Result<(), SnapshotError> {
    let ls_out = runner.run(&["ls-tree", "-r", "-z", upstream_rev])?;
    let mut index_lines = String::new();
    for entry in ls_out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let Some(tab_pos) = entry.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let header = String::from_utf8_lossy(&entry[..tab_pos]);
        let rel_path = String::from_utf8_lossy(&entry[tab_pos + 1..]);
        if !is_protected_manifest_or_userdata(&rel_path, manifest) {
            continue;
        }
        let mut parts = header.split_whitespace();
        let (Some(mode), Some(obj_type), Some(sha)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if obj_type != "blob" {
            continue;
        }
        // `git update-index --index-info` expects `<mode> <sha>\t<path>\n` (or quoted if needed).
        index_lines.push_str(mode);
        index_lines.push(' ');
        index_lines.push_str(sha);
        index_lines.push('\t');
        index_lines.push_str(&rel_path);
        index_lines.push('\n');
    }

    if index_lines.is_empty() {
        return Ok(());
    }

    let mut update_cmd = runner.base_command();
    let mut child = update_cmd
        .arg(format!("--git-dir={}", history_dir.display()))
        .env("GIT_INDEX_FILE", temp_index)
        .args(["update-index", "--index-info"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(index_lines.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    ensure_success(&["update-index", "--index-info"], out)?;
    Ok(())
}

fn collect_safe_clone_files(
    clone_root: &Path,
    manifest: &FictilManifest,
) -> Result<Vec<String>, SnapshotError> {
    let mut files = Vec::new();
    let mut stack = vec![clone_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if is_reparse_or_symlink_meta(&meta) {
                return Err(SnapshotError::PathEscape(path));
            }
            let rel = path
                .strip_prefix(clone_root)
                .map_err(|_| SnapshotError::PathEscape(path.clone()))?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let name_lc = entry.file_name().to_string_lossy().to_ascii_lowercase();

            if meta.is_dir() {
                if matches!(
                    name_lc.as_str(),
                    ".git"
                        | "node_modules"
                        | "target"
                        | ".venv"
                        | "venv"
                        | "__pycache__"
                        | "dist"
                        | ".next"
                        | ".fictil"
                ) {
                    continue;
                }
                stack.push(path);
            } else if meta.is_file() {
                if name_lc == ".env"
                    || (name_lc.starts_with(".env.")
                        && !matches!(
                            name_lc.as_str(),
                            ".env.example" | ".env.template" | ".env.sample"
                        ))
                    || name_lc.ends_with(".dpapi")
                {
                    continue;
                }
                // Preserve user's `fictil.manifest.json` and declared userdata paths from upstream clobber.
                if is_protected_manifest_or_userdata(&rel_str, manifest) {
                    continue;
                }
                files.push(rel_str);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn copy_local_upstream_tree(
    src_root: &Path,
    sandbox_dir: &Path,
    dst_root: &Path,
    manifest: &FictilManifest,
) -> Result<(), SnapshotError> {
    let src_meta = fs::symlink_metadata(src_root).map_err(|e| {
        SnapshotError::InvalidInput(format!(
            "local upstream directory is not accessible ({}): {e}",
            src_root.display()
        ))
    })?;
    if is_reparse_or_symlink_meta(&src_meta) || !src_meta.is_dir() {
        return Err(SnapshotError::InvalidInput(format!(
            "local upstream source must be a regular directory: {}",
            src_root.display()
        )));
    }
    let canon_src = fs::canonicalize(src_root)?;
    if let Ok(canon_sandbox) = fs::canonicalize(sandbox_dir) {
        if canon_src.starts_with(&canon_sandbox) || canon_sandbox.starts_with(&canon_src) {
            return Err(SnapshotError::InvalidInput(
                "local upstream directory must not overlap with the app sandbox".into(),
            ));
        }
    }

    fs::create_dir_all(dst_root)?;
    let mut stack = vec![canon_src.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if is_reparse_or_symlink_meta(&meta) {
                continue;
            }
            let name_lc = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let rel = path
                .strip_prefix(&canon_src)
                .map_err(|_| SnapshotError::PathEscape(path.clone()))?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");

            if meta.is_dir() {
                if matches!(
                    name_lc.as_str(),
                    ".git"
                        | "node_modules"
                        | "target"
                        | ".venv"
                        | "venv"
                        | "__pycache__"
                        | "dist"
                        | ".next"
                        | ".fictil"
                ) {
                    continue;
                }
                stack.push(path);
            } else if meta.is_file() {
                if name_lc == ".env"
                    || (name_lc.starts_with(".env.")
                        && !matches!(
                            name_lc.as_str(),
                            ".env.example" | ".env.template" | ".env.sample"
                        ))
                    || name_lc.ends_with(".dpapi")
                    || is_protected_manifest_or_userdata(&rel_str, manifest)
                {
                    continue;
                }
                let target = dst_root.join(rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(&path, &target)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn tag_milestone(engine: &SnapshotEngine, tag: &str) -> Result<(), SnapshotError> {
    let trimmed = validate_milestone_tag(tag)?;
    let runner = engine.git();
    if !runner.has_head()? {
        return Err(SnapshotError::RevisionNotFound("HEAD".into()));
    }
    runner.run(&["tag", trimmed, "HEAD"])?;
    Ok(())
}

pub(crate) fn ensure_milestone_tag(
    engine: &SnapshotEngine,
    tag: &str,
) -> Result<bool, SnapshotError> {
    let trimmed = validate_milestone_tag(tag)?;
    let runner = engine.git();
    if !runner.has_head()? {
        return Err(SnapshotError::RevisionNotFound("HEAD".into()));
    }
    let ref_name = format!("refs/tags/{trimmed}");
    let check = runner.run_raw(&["show-ref", "--verify", "--quiet", &ref_name])?;
    match check.status.code() {
        Some(0) => Ok(false),
        Some(1) => {
            runner.run(&["tag", trimmed, "HEAD"])?;
            Ok(true)
        }
        code => Err(SnapshotError::Git {
            args: format!("show-ref --verify --quiet {ref_name}"),
            code,
            stderr: String::from_utf8_lossy(&check.stderr).trim().to_string(),
        }),
    }
}

pub(crate) fn list_snapshots(engine: &SnapshotEngine) -> Result<Vec<SnapshotInfo>, SnapshotError> {
    let runner = engine.git();
    if !runner.has_head()? {
        return Ok(Vec::new());
    }
    let tags_by_rev = runner.load_tags_by_commit()?;
    let backed_up_revs = crate::backup::list_backed_up_revs(engine)?;
    let output = runner.run(&["log", "HEAD", "--format=%H%x1f%cI%x1f%s%x1e"])?;
    let raw = String::from_utf8_lossy(&output.stdout);
    let mut snapshots = Vec::new();
    for record in raw.split('\x1e') {
        let trimmed = record.trim_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(3, '\x1f');
        let rev = parts.next().unwrap_or_default().to_string();
        if rev.is_empty() {
            continue;
        }
        let timestamp = parts.next().unwrap_or_default().to_string();
        let summary = parts.next().unwrap_or_default().to_string();
        let tags = tags_by_rev.get(&rev).cloned().unwrap_or_default();
        let has_data_backup = backed_up_revs.contains(&rev);
        snapshots.push(SnapshotInfo {
            short_rev: short_sha(&rev),
            rev,
            summary,
            timestamp,
            tags,
            has_data_backup,
        });
    }
    Ok(snapshots)
}

pub(crate) fn changed_files_between(
    engine: &SnapshotEngine,
    from_rev: &str,
    to_rev: &str,
) -> Result<Vec<String>, SnapshotError> {
    let runner = engine.git();
    let from = runner.resolve_commit(from_rev)?;
    let to = runner.resolve_commit(to_rev)?;
    let entries = runner.diff_name_status_no_renames(&from, &to)?;
    let unique: BTreeSet<String> = entries
        .into_iter()
        .map(|(_, path)| normalize_rel_path(&path))
        .collect();
    Ok(unique.into_iter().collect())
}

pub(crate) fn write_exclude_file(
    exclude_path: &Path,
    userdata_paths: &[String],
) -> Result<(), SnapshotError> {
    if let Some(parent) = exclude_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    for entry in MANDATORY_EXCLUDES {
        if seen.insert((*entry).to_string()) {
            lines.push((*entry).to_string());
        }
    }
    for raw in userdata_paths {
        let normalized = raw.trim().replace('\\', "/");
        let normalized = normalized.trim_start_matches("./");
        if normalized.is_empty() {
            continue;
        }
        if seen.insert(normalized.to_string()) {
            lines.push(normalized.to_string());
        }
        let trimmed_end = normalized.trim_end_matches('/');
        if is_sqlite_main_file(trimmed_end) {
            for suffix in SQLITE_SIDECAR_SUFFIXES {
                let sib = format!("{trimmed_end}{suffix}");
                if seen.insert(sib.clone()) {
                    lines.push(sib);
                }
            }
        }
    }
    let mut content = lines.join("\n");
    content.push('\n');
    fs::write(exclude_path, content)?;
    Ok(())
}

pub(crate) fn record_current_untracked(engine: &SnapshotEngine) -> Result<(), SnapshotError> {
    let untracked = engine.git().list_untracked_files()?;
    if untracked.is_empty() {
        return Ok(());
    }
    let mut preserved = load_preserved_untracked(engine)?;
    let prev_len = preserved.len();
    for rel in untracked {
        if !has_git_component(&rel) {
            preserved.insert(normalize_rel_path(&rel));
        }
    }
    if preserved.len() != prev_len {
        let path = engine.preserved_untracked_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let ordered: Vec<&String> = preserved.iter().collect();
        let bytes = serde_json::to_vec_pretty(&ordered)?;
        fs::write(path, bytes)?;
    }
    Ok(())
}

pub(crate) fn load_preserved_untracked(
    engine: &SnapshotEngine,
) -> Result<BTreeSet<String>, SnapshotError> {
    let path = engine.preserved_untracked_path();
    if !path.is_file() {
        return Ok(BTreeSet::new());
    }
    let raw = fs::read_to_string(path)?;
    let items: Vec<String> = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
    Ok(items.into_iter().map(|s| normalize_rel_path(&s)).collect())
}

pub(crate) fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    replaced.trim_start_matches("./").to_string()
}

pub(crate) fn has_git_component(rel: &str) -> bool {
    normalize_rel_path(rel)
        .split('/')
        .any(|seg| seg.eq_ignore_ascii_case(".git"))
}

pub(crate) fn is_sqlite_main_file(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    SQLITE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

pub(crate) fn strip_sqlite_sidecar_suffix(rel: &str) -> Option<&str> {
    let lower = rel.to_ascii_lowercase();
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        if lower.ends_with(suffix) {
            let base = &rel[..rel.len() - suffix.len()];
            if is_sqlite_main_file(base) {
                return Some(base);
            }
        }
    }
    None
}

pub(crate) fn matches_any_userdata_pattern(rel_path: &str, patterns: &[String]) -> bool {
    if patterns
        .iter()
        .any(|pat| matches_userdata_pattern(rel_path, pat))
    {
        return true;
    }
    // Treat SQLite -wal/-shm sidecars as matching whenever their main DB path matches.
    if let Some(base) = strip_sqlite_sidecar_suffix(rel_path) {
        return patterns
            .iter()
            .any(|pat| matches_userdata_pattern(base, pat));
    }
    false
}

pub(crate) fn matches_userdata_pattern(rel_path: &str, pattern: &str) -> bool {
    let pat = pattern.trim().replace('\\', "/");
    let pat = pat.trim_start_matches("./").trim_end_matches('/');
    if pat.is_empty() {
        return false;
    }
    let rel = normalize_rel_path(rel_path);
    let rel = rel.trim_end_matches('/');
    if rel.is_empty() {
        return false;
    }

    #[cfg(windows)]
    let (rel_cmp, pat_cmp) = (rel.to_ascii_lowercase(), pat.to_ascii_lowercase());
    #[cfg(not(windows))]
    let (rel_cmp, pat_cmp) = (rel.to_string(), pat.to_string());

    if !pat_cmp.contains('/') {
        let has_glob = pat_cmp.contains('*') || pat_cmp.contains('?');
        let segments: Vec<&str> = rel_cmp.split('/').collect();
        if has_glob {
            return segments
                .last()
                .is_some_and(|name| wildcard_match(&pat_cmp, name));
        }
        return segments.iter().any(|seg| *seg == pat_cmp);
    }

    let pat_segs: Vec<&str> = pat_cmp.split('/').filter(|s| !s.is_empty()).collect();
    let rel_segs: Vec<&str> = rel_cmp.split('/').filter(|s| !s.is_empty()).collect();
    if glob_segments_match(&pat_segs, &rel_segs, true) {
        return true;
    }
    // Also match files inside a matched directory path (e.g. pattern "sub/data" matches "sub/data/a.db").
    glob_segments_match(&pat_segs, &rel_segs, false)
}

fn glob_segments_match(pat: &[&str], path: &[&str], exact: bool) -> bool {
    if pat.is_empty() {
        return if exact { path.is_empty() } else { !path.is_empty() };
    }
    if pat[0] == "**" {
        if glob_segments_match(&pat[1..], path, exact) {
            return true;
        }
        return !path.is_empty() && glob_segments_match(pat, &path[1..], exact);
    }
    if path.is_empty() {
        return false;
    }
    wildcard_match(pat[0], path[0]) && glob_segments_match(&pat[1..], &path[1..], exact)
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub(crate) fn short_sha(rev: &str) -> String {
    rev.chars().take(8).collect()
}

fn split_nul_strings(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect()
}

fn join_nul_strings(items: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for item in items {
        out.extend_from_slice(item.as_bytes());
        out.push(0);
    }
    out
}

fn ensure_success(args: &[&str], output: Output) -> Result<Output, SnapshotError> {
    if output.status.success() {
        return Ok(output);
    }
    Err(SnapshotError::Git {
        args: args.join(" "),
        code: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
    })
}
