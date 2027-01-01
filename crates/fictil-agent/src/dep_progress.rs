use crate::policy::is_reparse_or_symlink;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const MAX_DECLARED_READ_BYTES: u64 = 512 * 1024;
const MAX_TRACKED_PACKAGES: usize = 80;
const MAX_ACTIVE_ITEM_CHARS: usize = 140;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepItemState {
    Pending,
    Downloading,
    Installed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepItemProgress {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub state: DepItemState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepProgressSnapshot {
    pub manager: String,
    pub active_command: String,
    pub step_index: usize,
    pub total_steps: usize,
    pub declared_total: usize,
    pub resolved: u32,
    pub reused: u32,
    pub downloaded: u32,
    pub added: u32,
    pub done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_item: Option<String>,
    pub packages: Vec<DepItemProgress>,
}

pub struct DepProgressTracker {
    snapshot: DepProgressSnapshot,
    index_by_key: HashMap<String, usize>,
}

impl DepProgressTracker {
    pub fn for_step(
        cwd: &Path,
        step_index: usize,
        total_steps: usize,
        cmd: &str,
        args: &[String],
    ) -> Self {
        let manager = detect_manager(cmd).to_string();
        let active_command = if args.is_empty() {
            cmd.trim().to_string()
        } else {
            let preview: Vec<&str> = args.iter().take(4).map(String::as_str).collect();
            format!("{} {}", cmd.trim(), preview.join(" "))
        };

        let mut tracker = Self {
            snapshot: DepProgressSnapshot {
                manager: manager.clone(),
                active_command,
                step_index,
                total_steps,
                declared_total: 0,
                resolved: 0,
                reused: 0,
                downloaded: 0,
                added: 0,
                done: false,
                active_item: None,
                packages: Vec::new(),
            },
            index_by_key: HashMap::new(),
        };

        let declared = match manager.as_str() {
            "pnpm" | "npm" | "yarn" => read_package_json_deps(cwd),
            "uv" | "pip" | "python" => read_python_deps(cwd),
            _ => Vec::new(),
        };
        tracker.snapshot.declared_total = declared.len();
        for (name, version) in declared {
            tracker.upsert_package(name, version, DepItemState::Pending);
        }

        tracker
    }

    pub fn snapshot(&self) -> DepProgressSnapshot {
        self.snapshot.clone()
    }

    pub fn mark_done(&mut self) {
        self.snapshot.done = true;
        self.snapshot.active_item = None;
        for pkg in &mut self.snapshot.packages {
            if pkg.state != DepItemState::Installed {
                pkg.state = DepItemState::Installed;
            }
        }
        if self.snapshot.resolved > 0 && self.snapshot.added < self.snapshot.resolved {
            self.snapshot.added = self.snapshot.resolved;
        }
    }

    /// Parses a single cleaned stdout/stderr line from package managers and
    /// returns `true` when the progress snapshot changed meaningfully.
    pub fn ingest_line(&mut self, raw_line: &str) -> bool {
        let line = raw_line.trim();
        if line.is_empty() {
            return false;
        }

        let mut changed = false;

        // 1. pnpm live progress line:
        //    "Progress: resolved 412, reused 390, downloaded 22, added 150, done"
        if line.starts_with("Progress:") || line.contains("resolved ") && line.contains("reused ") {
            if let Some(n) = extract_metric_after(line, "resolved ") {
                self.snapshot.resolved = n;
            }
            if let Some(n) = extract_metric_after(line, "reused ") {
                self.snapshot.reused = n;
            }
            if let Some(n) = extract_metric_after(line, "downloaded ") {
                self.snapshot.downloaded = n;
            }
            if let Some(n) = extract_metric_after(line, "added ") {
                self.snapshot.added = n;
            }
            if line.ends_with(", done") || line.ends_with(" done") {
                self.snapshot.done = true;
            }
            self.set_active_item(line);
            return true;
        }

        // 2. pnpm total packages line: "Packages: +412"
        if let Some(rest) = line.strip_prefix("Packages:") {
            if let Some(plus_idx) = rest.find('+') {
                if let Some(n) = parse_leading_u32(&rest[plus_idx + 1..]) {
                    if n > self.snapshot.resolved {
                        self.snapshot.resolved = n;
                        changed = true;
                    }
                }
            }
        }

        // 3. uv summary lines:
        //    "Resolved 28 packages in 1.12s"
        //    "Prepared 12 packages in 4.30s"
        //    "Installed 28 packages in 420ms"
        if let Some(n) = extract_metric_after(line, "Resolved ") {
            if line.contains("package") && n != self.snapshot.resolved {
                self.snapshot.resolved = n;
                self.set_active_item(line);
                changed = true;
            }
        }
        if let Some(n) = extract_metric_after(line, "Prepared ") {
            if line.contains("package") && n != self.snapshot.downloaded {
                self.snapshot.downloaded = n;
                self.set_active_item(line);
                changed = true;
            }
        }
        if let Some(n) = extract_metric_after(line, "Installed ") {
            if line.contains("package") {
                self.snapshot.added = n;
                if self.snapshot.resolved < n {
                    self.snapshot.resolved = n;
                }
                self.set_active_item(line);
                changed = true;
            }
        }

        // 4. npm summary line: "added 312 packages in 18s"
        if let Some(n) = extract_metric_after(line, "added ") {
            if line.contains("package") {
                self.snapshot.added = n;
                if self.snapshot.resolved < n {
                    self.snapshot.resolved = n;
                }
                self.set_active_item(line);
                changed = true;
            }
        }

        // 5. pnpm 12 / uv / pip downloading or collecting a specific package:
        //    "Downloading gifwrap@0.10.1: 5.89 MB/5.89 MB, done"
        //    "Downloading @ffmpeg/core@0.12.10: 1.2 MB/3.4 MB"
        //    "Downloading customtkinter (296.1 KiB)"
        //    "Downloading numpy-2.1.3-cp312-win_amd64.whl (12.5 MB)"
        //    "Collecting flask>=3.0"
        if let Some(rest) = line
            .strip_prefix("Downloading ")
            .or_else(|| line.strip_prefix("Collecting "))
            .or_else(|| line.strip_prefix("Fetching "))
        {
            if let Some((pkg, ver)) = parse_package_from_activity(rest) {
                self.upsert_package(pkg, ver, DepItemState::Downloading);
                if line.starts_with("Downloading ") {
                    self.snapshot.downloaded = self.snapshot.downloaded.saturating_add(1);
                }
                self.set_active_item(line);
                return true;
            }
        }

        // 6. pnpm / uv installed package entries:
        //    pnpm: "+ react 19.0.0", "+ @sveltejs/kit 2.5.0"
        //    uv:   " + customtkinter==5.2.2" or "- customtkinter==5.2.2"
        if let Some((pkg, ver)) = parse_added_package_line(line) {
            self.upsert_package(pkg, ver, DepItemState::Installed);
            self.set_active_item(line);
            return true;
        }

        // 7. pip "Successfully installed pkg1-1.0 pkg2-2.0"
        if let Some(rest) = line.strip_prefix("Successfully installed ") {
            for token in rest.split_whitespace() {
                if let Some((name, ver)) = split_pip_installed_token(token) {
                    self.upsert_package(name, Some(ver), DepItemState::Installed);
                }
            }
            self.snapshot.done = true;
            self.set_active_item(line);
            return true;
        }

        // 8. Notable lifecycle activity lines (Building / Running / Lockfile)
        if line.starts_with("Building ")
            || line.starts_with("Resolving ")
            || line.starts_with("Lockfile ")
            || line.starts_with("Creating ")
            || line.starts_with("Audited ")
            || line.starts_with("Already up to date")
            || line.starts_with("Done in ")
        {
            self.set_active_item(line);
            if line.starts_with("Already up to date") || line.starts_with("Done in ") {
                self.snapshot.done = true;
            }
            return true;
        }

        changed
    }

    fn set_active_item(&mut self, text: &str) {
        let truncated: String = text.trim().chars().take(MAX_ACTIVE_ITEM_CHARS).collect();
        if !truncated.is_empty() {
            self.snapshot.active_item = Some(truncated);
        }
    }

    fn upsert_package(&mut self, name: String, version: Option<String>, state: DepItemState) {
        let key = normalize_pkg_key(&name);
        if key.is_empty() {
            return;
        }
        if let Some(&idx) = self.index_by_key.get(&key) {
            if let Some(existing) = self.snapshot.packages.get_mut(idx) {
                if version.is_some() {
                    existing.version = version;
                }
                if state_rank(state) >= state_rank(existing.state) {
                    existing.state = state;
                }
            }
            return;
        }
        if self.snapshot.packages.len() >= MAX_TRACKED_PACKAGES {
            return;
        }
        let idx = self.snapshot.packages.len();
        self.snapshot.packages.push(DepItemProgress {
            name,
            version,
            state,
        });
        self.index_by_key.insert(key, idx);
    }
}

fn state_rank(state: DepItemState) -> u8 {
    match state {
        DepItemState::Pending => 0,
        DepItemState::Downloading => 1,
        DepItemState::Installed => 2,
    }
}

fn normalize_pkg_key(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace('_', "-")
}

fn detect_manager(cmd: &str) -> &'static str {
    let stem = Path::new(cmd.trim())
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd)
        .to_ascii_lowercase();
    match stem.as_str() {
        "pnpm" => "pnpm",
        "npm" => "npm",
        "yarn" => "yarn",
        "uv" => "uv",
        "pip" | "pip3" => "pip",
        "python" | "python3" => "python",
        _ => "setup",
    }
}

