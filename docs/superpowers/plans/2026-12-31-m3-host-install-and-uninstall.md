# AppKiln M3: 宿主托管式安装、快捷方式直启与零残留卸载 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver AppKiln's M3 end-to-end "Host-Managed Install, Double-Click Direct Launch & Zero-Residue Uninstall" lifecycle: a new `crates/kiln-host` crate implementing safe icon extraction/generation (`.kiln/icon.ico`), Win32 COM `IShellLinkW` + `IPropertyStore` (`PKEY_AppUserModel_ID`) Desktop/Start Menu `.lnk` creation & removal, and Disk Saver storage inspection/pruning (`pnpm store prune`, `uv cache prune`, safe temp cleanup); real `--app <id>` and `--studio` dispatch in `appkiln-launcher.exe` with single-instance window focus and zero console flash; daemon `install_app` / `update_app_shortcuts` / `uninstall_app` / `get_storage_usage` / `run_disk_saver` RPCs in `appkilnd`; Studio Tauri command bridges; and bilingual Install, Shortcut Management, Zero-Residue Uninstall, and Disk Saver UI in `apps/web-ui`.

**Architecture:** `crates/kiln-host` owns all Windows host-integration primitives (icon pipeline using `ico` + `png`, COM STA `.lnk` management with `PKEY_AppUserModel_ID = "AppKiln.App.<appId>"`, and symlink-safe Disk Saver inspection/pruning) with injectable directory roots so every automated test runs inside temp folders without touching the host's real Desktop or Start Menu. `appkilnd` orchestrates the `Draft -> Installed -> Uninstalling` state machine (validating static builds before installing, locking Shadow Git `v1` milestone via idempotent `ensure_milestone_tag`, passing `.kiln/icon.ico` to `appkiln-runner`, and focusing already-running WebView2/Native GUI windows on re-launch), while `appkiln-launcher.exe` (GUI subsystem) silently connects/spawns `appkilnd` and launches or focuses the target app without ever opening Studio.

**Tech Stack:** Rust (`x86_64-pc-windows-msvc`, Tokio, `windows` 0.58 Win32 COM Shell/PropertySystem, `ico` 0.6, `png` 0.18, Rusqlite), Tauri v2, React 19 + TypeScript + Vite + Tailwind CSS v4 + `i18next`, pnpm 12, Windows 10 1903+ / Windows 11 Home Edition.

**Spec:** `docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md`

## Global Constraints