fn parse_leading_u32(s: &str) -> Option<u32> {
    let digits: String = s
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u32>().ok()
    }
}

fn extract_metric_after(line: &str, marker: &str) -> Option<u32> {
    let pos = line.find(marker)?;
    parse_leading_u32(&line[pos + marker.len()..])
}

fn parse_package_from_activity(rest: &str) -> Option<(String, Option<String>)> {
    let first = rest.split_whitespace().next()?.trim();
    if first.is_empty() || first.starts_with("http://") || first.starts_with("https://") {
        return None;
    }
    let trimmed = first.trim_end_matches(':');
    // pnpm 12 tarball progress: "gifwrap@0.10.1:" or "@ffmpeg/core@0.12.10:"
    if let Some(at_idx) = trimmed.rfind('@') {
        if at_idx > 0 {
            let name = &trimmed[..at_idx];
            let ver = trimmed[at_idx + 1..].trim();
            if is_plausible_pkg_name(name) && !ver.is_empty() {
                return Some((name.to_string(), Some(ver.to_string())));
            }
        }
    }
    let clean = trimmed
        .split(['>', '<', '=', '~', '!', ';', '[', '('])
        .next()
        .unwrap_or_default()
        .trim();
    // Strip wheel/tarball filename suffixes (e.g. "numpy-2.1.3-cp312.whl" -> "numpy")
    let clean = if clean.ends_with(".whl")
        || clean.ends_with(".tar.gz")
        || clean.ends_with(".zip")
    {
        clean.split('-').next().unwrap_or(clean)
    } else {
        clean
    };
    if is_plausible_pkg_name(clean) {
        Some((clean.to_string(), None))
    } else {
        None
    }
}

fn parse_added_package_line(line: &str) -> Option<(String, Option<String>)> {
    let rest = line.strip_prefix("+ ")?;
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return None;
    }
    // uv format: "+ customtkinter==5.2.2"
    if let Some((name, ver)) = trimmed.split_once("==") {
        let pkg = name.trim();
        let ver_clean = ver.split_whitespace().next().map(str::to_string);
        if is_plausible_pkg_name(pkg) {
            return Some((pkg.to_string(), ver_clean));
        }
        return None;
    }
    // pnpm format: "+ react 19.0.0" or "+ @sveltejs/kit 2.5.0 (2.5.1 is available)"
    let mut parts = trimmed.split_whitespace();
    let pkg = parts.next()?;
    let ver = parts.next();
    if !is_plausible_pkg_name(pkg) {
        return None;
    }
    let valid_ver = ver
        .filter(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit() || c == 'v'))
        .map(str::to_string);
    if valid_ver.is_some() {
        Some((pkg.to_string(), valid_ver))
    } else {
        None
    }
}

fn split_pip_installed_token(token: &str) -> Option<(String, String)> {
    let idx = token.rfind('-')?;
    let name = &token[..idx];
    let ver = &token[idx + 1..];
    if is_plausible_pkg_name(name) && ver.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        Some((name.to_string(), ver.to_string()))
    } else {
        None
    }
}