- Target OS: Windows 10 1903+ / Windows 11 x64, full Windows Home Edition compatibility, zero administrator privileges required (per-user Desktop and Start Menu `%APPDATA%\Microsoft\Windows\Start Menu\Programs\AppKiln\` only; never `ProgramData` / `HKLM`).
- Zero kernel drivers, zero DLL injection, zero global API hooks.
- License: `Apache-2.0`; UI i18n in `apps/web-ui/src/i18n/locales/{zh-CN,en}.json` must maintain strict key parity.
- Strip optional leading UTF-8 BOM (`\u{feff}`) whenever reading external or user JSON files (`kiln.manifest.json`, `settings.json`, `bootstrap.json`, etc.).
- Git commits (main agent and all subagents) MUST follow Conventional Commits + Chinese subject per `AGENTS.md`: `<type>(<scope>): <中文简明描述>` (technical nouns/identifiers may remain English).
- Taskbar single-icon consistency: every `.lnk` created by `kiln-host` MUST embed `PKEY_AppUserModel_ID` equal to `kiln_window::app_aumid(app_id)` (`"AppKiln.App.<appId>"`) matching `appkiln-runner.exe`'s `SetCurrentProcessExplicitAppUserModelID`, and point directly to `appkiln-launcher.exe` with arguments `--app <app_id>`.
- `appkiln-launcher.exe` uses `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` (zero console flash) and launches/focuses the target app directly via `appkilnd` WITHOUT opening `appkiln-studio.exe`; `appkilnd` exits cleanly after idle timeout (`idle_exit_secs`, default 10s) when all apps and Studio close.
- Never run synchronous blocking Win32 COM (`IShellLinkW`, `IPersistFile`, `IPropertyStore`), filesystem traversal (`inspect_storage_usage`), or git/build/prune commands on Tokio async worker threads — isolate them on `spawn_blocking` or dedicated STA threads (`CoInitializeEx(COINIT_APARTMENTTHREADED)` + RAII `CoUninitialize`).
- Zero-residue uninstall MUST terminate the Job Object process tree + runner/overlay, cancel active onboarding/Companion tasks, delete Desktop & Start Menu `.lnk` files (strictly validated inside allowed shortcut directories and never following symlinks), revoke local BYOK proxy tokens, recursively delete `<KilnRoot>/sandboxes/<app_id>/` (atomically destroying `.kiln/secrets.dpapi`, `userdata/`, `webview2/`, `workspace/`, `.kiln/history.git/`), and delete the `registry.db` record.
- Never pollute real Desktop or Start Menu directories during automated tests: all shortcut unit/integration tests MUST pass explicit temporary `ShortcutRoots` overrides.

## Review Focus

1. **Shortcut path injection, Windows reserved device names & arbitrary `.lnk` deletion on uninstall** (pinned in Task 1 & Task 3): An app named `CON`, `NUL.`, `../../../Evil`, `Foo:Bar*Baz?`, or a tampered `registry.db` `shortcut_paths_json` containing `C:\Users\me\important.txt` or a symlink `.lnk` pointing outside Desktop/Start Menu -> `sanitize_shortcut_stem` must neutralize invalid/reserved filenames cleanly without overwriting another app's shortcut, and `remove_shortcuts` MUST refuse non-`.lnk` files, symlinks/reparse points, and any path outside the allowed Desktop / Start Menu `AppKiln` directories.
2. **COM STA `PKEY_AppUserModel_ID` round-trip & taskbar identity parity** (pinned in Task 1): Creating a `.lnk` via `IShellLinkW` + `IPropertyStore` must persist `PKEY_AppUserModel_ID` (`{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5`) equal to `kiln_window::app_aumid(app_id)` (exact case-normalized `"AppKiln.App.<appId>"`), exact `appkiln-launcher.exe` target path, `--app <app_id>` arguments, and `.kiln/icon.ico` location, verified by COM readback (`read_shortcut_info`) — never silently skipped on `PROPVARIANT` init/clear failure.
3. **Symlink / NTFS junction escape during icon extraction, storage inspection & Disk Saver temp cleanup** (pinned in Task 1 & Task 3): A workspace containing a symlink/junction `public/favicon.ico -> C:\Windows\...` or `<sandbox>/temp/link -> C:\external` must be rejected/skipped during `ensure_app_icon`, `inspect_storage_usage`, and `prune_disk_saver`; additionally `prune_disk_saver` MUST skip `sandboxes/<id>/temp/` for every currently running app and never delete `userdata/` or `workspace/` files.
4. **Install failure atomicity & `v1` milestone idempotency** (pinned in Task 1 & Task 3): If a web app's static production build (`manifest.build`) fails during `install_app`, `appkilnd` MUST leave `registry.db` in `AppState::Draft`, create ZERO `.lnk` shortcuts, and return the redacted build error; re-installing or updating shortcuts on an already-`Installed` app when Shadow Git tag `v1` already exists MUST preserve the original `v1` tag without failing or moving it to a later commit.
5. **Launcher `--app <id>` single-instance focus, crash-safe `Uninstalling` recovery & idle-exit** (pinned in Task 2 & Task 3): Double-clicking a shortcut (`appkiln-launcher --app <id>`) when `appkilnd` is cold starts `appkilnd` silently without opening Studio and launches the app window; invoking `appkiln-launcher --app <id>` a second time while the app is already running focuses the existing WebView2 or Native GUI window instead of spawning a second instance; and after closing the launched app window, `appkilnd` exits cleanly once `idle_exit_secs` elapses.

---

## File Map

```text
AppKiln/
├── Cargo.toml                                     # Add crates/kiln-host to workspace members
├── crates/
│   ├── kiln-snapshot/
│   │   ├── src/
│   │   │   ├── lib.rs                             # + SnapshotEngine::ensure_milestone_tag(&self, tag: &str) -> Result<bool, SnapshotError>
│   │   │   └── git.rs                             # Implement idempotent tag check (`rev-parse --verify refs/tags/<tag>`)
│   │   └── tests/snapshot_safety.rs               # + Test ensure_milestone_tag preserves existing v1 tag
│   └── kiln-host/
│       ├── Cargo.toml                             # kiln-core, kiln-sandbox, kiln-window, ico 0.6, png 0.18, windows 0.58 Shell/COM/PropertySystem
│       ├── src/
│       │   ├── lib.rs                             # Public exports & HostError
│       │   ├── icon.rs                            # ensure_app_icon (extract .ico / convert .png / procedural terracotta monogram .ico)
│       │   ├── shortcut.rs                        # ShortcutRoots, ShortcutSpec, ShortcutMetadata, sanitize_shortcut_stem, create_app_shortcuts, read_shortcut_info, remove_shortcuts
│       │   └── disk_saver.rs                      # StorageBreakdown, AppStorageEntry, DiskSaverReport, inspect_storage_usage, prune_disk_saver
│       └── tests/
│           └── host_primitives.rs                 # Real COM .lnk round-trip, filename sanitization, symlink guards, icon extract/generate, Disk Saver tests
├── apps/
│   ├── appkiln-launcher/
│   │   ├── Cargo.toml                             # + kiln-core (validate_app_id), Win32 UI dialog/window features
│   │   ├── src/main.rs                            # Implement --app <id> (launch_app + focus), --studio (focus/spawn studio), --ping-only, --no-ui
│   │   └── tests/launcher_dispatch.rs             # Integration tests: --app launches & focuses via daemon, --ping-only M0 compat, invalid args
│   ├── appkilnd/
│   │   ├── Cargo.toml                             # + kiln-host
│   │   ├── src/
│   │   │   ├── main.rs                            # + optional --shortcut-desktop-dir / --shortcut-start-menu-dir test flags
│   │   │   ├── window_hub.rs                      # + focus_window(&self, app_id) calling runner focus_window RPC
│   │   │   ├── app_runner.rs                      # Focus already-running WebView2 runner on launch_app; pass .kiln/icon.ico to web runner; switch_running_to_static_dir helper
│   │   │   └── daemon.rs                          # Wire install_app, update_app_shortcuts, uninstall_app (unified with delete_app), get_storage_usage, run_disk_saver + in_flight_host_ops guard
│   │   └── tests/
│   │       └── m3_host_lifecycle.rs               # Daemon E2E tests: install_app (static build gate + v1 tag + icon + .lnk), update shortcuts, zero-residue uninstall, Disk Saver, launcher --app
│   ├── appkiln-studio/
│   │   └── src/
│   │       ├── main.rs                            # Register 5 M3 Tauri commands
│   │       └── commands.rs                        # Bridges: install_app, update_app_shortcuts, uninstall_app, get_storage_usage, run_disk_saver
│   └── web-ui/
│       └── src/
│           ├── lib/kilnApi.ts                     # Typed M3 interfaces, formatBytes helper & 5 Tauri invoke wrappers
│           ├── components/
│           │   ├── InstallAppModal.tsx            # Native <dialog> install & shortcut-management modal (Desktop / Start Menu toggles, build validation progress)
│           │   ├── UninstallAppDialog.tsx         # Native <dialog> zero-residue uninstall confirmation showing affected items & reclaimed bytes feedback
│           │   └── DiskSaverPanel.tsx             # Storage breakdown bar/list + one-click Disk Saver prune with reclaimed summary
│           ├── pages/StudioDashboard.tsx          # Wire Install / Shortcuts / Uninstall CTAs on app cards, Installed/v1 badges, per-app size & DiskSaverPanel
│           ├── i18n/locales/{zh-CN,en}.json       # Full M3 bilingual copy (strict key parity)
│           └── __tests__/host_install.test.ts     # Unit tests for formatBytes, shortcut display helpers, uninstall summary & i18n parity
```

---

### Task 1: `crates/kiln-host` (Icon Pipeline, Win32 COM `.lnk` Shortcuts & Disk Saver) + `kiln-snapshot::ensure_milestone_tag`

**Files:**
- Modify: `Cargo.toml`
- Modify: `crates/kiln-snapshot/src/{lib.rs,git.rs}`
- Modify: `crates/kiln-snapshot/tests/snapshot_safety.rs`
- Create: `crates/kiln-host/Cargo.toml`
- Create: `crates/kiln-host/src/{lib.rs,icon.rs,shortcut.rs,disk_saver.rs}`
- Create: `crates/kiln-host/tests/host_primitives.rs`

**Interfaces:**
- Consumes: `kiln_core::{KilnRoot, Settings, validate_app_id}`, `kiln_window::app_aumid`, `kiln_sandbox::{RuntimeKind, RuntimeManager}`, `serde`, `serde_json`, `thiserror`, `ico` 0.6, `png` 0.18, `windows` 0.58 (`Win32_Foundation`, `Win32_Storage_EnhancedStorage`, `Win32_System_Com`, `Win32_System_Com_StructuredStorage`, `Win32_System_Variant`, `Win32_UI_Shell`, `Win32_UI_Shell_PropertiesSystem`).
- Produces:
  - `kiln_snapshot::SnapshotEngine::ensure_milestone_tag(&self, tag: &str) -> Result<bool, SnapshotError>` (returns `Ok(true)` if tag created at `HEAD`, `Ok(false)` if tag already existed without moving it).
  - `kiln_host::HostError`
  - `#[derive(Serialize, Deserialize)] #[serde(rename_all = "snake_case")] pub enum IconSource { ExtractedIco, ConvertedPng, GeneratedFallback }` (serializes as `"extracted_ico"`, `"converted_png"`, `"generated_fallback"`)
  - `kiln_host::AppIconResult { pub icon_path: PathBuf, pub source: IconSource }`
  - `kiln_host::ensure_app_icon(sandbox_dir: &Path, app_id: &str, app_name: &str, custom_icon_rel: Option<&str>) -> Result<AppIconResult, HostError>`
  - `kiln_host::ShortcutRoots { pub desktop_dir: Option<PathBuf>, pub start_menu_app_dir: Option<PathBuf> }` with `ShortcutRoots::system_default() -> Result<Self, HostError>` (resolving `FOLDERID_Desktop` and `<FOLDERID_Programs>\AppKiln`)
  - `kiln_host::ShortcutOptions { pub create_desktop: bool, pub create_start_menu: bool }`
  - `kiln_host::ShortcutRequest { pub app_id: String, pub app_name: String, pub launcher_exe: PathBuf, pub icon_path: PathBuf, pub options: ShortcutOptions }`
  - `kiln_host::ShortcutMetadata { pub target_path: PathBuf, pub arguments: String, pub working_dir: PathBuf, pub icon_path: PathBuf, pub description: String, pub aumid: Option<String> }`
  - `kiln_host::sanitize_shortcut_stem(app_name: &str, app_id: &str) -> String`
  - `kiln_host::create_app_shortcuts(req: &ShortcutRequest, roots: &ShortcutRoots) -> Result<Vec<PathBuf>, HostError>`
  - `kiln_host::read_shortcut_info(lnk_path: &Path) -> Result<ShortcutMetadata, HostError>`
  - `kiln_host::remove_shortcuts(paths: &[PathBuf], roots: &ShortcutRoots) -> Result<Vec<PathBuf>, HostError>`
  - `#[derive(Serialize, Deserialize)] pub struct AppStorageEntry { pub app_id: String, pub total_bytes: u64, pub temp_bytes: u64 }` (JSON `snake_case`)
  - `#[derive(Serialize, Deserialize)] pub struct StorageBreakdown { pub total_bytes: u64, pub pnpm_store_bytes: u64, pub uv_cache_bytes: u64, pub uv_python_bytes: u64, pub runtimes_bytes: u64, pub sandboxes_total_bytes: u64, pub temp_bytes: u64, pub per_app_bytes: Vec<AppStorageEntry> }` (JSON `snake_case`)
  - `#[derive(Serialize, Deserialize)] pub struct DiskSaverReport { pub reclaimed_bytes: u64, pub before_bytes: u64, pub after_bytes: u64, pub pnpm_pruned: bool, pub uv_pruned: bool, pub temp_cleaned_bytes: u64, pub warnings: Vec<String> }` (JSON `snake_case`)
  - `kiln_host::inspect_storage_usage(root: &KilnRoot) -> Result<StorageBreakdown, HostError>`
  - `kiln_host::prune_disk_saver(root: &KilnRoot, runtimes: &RuntimeManager, settings: &Settings, running_app_ids: &[String]) -> Result<DiskSaverReport, HostError>`

- [ ] **Step 1: Add `crates/kiln-host` to workspace `Cargo.toml` and write failing tests in `crates/kiln-snapshot/tests/snapshot_safety.rs` and `crates/kiln-host/tests/host_primitives.rs`**

In `crates/kiln-snapshot/tests/snapshot_safety.rs`, add `ensure_milestone_tag_is_idempotent_and_preserves_original_v1`:
- Commit v1 -> `ensure_milestone_tag("v1")` returns `Ok(true)`.
- Edit file & commit v2 -> `ensure_milestone_tag("v1")` returns `Ok(false)`, and `list_snapshots()` shows tag `"v1"` still points to v1's SHA (NOT v2!).

In `crates/kiln-host/tests/host_primitives.rs`, pin Review Focus #1, #2, and #3:
- `shortcut_filename_sanitizes_reserved_devices_and_illegal_windows_chars`: asserts `sanitize_shortcut_stem("CON", "a1b2c3d4")` -> `"CON-a1b2c3d4"` (or safe non-reserved stem), `sanitize_shortcut_stem("NUL.", "a1b2c3d4")` is non-reserved, `sanitize_shortcut_stem("../../../Evil:App*?\"", "a1b2c3d4")` has zero path separators or illegal chars, and blank names fall back to `app_id`.
- `com_shortcut_roundtrip_writes_exact_target_args_icon_and_aumid`: creates Desktop & Start Menu `.lnk` files inside a `tempfile::tempdir()` `ShortcutRoots`, reads both back via `read_shortcut_info`, asserts `target_path` matches `launcher_exe`, `arguments == "--app demo01"`, `icon_path` matches `.kiln/icon.ico`, and `aumid.as_deref() == Some("AppKiln.App.demo01")`.
- `remove_shortcuts_rejects_paths_outside_allowed_roots_non_lnk_and_symlinks`: passes an external `.txt`, an external `.lnk`, and a symlink `.lnk` inside temp Desktop pointing outside -> asserts none of the external targets are deleted, while valid `.lnk` inside temp Desktop/Start Menu IS deleted and empty `AppKiln` Start Menu dir is pruned.
- `icon_pipeline_extracts_ico_converts_png_generates_fallback_and_blocks_symlink_escape`: verifies (a) valid workspace `public/favicon.ico` -> `IconSource::ExtractedIco`, (b) valid workspace `icon.png` -> `IconSource::ConvertedPng` decodable by `ico::IconDir::read` with >= 2 sizes, (c) empty workspace -> `IconSource::GeneratedFallback` decodable by `ico::IconDir::read` (16/32/48/256px), and (d) NTFS junction/symlink `public/favicon.ico` pointing outside workspace is skipped/rejected.
- `storage_inspection_and_disk_saver_skip_running_app_temp_and_ntfs_junctions`: populates `<KilnRoot>/temp/old.tmp`, running app `sandboxes/runapp/temp/keep.tmp`, stopped app `sandboxes/stopapp/temp/clean.tmp`, `sandboxes/stopapp/userdata/stay.txt`, and an NTFS junction (`mklink /J`) inside `temp/ext_link` -> asserts `inspect_storage_usage` reports accurate sizes without counting junction target, and `prune_disk_saver(..., &["runapp".into()])` cleans `old.tmp` and `clean.tmp` while preserving `keep.tmp`, `stay.txt`, and external junction target files!

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kiln-snapshot --test snapshot_safety; cargo test -p kiln-host --test host_primitives`
Expected: FAIL because `ensure_milestone_tag` and `kiln-host` are not implemented yet.

- [ ] **Step 3: Implement `ensure_milestone_tag` in `kiln-snapshot` and `icon.rs`, `shortcut.rs`, `disk_saver.rs`, `lib.rs` in `crates/kiln-host`**

Key implementation details pinned by spec:
- `crates/kiln-host/src/shortcut.rs`:
  - Isolate COM calls inside a dedicated helper initializing COM STA (`CoInitializeEx(None, COINIT_APARTMENTTHREADED)`) with RAII `CoUninitialize` guard (handling `RPC_E_CHANGED_MODE` gracefully without calling `CoUninitialize` when already initialized in another mode!).
  - Use `PKEY_AppUserModel_ID` from `windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID` (or exact `PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 }`) and `PROPVARIANT::from(aumid.as_str())` (`windows::Win32::System::Com::StructuredStorage` / `windows::core::PROPVARIANT`) -> `IPropertyStore::SetValue` -> `Commit` before `IPersistFile::Save`.
  - If `<dir>/<stem>.lnk` already exists and `read_shortcut_info` shows its arguments belong to a DIFFERENT `--app <other_id>`, suffix the new shortcut as `<stem> (<app_id>).lnk` so two apps with the same display name never clobber each other's shortcut!
- `crates/kiln-host/src/icon.rs`:
  - Validate every candidate file inside `workspace/` using `symlink_metadata` + `FILE_ATTRIBUTE_REPARSE_POINT` check + canonical prefix check + `<= 4 MiB` size cap.
  - Procedural fallback draws a crisp 256×256 warm terracotta rounded-square icon (`#B84A27` / deterministic hue variation from `app_id` hash) with a clean centered kiln-arch emblem and downscales cleanly to 48/32/16px into a multi-frame `.ico`.
- `crates/kiln-host/src/disk_saver.rs`:
  - Skip symlinks & Windows NTFS junctions (`FILE_ATTRIBUTE_REPARSE_POINT`) in both size walking and temp cleanup.
  - Run `pnpm.exe store prune` / `uv.exe cache prune` with `CREATE_NO_WINDOW`, redirected `PNPM_STORE_DIR` / `UV_CACHE_DIR`, and a 120s timeout; capture stderr on non-zero exit as a warning (never failing the whole Disk Saver run if one cache tool warns).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p kiln-snapshot; cargo test -p kiln-host; cargo check --workspace`
Expected: PASS (all unit + real COM shortcut + icon + Disk Saver tests pass, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/kiln-snapshot/ crates/kiln-host/
git commit -m "feat(host): 新增 kiln-host 实现图标提取生成、COM 快捷方式管理与 Disk Saver 清理"
```

---

### Task 2: `appkiln-launcher` Direct `--app <id>` / `--studio` Launch + `appkilnd` Single-Instance Focus & `.kiln/icon.ico` Runner Wiring

**Files:**
- Modify: `apps/appkiln-launcher/Cargo.toml`
- Modify: `apps/appkiln-launcher/src/main.rs`
- Create: `apps/appkiln-launcher/tests/launcher_dispatch.rs`
- Modify: `apps/appkilnd/src/window_hub.rs`
- Modify: `apps/appkilnd/src/app_runner.rs`

**Interfaces:**
- Consumes: `kiln_core::validate_app_id`, `kiln_ipc::{default_pipe_name, IpcClient, IpcError}`, `appkilnd` `launch_app({ app_id, open_window: true })` & `ping`, `appkiln-runner` `focus_window` control RPC & `--icon <path>` CLI arg.
- Produces:
  - `apps/appkiln-launcher`:
    - CLI: `appkiln-launcher [--app <id> | --studio | --ping-only] [--pipe <name>] [--daemon-bin <path>] [--kiln-root <dir>] [--idle-secs <n>] [--no-ui]`
    - `--app <id>`: validates & lowercases `<id>`, connects or silently spawns `appkilnd.exe` (`CREATE_NO_WINDOW`, NEVER spawns Studio), invokes `launch_app({ "app_id": id, "open_window": true })` with a 60s timeout, and exits `0` on success (on error shows friendly native `MessageBoxW` unless `--no-ui` is passed, and exits `1`).
    - `--studio`: locates visible `appkiln-studio.exe` window (by process name/exe path) and restores/focuses it (`ShowWindowAsync(SW_RESTORE)` + `SetForegroundWindow`), or spawns sibling `appkiln-studio.exe` detached.
    - `--ping-only` (default when no mode given): keeps exact M0 behavior (`ping` only) so M0 `daemon_lifecycle.rs` tests remain 100% green.
  - `apps/appkilnd/src/window_hub.rs`:
    - `WindowHub::focus_window(&self, app_id: &str) -> Result<bool, String>` calling runner control pipe `focus_window` (falling back to `SetForegroundWindow` on stored `hwnd` if needed).
  - `apps/appkilnd/src/app_runner.rs`:
    - In `launch_app` when a `Web` app is ALREADY running (`StaticDist` or `DevServer`) with `open_window == true` and `runner_pid.is_some()`: invokes `window_hub.focus_window(app_id)` so re-launching / double-clicking the `.lnk` brings the existing window to foreground!
    - In `spawn_runner_window`: checks `<sandbox>/.kiln/icon.ico` with `is_safe_file_within` and passes `--icon <path>` to `appkiln-runner.exe --mode web` when present!

- [ ] **Step 1: Write failing integration tests in `apps/appkiln-launcher/tests/launcher_dispatch.rs`**

Pin Review Focus #5:
- `launcher_app_mode_spawns_daemon_silently_dispatches_launch_app_and_never_spawns_studio`:
  - Starts a mock `kiln_ipc::IpcServer` on a unique test pipe recording incoming RPCs; runs `appkiln-launcher.exe --app Demo01 --pipe <pipe> --no-ui` -> verifies exit code `0` and mock server received `method == "launch_app"`, `params == { "app_id": "demo01", "open_window": true }`.
- `launcher_app_mode_rejects_invalid_app_id_and_propagates_rpc_error_without_hanging`:
  - Runs `appkiln-launcher.exe --app "../bad" --no-ui` -> exit code non-zero immediately.
  - Mock server returns `RpcError::invalid_request("app not found")` -> launcher exits non-zero cleanly without spawning a duplicate daemon or hanging on a modal dialog (`--no-ui`).
- `launcher_ping_only_stays_backwards_compatible`:
  - Mock server receives `ping` and returns `{ "pong": true }` -> launcher exits `0`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p appkiln-launcher --test launcher_dispatch`
Expected: FAIL because `--app` currently sends `"ping"` instead of `"launch_app"` and `--no-ui` is unrecognized.

- [ ] **Step 3: Implement `appkiln-launcher` dispatch + `WindowHub::focus_window` + `app_runner.rs` focus & icon wiring**

Key contract details:
- In `apps/appkiln-launcher/src/main.rs`:
  - Use a 60-second read timeout (or `tokio::time::timeout(Duration::from_secs(60), client.call(...))`) on `launch_app` so slow dev/native startup readiness never times out prematurely while stuck daemons remain bounded.
  - Never spawn `appkilnd.exe` on `IpcError::Rpc(_)` (only spawn when pipe is `ERROR_FILE_NOT_FOUND` or `is_disconnect_error` during connect/call).
  - Add `--no-ui` flag suppressing `MessageBoxW` for headless CLI & automated tests.
- In `apps/appkilnd/src/app_runner.rs`:
  - Hold a `WindowHub` reference (or pass `&WindowHub` into `launch_app`) so BOTH already-running Web branches (`ServeMode::StaticDist` and `ServeMode::DevServer`) call `window_hub.focus_window(app_id).await` when `open_window == true` and `runner_pid.is_some()` (preserving existing `NativeGui` `focus_visible_window_for_pids` behavior).
  - Pass `--icon <sandbox>/.kiln/icon.ico` in `spawn_runner_window` whenever `is_safe_file_within(sandbox_dir, &icon_path)` is true.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo build --bins; cargo test -p appkiln-launcher; cargo test -p appkilnd`
Expected: PASS (all launcher tests + all M0/M1/M2 `appkilnd` tests including `daemon_lifecycle` pass, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkiln-launcher/ apps/appkilnd/src/window_hub.rs apps/appkilnd/src/app_runner.rs apps/appkilnd/src/daemon.rs
git commit -m "feat(launcher): 实现双击快捷方式直启、单实例窗口聚焦与应用图标透传"
```

---

### Task 3: `appkilnd` Host Lifecycle RPCs (`install_app`, `update_app_shortcuts`, `uninstall_app`, `get_storage_usage`, `run_disk_saver`)

**Files:**
- Modify: `apps/appkilnd/Cargo.toml`
- Modify: `apps/appkilnd/src/main.rs`
- Modify: `apps/appkilnd/src/daemon.rs`
- Modify: `apps/appkilnd/src/app_runner.rs`
- Create: `apps/appkilnd/tests/m3_host_lifecycle.rs`

**Interfaces:**
- Consumes: `kiln_host::{ensure_app_icon, create_app_shortcuts, remove_shortcuts, inspect_storage_usage, prune_disk_saver, ShortcutOptions, ShortcutRequest, ShortcutRoots, StorageBreakdown, DiskSaverReport, IconSource}`, `kiln_snapshot::SnapshotEngine::ensure_milestone_tag`.
- Produces (JSON-RPC methods on `appkilnd` Named Pipe; all M3 result fields use `snake_case`, while embedded `app: AppRecord` retains `kiln_core::AppRecord`'s existing `camelCase` serialization):
  - CLI test isolation flags on `appkilnd` (`DaemonConfig.shortcut_roots_override: Option<ShortcutRoots>`): optional `--shortcut-desktop-dir <dir>` and `--shortcut-start-menu-dir <dir>` (never accepted from IPC params so untrusted callers cannot redirect `.lnk` writes).
  - `ManagedAppSupervisor::switch_running_to_static_dir(&self, app_id: &str, dist_dir: PathBuf) -> Result<bool, String>` (atomically switches an already-running `DevServer` web app to `StaticDist` and terminates its dev server tree without re-running the build).
  - `install_app({ app_id, create_desktop_shortcut?: bool, create_start_menu_shortcut?: bool, custom_icon_rel?: String }) -> InstallAppResult`:
    - `InstallAppResult`: `{ app: AppRecord, installed_tag: String, tag_created: bool, icon_path: String, icon_source: IconSource, shortcut_paths: Vec<String>, static_built: bool }`
  - `update_app_shortcuts({ app_id, create_desktop_shortcut: bool, create_start_menu_shortcut: bool }) -> UpdateShortcutsResult`:
    - `UpdateShortcutsResult`: `{ app: AppRecord, shortcut_paths: Vec<String>, removed_shortcuts: Vec<String> }`
  - `uninstall_app({ app_id }) -> UninstallAppResult`:
    - `UninstallAppResult`: `{ ok: bool, app_id: String, removed_shortcuts: Vec<String>, reclaimed_bytes: u64 }`
    - `delete_app` delegates to the exact same zero-residue teardown helper so M1 callers also mark `Uninstalling` and delete shortcuts cleanly.
  - `get_storage_usage({}) -> StorageBreakdown`
  - `run_disk_saver({}) -> DiskSaverReport`

- [ ] **Step 1: Add `kiln-host` to `apps/appkilnd/Cargo.toml` and write failing E2E tests in `apps/appkilnd/tests/m3_host_lifecycle.rs`**

Pin Review Focus #1, #3, #4, and #5:
- `install_app_validates_static_build_tags_v1_creates_icon_and_shortcuts_and_launches_via_launcher`:
  1. Start `appkilnd` with `--shortcut-desktop-dir <tmp_desktop> --shortcut-start-menu-dir <tmp_start_menu> --idle-secs 3`.
  2. Seed a `Draft` web app (`m3web`) with working `build` (`node build.js` -> `dist/index.html`) + `start` (`node server.js`), commit initial Shadow Git snapshot, upsert in `registry.db`.
  3. Call `install_app({ app_id: "m3web", create_desktop_shortcut: true, create_start_menu_shortcut: true })` -> verify `app.state == "installed"`, `installed_tag == "v1"`, `tag_created == true`, `static_built == true`, `<sandbox>/.kiln/icon.ico` exists, both `.lnk` files exist inside `<tmp_desktop>` & `<tmp_start_menu>`, and `read_shortcut_info` confirms target is `appkiln-launcher.exe`, args `--app m3web`, and `aumid == Some("AppKiln.App.m3web")`.
  4. Edit a file & commit `v2`, then call `update_app_shortcuts({ app_id: "m3web", create_desktop_shortcut: false, create_start_menu_shortcut: true })` -> verify desktop `.lnk` removed, start menu `.lnk` kept, and `v1` tag still points to v1 (NOT v2!).
  5. Invoke real `appkiln-launcher.exe --app m3web --pipe <pipe> --no-ui` -> verify exit `0`, app launches in `static_dist` mode (zero dev server), and invoking `appkiln-launcher.exe --app m3web --pipe <pipe> --no-ui` a second time reuses the running app cleanly!
- `install_app_aborts_cleanly_on_static_build_failure_without_creating_shortcuts`:
  - Break `build.js` to exit 1 with a secret in stderr -> call `install_app` -> verify RPC fails with `[REDACTED_SECRET]` (no raw secret), `registry.db` stays `Draft`, `shortcut_paths` is empty, and ZERO `.lnk` files exist in `<tmp_desktop>` / `<tmp_start_menu>`!
- `uninstall_app_achieves_zero_residue_and_cleans_shortcuts_secrets_and_sandbox`:
  - Launch the installed app, enable BYOK proxy, add an app secret (`secrets.dpapi`), then call `uninstall_app({ app_id: "m3web" })` -> verify:
    - Process tree + runner terminated (0 alive PIDs);
    - Both `.lnk` files deleted from `<tmp_desktop>` & `<tmp_start_menu>`;
    - BYOK proxy token revoked (`401`);
    - `<KilnRoot>/sandboxes/m3web/` completely removed (including `.kiln/secrets.dpapi`, `userdata/`, `webview2/`);
    - `list_apps` no longer contains `m3web`;
    - `reclaimed_bytes > 0`.
- `uninstalling_state_blocks_launch_and_install_and_recovers_idempotently`:
  - Seed an app row in `registry.db` already marked `AppState::Uninstalling` whose sandbox directory was already partially deleted -> assert `launch_app` and `install_app` reject it with a clear invalid-request error, and calling `uninstall_app({ app_id })` succeeds cleanly (`ok == true`), deletes remaining `.lnk` files if any, and removes the `registry.db` row!
- `storage_usage_and_disk_saver_report_and_prune_safely_skipping_running_app`:
  - Populate `<KilnRoot>/temp/junk.bin` (16 KiB) + stopped app `temp/old.bin` + running app `temp/live.bin` -> call `get_storage_usage` -> verify non-zero breakdown -> call `run_disk_saver` -> verify `reclaimed_bytes >= 16384`, `junk.bin` & `old.bin` deleted, `live.bin` preserved!

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p appkilnd --test m3_host_lifecycle`
Expected: FAIL (`method not found: install_app`, unknown CLI flag `--shortcut-desktop-dir`).

- [ ] **Step 3: Implement M3 RPC handlers, CLI test shortcut overrides & unified zero-residue uninstall in `apps/appkilnd`**

Key security & reliability details:
- Add optional `--shortcut-desktop-dir <dir>` and `--shortcut-start-menu-dir <dir>` to `apps/appkilnd/src/main.rs` & `DaemonConfig` (default `None` -> uses `ShortcutRoots::system_default()`). Never allow IPC params to override shortcut root directories!
- Add `in_flight_host_ops: Arc<AtomicUsize>` with an RAII guard held across `install_app`, `update_app_shortcuts`, `uninstall_app`, `get_storage_usage`, and `run_disk_saver`, and check `in_flight_host_ops == 0` in BOTH `DaemonState::is_idle` (preventing idle auto-exit mid-build/prune) and `handle_set_kiln_root` (preventing root swap mid-operation).
- Reject apps in `AppState::Uninstalling` inside `handle_launch_app`, `handle_install_app`, and `handle_update_app_shortcuts`.
- In `handle_install_app`:
  - Hold `_maint_guard = self.companion.begin_maintenance(&app_id)?` and reject if `is_deleting` or `is_rebuilding` or `app_record.state` is `Importing` / `Uninstalling`.
  - For `AppKind::Web` with `manifest.build.is_some()`: run `supervisor.run_static_build(&root, &settings, &app_id, &manifest).await` FIRST; inspect both outer `Err(err)` and inner `Ok(Err(build_err))` — fail cleanly on either (leaving `Draft`, creating zero shortcuts), and keep `built_dist_dir = Some(dist_dir)` on `Ok(Ok(dist_dir))`.
  - Run `SnapshotEngine::init_or_sync` + commit if workspace has uncommitted edits (or verify HEAD exists) + `ensure_milestone_tag("v1")` in `spawn_blocking`.
  - Run `ensure_app_icon` and `create_app_shortcuts` in `spawn_blocking` (passing resolved sibling `appkiln-launcher.exe`).
  - Update `registry.db` (`AppState::Installed`, `installed_tag: Some("v1")`, `shortcut_paths`); if DB upsert fails, roll back newly created `.lnk` files best-effort!
  - If app is already running in `DevServer`, no Companion session is active, and `built_dist_dir` is `Some(dist_dir)`, call `supervisor.switch_running_to_static_dir(&app_id, dist_dir)` so it switches seamlessly to `StaticDist` without running the build twice.
- In `handle_uninstall_app` (and `handle_delete_app`):
  - Persist `AppState::Uninstalling` in `registry.db` before destructive teardown; on removal, delete shortcuts via `kiln_host::remove_shortcuts(&record.shortcut_paths, &shortcut_roots)` inside `spawn_blocking`, measure sandbox bytes before deletion for `reclaimed_bytes`, and remove sandbox + DB row cleanly (succeeding idempotently if sandbox or shortcuts were already absent).
- Serialize `run_disk_saver` with a dedicated `disk_saver_lock: tokio::sync::Mutex<()>` (returning a clean `"Disk Saver cleanup is already running"` error on overlap via `try_lock()`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo build --bins; cargo test -p appkilnd`
Expected: PASS (all M0, M1, M2, and M3 daemon tests pass, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkilnd/
git commit -m "feat(daemon): 实现固化安装、快捷方式管理、零残留卸载与 Disk Saver RPC"
```

---

### Task 4: `appkiln-studio` M3 Tauri Command Bridges

**Files:**
- Modify: `apps/appkiln-studio/src/commands.rs`
- Modify: `apps/appkiln-studio/src/main.rs`

**Interfaces:**
- Consumes: Task 3 `appkilnd` JSON-RPC methods (`install_app`, `update_app_shortcuts`, `uninstall_app`, `get_storage_usage`, `run_disk_saver`).
- Produces (Tauri commands exposed to `apps/web-ui`):
  - `install_app(app_id: String, create_desktop_shortcut: Option<bool>, create_start_menu_shortcut: Option<bool>) -> Value`
  - `update_app_shortcuts(app_id: String, create_desktop_shortcut: bool, create_start_menu_shortcut: bool) -> Value`
  - `uninstall_app(app_id: String) -> Value`
  - `get_storage_usage() -> Value`
  - `run_disk_saver() -> Value`

- [ ] **Step 1: Write failing unit tests in `apps/appkiln-studio/src/commands.rs`**

Add tests verifying:
- `build_install_app_params_normalizes_app_id_and_defaults_both_shortcuts_true`: verifies `("Demo01", None, None)` -> `{ "app_id": "demo01", "create_desktop_shortcut": true, "create_start_menu_shortcut": true }`, respects explicit `false`, and rejects invalid `app_id`.
- `build_update_shortcuts_params_passes_explicit_booleans`: verifies `("Demo01", false, true)` -> `{ "app_id": "demo01", "create_desktop_shortcut": false, "create_start_menu_shortcut": true }`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p appkiln-studio`
Expected: FAIL with missing param builders/commands.

- [ ] **Step 3: Implement the 5 Tauri commands in `commands.rs` and register them in `main.rs`**

Use `require_valid_app_id` (canonical lowercase) on `install_app`, `update_app_shortcuts`, and `uninstall_app`. Keep the existing M1 `delete_app` command intact (its daemon handler already delegates to the unified zero-residue teardown in Task 3).

- [ ] **Step 4: Run tests and check workspace build**

Run: `cargo test -p appkiln-studio; cargo check --workspace`
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkiln-studio/
git commit -m "feat(studio): 新增 M3 固化安装、快捷方式、卸载与 Disk Saver Tauri 命令桥接"
```

---

### Task 5: `apps/web-ui` Bilingual Install/Shortcuts Modal, Zero-Residue Uninstall Dialog, Disk Saver Panel & App Library Upgrades

**Files:**
- Modify: `apps/web-ui/src/lib/kilnApi.ts`
- Create: `apps/web-ui/src/components/InstallAppModal.tsx`
- Create: `apps/web-ui/src/components/UninstallAppDialog.tsx`
- Create: `apps/web-ui/src/components/DiskSaverPanel.tsx`
- Modify: `apps/web-ui/src/components/Icons.tsx`
- Modify: `apps/web-ui/src/pages/StudioDashboard.tsx`
- Modify: `apps/web-ui/src/i18n/locales/zh-CN.json`
- Modify: `apps/web-ui/src/i18n/locales/en.json`
- Create: `apps/web-ui/src/__tests__/host_install.test.ts`

**Interfaces:**
- Consumes: All 5 Tauri commands from Task 4 (`install_app`, `update_app_shortcuts`, `uninstall_app`, `get_storage_usage`, `run_disk_saver`).
- Produces:
  - Pure testable helpers in `apps/web-ui/src/lib/kilnApi.ts`:
    - `formatBytes(bytes: number): string` (deterministic human-readable `0 B`, `512 B`, `1.5 KB`, `42.3 MB`, `1.25 GB`, handling negative/NaN cleanly as `0 B`)
    - `detectShortcutPresence(shortcutPaths: readonly string[]): { hasDesktop: boolean; hasStartMenu: boolean }`
  - Typed models in `apps/web-ui/src/lib/kilnApi.ts` matching exact Rust serde casing (`snake_case` for M3 payloads, `camelCase` on embedded `AppRecord`):
    - `IconSource = "extracted_ico" | "converted_png" | "generated_fallback"`
    - `InstallAppResult { app: AppRecord; installed_tag: string; tag_created: boolean; icon_path: string; icon_source: IconSource; shortcut_paths: string[]; static_built: boolean }`
    - `UpdateShortcutsResult { app: AppRecord; shortcut_paths: string[]; removed_shortcuts: string[] }`
    - `UninstallAppResult { ok: boolean; app_id: string; removed_shortcuts: string[]; reclaimed_bytes: number }`
    - `AppStorageEntry { app_id: string; total_bytes: number; temp_bytes: number }`
    - `StorageBreakdown { total_bytes: number; pnpm_store_bytes: number; uv_cache_bytes: number; uv_python_bytes: number; runtimes_bytes: number; sandboxes_total_bytes: number; temp_bytes: number; per_app_bytes: AppStorageEntry[] }`
    - `DiskSaverReport { reclaimed_bytes: number; before_bytes: number; after_bytes: number; pnpm_pruned: boolean; uv_pruned: boolean; temp_cleaned_bytes: number; warnings: string[] }`
    - Tauri wrappers: `installApp(appId, opts)`, `updateAppShortcuts(appId, createDesktop, createStartMenu)`, `uninstallApp(appId)`, `getStorageUsage()`, `runDiskSaver()`
  - Bilingual UI components:
    - `InstallAppModal.tsx`: native `<dialog>` (`tabIndex={-1}` heading focus on `showModal()`, `closedby="any"` switching to `closedby="none"` while RPC runs + `bindDialogLightDismiss`) supporting both **Initial Install** (`Draft` -> `Installed`, Desktop & Start Menu checkboxes default `true`, notice that Web apps run a production build check & create `v1` milestone) and **Manage Shortcuts** (for `Installed` apps, pre-populated from `detectShortcutPresence(app.shortcutPaths)`).
    - `UninstallAppDialog.tsx`: native `<dialog>` clearly listing all 4 zero-residue cleanup guarantees (terminate processes, delete Desktop/Start Menu shortcuts, destroy app DPAPI secrets & BYOK token, remove sandbox/userdata completely), disabled close while uninstalling, returning reclaimed bytes banner on completion!
    - `DiskSaverPanel.tsx`: displays live storage usage breakdown (`pnpm store`, `uv cache`, `uv Python`, `runtimes`, `sandboxes`, `temp`), refresh button, and **"一键清理缓存 / Run Disk Saver"** CTA showing reclaimed bytes + any non-fatal warnings.
    - `StudioDashboard.tsx`: upgrades each app card with `Installed` (`v1`) / `Draft` / `Uninstalling` badges, shortcut count pill, per-app storage size pill, **"固化安装 / Install"** (for `Draft`), **"快捷方式 / Shortcuts"** (for `Installed`), and **"彻底卸载 / Uninstall"** opening `UninstallAppDialog` (replacing the inline minimal delete confirmation for cleaner zero-residue clarity), plus embeds `DiskSaverPanel` inside the Diagnostics/Storage section (with a top-level storage summary badge).

- [ ] **Step 1: Write failing unit tests in `apps/web-ui/src/__tests__/host_install.test.ts`**

Tests covering:
- `formatBytes`: `0` -> `"0 B"`, `512` -> `"512 B"`, `1536` -> `"1.5 KB"`, `1048576 * 42.3` -> `"42.3 MB"`, `1073741824 * 1.25` -> `"1.25 GB"`, negative/NaN -> `"0 B"`.
- `detectShortcutPresence`: recognizes Windows Desktop (`C:\Users\alice\Desktop\App.lnk`) and Start Menu (`C:\Users\alice\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\AppKiln\App.lnk`), handles empty lists and custom desktop/start-menu paths cleanly.
- Existing `i18n_and_validation.test.ts` enforces 100% key parity across all new `install.*`, `uninstall.*`, `diskSaver.*`, and `apps.state.*` keys in `zh-CN.json` and `en.json`.

- [ ] **Step 2: Run Vitest to verify new tests fail**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL because `formatBytes`, `detectShortcutPresence`, and new M3 keys are not implemented yet.

- [ ] **Step 3: Implement M3 frontend modules & bilingual i18n copy following `modern-web-guidance`**

- Use warm terracotta/clay CSS tokens consistently across light and dark modes; zero `dangerouslySetInnerHTML`; reserve `min-h-5` on inline error rows; follow `<dialog>` focus & light-dismiss hygiene.
- Verify `apps/web-ui/src/i18n/locales/zh-CN.json` and `en.json` stay 100% key-aligned with natural copy.

- [ ] **Step 4: Run frontend unit tests and production build**

Run: `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build`
Expected: PASS (all Vitest tests including `i18n_and_validation.test.ts` and `host_install.test.ts` pass; `tsc --noEmit && vite build` exits 0 with zero errors/warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/web-ui/
git commit -m "feat(ui): 实现固化安装与快捷方式弹窗、零残留卸载确认框与 Disk Saver 清理面板"
```

---

### Task 6: M3 Whole-Workspace Verification Gate & Real Windows 11 Host Install / Launcher / Uninstall E2E

**Files:**
- Verification gate only (any real-device defects discovered during live testing are fixed with dedicated regression tests and commits).

**Interfaces:**
- Consumes: Release binaries `appkilnd.exe`, `appkiln-launcher.exe`, `appkiln-runner.exe`, `appkiln-studio.exe` and built `apps/web-ui/dist`.
- Produces: Verified passing full workspace test suite, clean `--release` build, and live Windows 11 E2E proof of shortcut creation, `PKEY_AppUserModel_ID` verification, double-click launcher launch & single-instance focus, zero-residue uninstall, and Disk Saver pruning.

- [ ] **Step 1: Run full workspace unit, integration, frontend, and release build verification**

Run:
```powershell
pnpm --dir apps/web-ui test
pnpm --dir apps/web-ui build
cargo build --bins
cargo test --workspace
cargo build --release --workspace
```
Expected: All frontend tests pass, `tsc --noEmit && vite build` exit 0, all Rust tests pass (0 failed, 0 ignored, 0 warnings), and `--release` binaries compile cleanly into `target/release/`.

- [ ] **Step 2: Execute Live Windows 11 Host Lifecycle E2E (`--release`, isolated temp Desktop/Start Menu & KilnRoot)**

Verify on real Windows 11 desktop using isolated `--shortcut-desktop-dir` / `--shortcut-start-menu-dir` / `--kiln-root` (zero host pollution):
1. Seed a `Draft` web app (`m3live`) with `build` + `start` -> call `install_app` -> verify static production build runs, Shadow Git `v1` tag locks, `.kiln/icon.ico` is generated/extracted, and `.lnk` files are created with valid `PKEY_AppUserModel_ID = "AppKiln.App.m3live"`.
2. Stop `appkilnd` completely -> invoke **`target/release/appkiln-launcher.exe --app m3live --pipe <pipe> --kiln-root <root> --idle-secs 5 --no-ui`** -> verify `appkilnd.exe` silently spawns without Studio, WebView2 window opens in **`static_dist` mode** with its `.kiln/icon.ico` icon and terracotta border!
3. Invoke `appkiln-launcher.exe --app m3live ...` a second time -> verify it focuses the existing window without spawning a duplicate `appkiln-runner.exe`.
4. Visually inspect Studio Dashboard (`appkiln-studio.exe`) showing `Installed` + `v1` badge + Shortcuts button + Disk Saver panel.
5. Call `uninstall_app` -> verify window & processes close immediately, `.lnk` shortcuts disappear, `<KilnRoot>/sandboxes/m3live/` is 100% gone (zero residue), and `run_disk_saver` reclaims temp bytes cleanly.
6. Close all windows -> verify `appkilnd.exe` auto-exits cleanly after idle timeout with `0` lingering AppKiln processes.

- [ ] **Step 3: Confirm clean git status and record fresh verification evidence**

Verify zero orphan processes, zero untracked temp files, and clean `git status` before proceeding to `finishing-a-development-branch`.