fn is_plausible_pkg_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 96 {
        return false;
    }
    let first = name.as_bytes()[0];
    if !(first.is_ascii_alphanumeric() || first == b'@') {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'/' | b'-' | b'_' | b'.'))
}

fn read_safe_text_capped(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_DECLARED_READ_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    String::from_utf8(buf)
        .ok()
        .map(|s| s.trim_start_matches('\u{feff}').to_string())
}

fn read_package_json_deps(cwd: &Path) -> Vec<(String, Option<String>)> {
    let Some(raw) = read_safe_text_capped(&cwd.join("package.json")) else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for section in ["dependencies", "devDependencies"] {
        if let Some(obj) = json.get(section).and_then(Value::as_object) {
            for (k, v) in obj {
                let ver = v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                out.push((k.clone(), ver));
            }
        }
    }
    out
}

fn read_python_deps(cwd: &Path) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    if let Some(raw) = read_safe_text_capped(&cwd.join("requirements.txt")) {
        for line in raw.lines() {
            let clean = line.split('#').next().unwrap_or_default().trim();
            if clean.is_empty() || clean.starts_with('-') {
                continue;
            }
            if let Some((name, ver)) = parse_python_req_spec(clean) {
                out.push((name, ver));
            }
        }
    }
    if out.is_empty() {
        if let Some(raw) = read_safe_text_capped(&cwd.join("pyproject.toml")) {
            let mut in_deps = false;
            for line in raw.lines() {
                let clean = line.split('#').next().unwrap_or_default().trim();
                if clean.starts_with('[') && !clean.starts_with("[\"") && !clean.starts_with("['") {
                    in_deps = clean.to_ascii_lowercase().contains("dependencies");
                    continue;
                }
                if clean.to_ascii_lowercase().starts_with("dependencies") && clean.contains('[') {
                    in_deps = true;
                }
                if in_deps {
                    for part in clean.split(['"', '\'']) {
                        let candidate = part.trim();
                        if let Some((name, ver)) = parse_python_req_spec(candidate) {
                            out.push((name, ver));
                        }
                    }
                    if clean.contains(']') && !clean.contains('[') {
                        in_deps = false;
                    }
                }
            }
        }
    }
    out
}

fn parse_python_req_spec(spec: &str) -> Option<(String, Option<String>)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed.contains(' ') && !trimmed.contains(['>', '<', '=', '~', '!']) {
        return None;
    }
    let sep_idx = trimmed.find(['>', '<', '=', '~', '!', ';', '[']);
    let (raw_name, raw_ver) = match sep_idx {
        Some(idx) => (&trimmed[..idx], Some(trimmed[idx..].trim())),
        None => (trimmed, None),
    };
    let name = raw_name.trim();
    if !is_plausible_pkg_name(name)
        || name.starts_with('@')
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "dependencies" | "optional-dependencies" | "requires-python"
        )
    {
        return None;
    }
    let ver = raw_ver
        .map(|s| s.split(';').next().unwrap_or(s).trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((name.to_string(), ver))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_seeds_package_json_and_parses_pnpm_progress_lines() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path().join("package.json"),
            r#"{"dependencies":{"react":"^19.0.0","mermaid":"^11.4.0"},"devDependencies":{"vite":"^6.0.0"}}"#,
        )
        .unwrap();

        let mut tracker = DepProgressTracker::for_step(
            tmp.path(),
            0,
            1,
            "pnpm",
            &["install".into()],
        );
        let init = tracker.snapshot();
        assert_eq!(init.manager, "pnpm");
        assert_eq!(init.declared_total, 3);
        assert_eq!(init.packages.len(), 3);
        assert!(init.packages.iter().all(|p| p.state == DepItemState::Pending));

        assert!(tracker.ingest_line(
            "Progress: resolved 245, reused 180, downloaded 65, added 40"
        ));
        assert!(tracker.ingest_line(
            "Downloading gifwrap@0.10.1: 5.89 MB/5.89 MB, done"
        ));
        assert!(tracker.ingest_line(
            "Downloading @ffmpeg/core@0.12.10: 1.2 MB/3.4 MB"
        ));
        assert!(tracker.ingest_line("+ react 19.0.0"));
        assert!(tracker.ingest_line("+ @sveltejs/kit 2.5.0"));

        let mid = tracker.snapshot();
        assert_eq!(mid.resolved, 245);
        assert_eq!(mid.reused, 180);
        assert_eq!(mid.downloaded, 67);
        assert_eq!(mid.added, 40);
        assert!(!mid.done);
        let gifwrap = mid.packages.iter().find(|p| p.name == "gifwrap").unwrap();
        assert_eq!(gifwrap.state, DepItemState::Downloading);
        assert_eq!(gifwrap.version.as_deref(), Some("0.10.1"));
        let ffmpeg = mid.packages.iter().find(|p| p.name == "@ffmpeg/core").unwrap();
        assert_eq!(ffmpeg.state, DepItemState::Downloading);
        assert_eq!(ffmpeg.version.as_deref(), Some("0.12.10"));
        let react = mid.packages.iter().find(|p| p.name == "react").unwrap();
        assert_eq!(react.state, DepItemState::Installed);
        assert_eq!(react.version.as_deref(), Some("19.0.0"));
        assert!(mid.packages.iter().any(|p| p.name == "@sveltejs/kit"));

        tracker.mark_done();
        let done = tracker.snapshot();
        assert!(done.done);
        assert!(done.packages.iter().all(|p| p.state == DepItemState::Installed));
    }

    #[test]
    fn tracker_seeds_requirements_and_parses_uv_progress_lines() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path().join("requirements.txt"),
            "# gui\ncustomtkinter>=5.2.0\npillow==11.0.0\n",
        )
        .unwrap();

        let mut tracker = DepProgressTracker::for_step(
            tmp.path(),
            0,
            1,
            "uv",
            &["pip".into(), "install".into(), "-r".into(), "requirements.txt".into()],
        );
        assert_eq!(tracker.snapshot().declared_total, 2);

        tracker.ingest_line("Resolved 5 packages in 0.8s");
        tracker.ingest_line("Downloading customtkinter (296.1 KiB)");
        let downloading = tracker.snapshot();
        assert_eq!(downloading.resolved, 5);
        assert_eq!(
            downloading
                .packages
                .iter()
                .find(|p| p.name == "customtkinter")
                .unwrap()
                .state,
            DepItemState::Downloading
        );

        tracker.ingest_line("Installed 5 packages in 120ms");
        tracker.ingest_line("+ customtkinter==5.2.2");
        let after = tracker.snapshot();
        assert_eq!(after.added, 5);
        let ctk = after
            .packages
            .iter()
            .find(|p| p.name == "customtkinter")
            .unwrap();
        assert_eq!(ctk.state, DepItemState::Installed);
        assert_eq!(ctk.version.as_deref(), Some("5.2.2"));
    }
}
