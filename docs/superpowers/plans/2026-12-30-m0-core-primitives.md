# AppKiln M0: Core Primitives & Workspace Foundation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build and verify the M0 engineering foundation and Windows Home core primitives of AppKiln（软陶）—Cargo workspace, `KilnRoot`/DPAPI/SQLite storage, SID-restricted Named Pipe IPC, `kiln-gateway` stable-origin PAC reverse proxy, `WinUserlandSandbox` (portable runtimes, env redirection, `sitecustomize.py` shim, Job Object process-tree cleanup), `kiln-snapshot` safe delta rollback, on-demand `appkilnd`/`appkiln-launcher`, standalone WebView2 `appkiln-runner` with cross-restart `localStorage` persistence, and the bilingual Tauri v2 + React M0 Studio shell.

**Architecture:** A single Cargo workspace splits core primitives into focused Rust crates (`kiln-core`, `kiln-ipc`, `kiln-gateway`, `kiln-sandbox`, `kiln-snapshot`, `kiln-window`) shared across four Windows binaries (`appkilnd` headless single-writer daemon, `appkiln-launcher` zero-console shortcut shim, `appkiln-runner` per-app standalone WebView2 host with independent `AppUserModelID`, and `appkiln-studio` Tauri v2 UI shell backed by a shared React/TypeScript/i18next frontend). Subsequent milestones (M1 Onboarding/Agent, M2 Companion/Native Overlay, M3 Hosted Install/Shortcuts, M4 Curated Recipes) will each have their own focused plan layered cleanly on top of M0.

**Tech Stack:** Rust 1.100 (`x86_64-pc-windows-msvc`, Tokio, Axum/Hyper, Rusqlite bundled, `windows` crate Win32/DPAPI/JobObject/Shell, `wry`/`tao`), Tauri v2, React 19 + TypeScript + Vite + Tailwind CSS v4 + `i18next`, pnpm 12, Windows 10 1903+ / Windows 11 Home Edition.

**Spec:** `docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md`

## Global Constraints

- Target OS: Windows 10 1903+ / Windows 11 x64, full Windows Home Edition compatibility, zero administrator privileges required (no Hyper-V, no Windows Sandbox, no admin symlinks).
- No kernel drivers, no DLL injection, no global API hooks.
- License: `Apache-2.0` (`LICENSE` at repo root and `license = "Apache-2.0"` in Cargo workspace).
- UI i18n from day 1: `zh-CN` and `en` key parity, auto-selecting from OS locale with manual toggle.
- Unified `KilnRoot`: pure ASCII short path without whitespace (auto-suggesting non-system drive e.g. `D:\AppKiln` or `C:\AppKiln`, fallback `%LOCALAPPDATA%\AppKiln`), keeping `runtimes/`, `store/`, and `sandboxes/` on the same NTFS volume for admin-free NTFS hardlinks.
- Secrets: DPAPI encrypted (`CryptProtectData` with `CRYPTPROTECT_UI_FORBIDDEN`); global BYOK in `<KilnRoot>/config/secrets.dpapi`, per-app secrets in `<sandbox>/.kiln/secrets.dpapi`; never stored as plaintext JSON.
- WebView2 stable origin: every Web app loads at `http://<short-app-id>.kiln.local/` via `kiln-gateway` + dynamic PAC (`--proxy-pac-url`), independent of ephemeral backend/gateway ports; `AppUserModelID` format is `"AppKiln.App.<short-app-id>"`.
- Single-writer daemon: only `appkilnd` opens `registry.db` for writes; Named Pipe `\\.\pipe\appkilnd-<user-sid>` enforces current-user SID DACL; `appkilnd` auto-exits when active count is zero for `idle_exit_secs` (default `10`) unless `tray_keep_alive` is enabled.
- Safe rollback: Shadow Git uses `--git-dir=<sandbox>/.kiln/history.git --work-tree=<sandbox>/workspace`, never modifies upstream `.git/`, never executes blanket `git clean -fd`, and pre-edit data backups cover `userdata/`, `workspace/<userdataPaths>`, and `webview2/EBWebView/Default/{Local Storage,IndexedDB}` (excluding caches) up to 50 MB with 10-slot rolling retention.
- Manifest embeds `<longPathAware>true</longPathAware>` on Windows binaries.

## Review Focus

1. **Non-ASCII / whitespace `KilnRoot` path & DPAPI plaintext leak** (pinned in Task 1): User selects `D:\软陶 测试` or has a Chinese Windows username -> `KilnRoot::validate_path` rejects non-ASCII/whitespace with a typed error, `suggest_default` prefers an ASCII writable drive root, and `SecretStore` ciphertext on disk never contains the plaintext secret bytes.
2. **Named Pipe DACL isolation & concurrent client requests** (pinned in Task 2): Multiple clients (`appkiln-studio` + `appkiln-launcher`) connect concurrently to `\\.\pipe\appkilnd-<sid>` without drops or deadlocks, and querying the pipe's Windows security descriptor confirms access is granted exclusively to the current user's SID (never `Everyone` or `Authenticated Users`).
3. **Vite 6 strict `Host` validation, WebSocket upgrade & zero-downtime Static-to-Dev swap** (pinned in Task 3): A mock backend rejecting any `Host` header other than `127.0.0.1:<port>` succeeds when requested via `http://<id>.kiln.local/` through `kiln-gateway`, WebSocket messages echo end-to-end through the proxy, and hot-swapping an app route between `StaticDir` and `HttpBackend` succeeds immediately without restarting the gateway.
4. **Orphan grandchild process cleanup & resilient Python `sitecustomize.py` shim** (pinned in Task 4): A sandboxed parent process spawning a detached grandchild process leaves zero surviving grandchild PIDs after `JobObjectGuard::terminate_tree()`; `shims/python/sitecustomize.py` exits cleanly when neither `platformdirs` nor `PySide6` is installed, and redirects `platformdirs` paths to `<sandbox>/userdata` when `platformdirs` is present.
5. **Shadow Git rollback preserving nested `.git/`, seeded DB edits & unlisted runtime user files** (pinned in Task 6): An upstream repo containing its own `.git/`, a tracked seed file `data/sample.db`, and an unlisted user runtime file `my_unlisted_note.txt` undergoes an AI commit adding `src/broken.js` and editing `src/app.js`; rolling back deletes `src/broken.js` and restores `src/app.js` while leaving `.git/`, user-modified `data/sample.db` (when `restore_data = false`), and `my_unlisted_note.txt` untouched—and restores `data/sample.db` when `restore_data = true`.

---

## File Map

```text
AppKiln/
├── LICENSE                                         # Apache-2.0
├── .gitignore
├── Cargo.toml                                      # Workspace root
├── package.json                                    # Root workspace scripts (pnpm)
├── shims/python/sitecustomize.py                   # Non-DLL Python platformdirs/QSettings redirect shim
├── crates/
│   ├── kiln-core/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── error.rs                            # KilnCoreError
│   │       ├── root.rs                             # KilnRoot layout, ASCII validation, bootstrap.json
│   │       ├── manifest.rs                         # kiln.manifest.json v1 structs & validation
│   │       ├── settings.rs                         # settings.json, MirrorPreset, UiLanguage
│   │       ├── secrets.rs                          # Windows DPAPI SecretStore
│   │       └── registry.rs                         # SQLite WAL RegistryDb
│   ├── kiln-ipc/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── protocol.rs                         # JSON-RPC 2.0 frames & M0 method payloads
│   │       ├── security.rs                         # Current user SID & Windows DACL builder
│   │       ├── server.rs                           # Async Named Pipe multi-client server
│   │       └── client.rs                           # Named Pipe client with retry
│   ├── kiln-gateway/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── pac.rs                              # Dynamic PAC generator (*.kiln.local -> proxy)
│   │       ├── routes.rs                           # Live RouteTable (StaticDir <-> HttpBackend)
│   │       ├── proxy.rs                            # HTTP Host-rewrite + WebSocket reverse proxy + Static handler
│   │       └── server.rs                           # GatewayServer lifecycle & BYOK route stub
│   ├── kiln-sandbox/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── driver.rs                           # SandboxDriver trait & domain types
│   │       ├── env.rs                              # EnvBuilder, mirror presets, system proxy detection
│   │       ├── job.rs                              # Win32 JobObjectGuard (KILL_ON_JOB_CLOSE, list_pids)
│   │       ├── port.rs                             # PortBroker ephemeral allocation & HTTP readiness
│   │       ├── runtime.rs                          # RuntimeManager (catalog, SHA256, mirror fallback, hardlink check)
│   │       └── win_userland.rs                     # WinUserlandSandbox implementing SandboxDriver
│   ├── kiln-snapshot/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── git.rs                              # Shadow Git wrapper, exclude sync, skip-worktree
│   │       ├── backup.rs                           # 3-bucket cold backup (SQLite WAL-grouped, 50MB cap, 10 rolling)
│   │       └── rollback.rs                         # Safe commit-delta rollback (no git clean -fd)
│   └── kiln-window/
│       ├── Cargo.toml
│       └── src/
│           ├── lib.rs
│           ├── aumid.rs                            # Set/GetCurrentProcessExplicitAppUserModelID
│           └── bridge.rs                           # WindowBridge trait & WebRunnerConfig
├── apps/
│   ├── appkilnd/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── main.rs                             # Headless daemon entrypoint
│   │       └── daemon.rs                           # DaemonState, RPC dispatch, idle auto-exit supervisor
│   ├── appkiln-launcher/
│   │   ├── Cargo.toml
│   │   ├── build.rs                                # Embeds longPathAware manifest
│   │   └── src/main.rs                             # GUI-subsystem launcher spawning/connecting appkilnd
│   ├── appkiln-runner/
│   │   ├── Cargo.toml
│   │   ├── build.rs                                # Embeds longPathAware + PerMonitorV2 DPI manifest
│   │   └── src/main.rs                             # Standalone WebView2 process (AUMID, UserDataFolder, PAC, smoke-test)
│   ├── appkiln-studio/
│   │   ├── Cargo.toml
│   │   ├── tauri.conf.json
│   │   ├── capabilities/default.json
│   │   └── src/
│   │       ├── main.rs
│   │       └── commands.rs                         # Tauri commands bridging UI <-> appkilnd via kiln-ipc
│   └── web-ui/
│       ├── package.json
│       ├── vite.config.ts
│       ├── tsconfig.json
│       └── src/
│           ├── main.tsx
│           ├── App.tsx
│           ├── i18n/index.ts
│           ├── i18n/locales/{zh-CN,en}.json
│           ├── lib/kilnApi.ts                      # Typed Tauri invoke wrapper
│           ├── pages/OnboardingWizard.tsx          # First-run KilnRoot, Mirror & BYOK wizard
│           └── pages/StudioDashboard.tsx           # M0 Diagnostics, Runtime Status & Smoke Sandbox trigger
```

---

### Task 1: Repository Bootstrap & `kiln-core` (KilnRoot, Manifest, Settings, DPAPI Secrets, RegistryDb)

**Files:**
- Create: `LICENSE`, `.gitignore`, `Cargo.toml`, `package.json`
- Create: `crates/kiln-core/Cargo.toml`
- Create: `crates/kiln-core/src/{lib.rs,error.rs,root.rs,manifest.rs,settings.rs,secrets.rs,registry.rs}`
- Test: `crates/kiln-core/tests/core_primitives.rs`

**Interfaces:**
- Consumes: none (foundation crate)
- Produces:
  - `KilnRoot::validate_path(path: &Path) -> Result<(), KilnCoreError>`
  - `KilnRoot::suggest_default() -> PathBuf`
  - `KilnRoot::new(root: PathBuf) -> Result<Self, KilnCoreError>`
  - `KilnRoot::ensure_layout(&self) -> Result<(), KilnCoreError>`
  - `KilnRoot::load_bootstrap(path: &Path) -> Result<Option<PathBuf>, KilnCoreError>`
  - `KilnRoot::save_bootstrap(path: &Path, root: &Path) -> Result<(), KilnCoreError>`
  - `KilnRoot` path accessors: `config_dir()`, `secrets_path()`, `registry_path()`, `runtimes_dir()`, `store_dir()`, `shims_dir()`, `sandboxes_dir()`, `sandbox_dir(app_id: &str)`
  - `KilnManifest` + `KilnManifest::load(path: &Path) -> Result<Self, KilnCoreError>` + `save(&self, path: &Path)` + `validate(&self)`
  - `Settings` (`UiLanguage`, `MirrorPreset`, `MirrorConfig`) + `Settings::load_or_default(path: &Path)` + `save(&self, path: &Path)`
  - `SecretStore::set_secret(path: &Path, key: &str, value: &str) -> Result<(), KilnCoreError>`, `get_secret`, `delete_secret`, `list_keys`, `load_all`
  - `RegistryDb::open(path: &Path) -> Result<Self, KilnCoreError>`, `upsert_app(&self, record: &AppRecord)`, `get_app(&self, id: &str)`, `list_apps(&self)`, `delete_app(&self, id: &str)`
  - `AppRecord`, `AppState::{Importing, Draft, Installed, Uninstalling}`, `AppKind::{Web, NativeGui}`

- [ ] **Step 1: Initialize Git repo, Apache-2.0 `LICENSE`, `.gitignore`, root `Cargo.toml` workspace, and `crates/kiln-core/Cargo.toml`**

Initialize git (`git init`), add standard Apache-2.0 license text, `.gitignore` (ignoring `target/`, `node_modules/`, `dist/`, `.env*`, `*.dpapi`, `*.db*`), workspace `Cargo.toml` (`resolver = "2"`, `edition = "2021"`, `license = "Apache-2.0"`, workspace dependencies: `serde`, `serde_json`, `thiserror`, `tokio`, `rusqlite` with `bundled`, `windows` with `Win32_Security_Cryptography`, `Win32_Foundation`, `tempfile`), and `crates/kiln-core/Cargo.toml` with stub `crates/kiln-core/src/lib.rs`.

- [ ] **Step 2: Write failing tests in `crates/kiln-core/tests/core_primitives.rs`**

```rust
use kiln_core::{
    AppKind, AppRecord, AppState, KilnCoreError, KilnManifest, KilnRoot, MirrorPreset,
    RegistryDb, SecretStore, Settings, UiLanguage,
};
use std::path::{Path, PathBuf};

#[test]
fn rejects_non_ascii_and_whitespace_kiln_root_paths() {
    assert!(matches!(
        KilnRoot::validate_path(Path::new(r"D:\软陶\AppKiln")),
        Err(KilnCoreError::InvalidRootPath(_))
    ));
    assert!(matches!(
        KilnRoot::validate_path(Path::new(r"D:\App Kiln")),
        Err(KilnCoreError::InvalidRootPath(_))
    ));
    assert!(KilnRoot::validate_path(Path::new(r"D:\AppKiln")).is_ok());
}

#[test]
fn kiln_root_bootstrap_and_layout_creation_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("AppKiln");
    let bootstrap_file = tmp.path().join("bootstrap.json");

    KilnRoot::save_bootstrap(&bootstrap_file, &root_dir).unwrap();
    assert_eq!(KilnRoot::load_bootstrap(&bootstrap_file).unwrap(), Some(root_dir.clone()));

    let root = KilnRoot::new(root_dir.clone()).unwrap();
    root.ensure_layout().unwrap();
    for expected in [
        root.config_dir(),
        root.runtimes_dir(),
        root.store_dir(),
        root.shims_dir(),
        root.sandboxes_dir(),
    ] {
        assert!(expected.is_dir(), "missing dir: {}", expected.display());
    }
}

#[test]
fn dpapi_secret_store_encrypts_at_rest_and_roundtrips() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("secrets.dpapi");
    let secret = "sk-test-super-secret-value-987654";

    SecretStore::set_secret(&file, "openai_api_key", secret).unwrap();
    let raw_bytes = std::fs::read(&file).unwrap();
    assert!(!String::from_utf8_lossy(&raw_bytes).contains(secret));
    assert_eq!(
        SecretStore::get_secret(&file, "openai_api_key").unwrap().as_deref(),
        Some(secret)
    );
    SecretStore::delete_secret(&file, "openai_api_key").unwrap();
    assert_eq!(SecretStore::get_secret(&file, "openai_api_key").unwrap(), None);
}

#[test]
fn manifest_v1_validation_and_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("kiln.manifest.json");
    let manifest = KilnManifest::sample_web("a1b2c3d4", "Demo Tool");
    manifest.save(&path).unwrap();
    let loaded = KilnManifest::load(&path).unwrap();
    assert_eq!(loaded.schema_version, 1);
    assert_eq!(loaded.id, "a1b2c3d4");
    assert_eq!(loaded.kind, AppKind::Web);
}

#[test]
fn settings_and_registry_sqlite_wal_crud() {
    let tmp = tempfile::tempdir().unwrap();
    let settings_path = tmp.path().join("settings.json");
    let mut settings = Settings::load_or_default(&settings_path).unwrap();
    assert_eq!(settings.idle_exit_secs, 10);
    settings.language = UiLanguage::ZhCn;
    settings.mirror_preset = MirrorPreset::China;
    settings.save(&settings_path).unwrap();
    let reloaded = Settings::load_or_default(&settings_path).unwrap();
    assert_eq!(reloaded.mirror_preset, MirrorPreset::China);

    let db = RegistryDb::open(&tmp.path().join("registry.db")).unwrap();
    let rec = AppRecord {
        id: "a1b2c3d4".into(),
        name: "Demo".into(),
        state: AppState::Draft,
        kind: AppKind::Web,
        sandbox_path: PathBuf::from(r"D:\AppKiln\sandboxes\a1b2c3d4"),
        shortcut_paths: vec![],
        installed_tag: None,
        created_at: "2026-12-30T00:00:00Z".into(),
        updated_at: "2026-12-30T00:00:00Z".into(),
    };
    db.upsert_app(&rec).unwrap();
    assert_eq!(db.get_app("a1b2c3d4").unwrap().unwrap().name, "Demo");
    assert_eq!(db.list_apps().unwrap().len(), 1);
    db.delete_app("a1b2c3d4").unwrap();
    assert!(db.get_app("a1b2c3d4").unwrap().is_none());
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test -p kiln-core`
Expected: FAIL with unresolved imports in `kiln_core`.

- [ ] **Step 4: Implement `crates/kiln-core/src/{error.rs,root.rs,manifest.rs,settings.rs,secrets.rs,registry.rs,lib.rs}`**

Key spec values to pin:
- `KilnRoot::validate_path`: requires every character to be ASCII (`is_ascii()`), no whitespace, and length ≤ 64 characters so nested `node_modules` stay well under 260 chars.
- `KilnRoot::suggest_default()`: probes fixed local drives `D:`..`Z:` then `C:` for a writable `<Drive>:\AppKiln` root, falling back to `%LOCALAPPDATA%\AppKiln`.
- `SecretStore`: serializes `BTreeMap<String, String>` to JSON, encrypts via Win32 `CryptProtectData` with `CRYPTPROTECT_UI_FORBIDDEN`, writes atomically via temp file + rename, and frees `LocalFree` on output `CRYPT_INTEGER_BLOB`.
- `RegistryDb::open`: sets `PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;` and runs idempotent `CREATE TABLE IF NOT EXISTS apps (...)`.
- `KilnManifest`: matches Spec Section 6 JSON fields exactly (`$schema`, `schemaVersion`, `id`, `name`, `kind`, `runtimes`, `requiredSecrets`, `setup`, `start`, `build`, `readiness`, `window`, `userdataPaths`, `source`), rejecting `schemaVersion != 1` or non-alphanumeric `id`.

- [ ] **Step 5: Run tests to verify all pass**

Run: `cargo test -p kiln-core`
Expected: PASS (5 passed, 0 failed).

- [ ] **Step 6: Commit**

```powershell
git add LICENSE .gitignore Cargo.toml package.json crates/kiln-core
git commit -m "feat(core): initialize workspace and kiln-core primitives (KilnRoot, DPAPI, SQLite, manifest)"
```

---

### Task 2: User-SID-Protected Windows Named Pipe IPC (`kiln-ipc`)

**Files:**
- Create: `crates/kiln-ipc/Cargo.toml`
- Create: `crates/kiln-ipc/src/{lib.rs,protocol.rs,security.rs,server.rs,client.rs}`
- Test: `crates/kiln-ipc/tests/pipe_ipc.rs`

**Interfaces:**
- Consumes: `kiln_core::{AppRecord, Settings}`
- Produces:
  - `current_user_sid_string() -> Result<String, IpcError>`
  - `default_pipe_name() -> Result<String, IpcError>` (returns `\\.\pipe\appkilnd-<sid>`)
  - `build_user_only_sddl(sid: &str) -> String` (returns `D:(A;;GA;;;<sid>)`)
  - `RpcRequest { id: u64, method: String, params: serde_json::Value }`
  - `RpcResponse { id: u64, result: Option<serde_json::Value>, error: Option<RpcError> }`
  - `DaemonStatus { pid: u32, gateway_port: u16, pac_url: String, kiln_root: Option<String>, active_clients: usize, running_apps: Vec<String> }`
  - `#[async_trait] pub trait RpcHandler: Send + Sync { async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError>; }`
  - `IpcServer::bind(pipe_name: &str) -> Result<Self, IpcError>`
  - `async fn IpcServer::serve<H: RpcHandler + 'static>(self, handler: Arc<H>, shutdown: CancellationToken) -> Result<(), IpcError>`
  - `async fn IpcClient::connect_with_retry(pipe_name: &str, timeout: Duration) -> Result<Self, IpcError>`
  - `async fn IpcClient::call(&mut self, method: &str, params: Value) -> Result<Value, IpcError>`

- [ ] **Step 1: Add `crates/kiln-ipc` to workspace `Cargo.toml` and write failing tests in `crates/kiln-ipc/tests/pipe_ipc.rs`**

```rust
use kiln_ipc::{
    build_user_only_sddl, current_user_sid_string, IpcClient, IpcServer, RpcError, RpcHandler,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct EchoHandler;

#[async_trait::async_trait]
impl RpcHandler for EchoHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "ping" => Ok(json!({ "pong": true, "echo": params })),
            _ => Err(RpcError::method_not_found(method)),
        }
    }
}

#[tokio::test]
async fn pipe_enforces_user_only_dacl_and_handles_concurrent_clients() {
    let sid = current_user_sid_string().unwrap();
    assert!(sid.starts_with("S-1-5-"));
    let sddl = build_user_only_sddl(&sid);
    assert_eq!(sddl, format!("D:(A;;GA;;;{sid})"));

    let pipe_name = format!(r"\\.\pipe\appkilnd-test-{}", uuid::Uuid::new_v4());
    let server = IpcServer::bind(&pipe_name).unwrap();
    let inspected_sddl = server.query_dacl_sddl().unwrap();
    assert!(inspected_sddl.contains(&sid));
    assert!(!inspected_sddl.contains("WD")); // No Everyone ACE
    assert!(!inspected_sddl.contains("AU")); // No Authenticated Users ACE

    let shutdown = CancellationToken::new();
    let srv_handle = tokio::spawn(server.serve(Arc::new(EchoHandler), shutdown.clone()));

    let mut tasks = Vec::new();
    for i in 0..6 {
        let p = pipe_name.clone();
        tasks.push(tokio::spawn(async move {
            let mut client = IpcClient::connect_with_retry(&p, Duration::from_secs(3))
                .await
                .unwrap();
            let resp = client.call("ping", json!({ "n": i })).await.unwrap();
            assert_eq!(resp["pong"], json!(true));
            assert_eq!(resp["echo"]["n"], json!(i));
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }

    shutdown.cancel();
    srv_handle.await.unwrap().unwrap();
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kiln-ipc`
Expected: FAIL with missing `kiln_ipc` items.

- [ ] **Step 3: Implement `crates/kiln-ipc/src/{security.rs,protocol.rs,server.rs,client.rs,lib.rs}`**

Implementation notes:
- `security.rs`: uses `OpenProcessToken` + `GetTokenInformation(TokenUser)` + `ConvertSidToStringSidW` for SID; uses `ConvertStringSecurityDescriptorToSecurityDescriptorW` to create `SECURITY_ATTRIBUTES` passed to `tokio::net::windows::named_pipe::ServerOptions::create_with_security_attributes_raw` (with `reject_remote_clients(true)`). Exposes `query_dacl_sddl()` via `GetSecurityInfo` + `ConvertSecurityDescriptorToStringSecurityDescriptorW` so tests assert the live kernel DACL.
- `server.rs`: pre-creates the next pipe instance immediately after each client connects (standard Windows Named Pipe accept loop) and spawns per-connection tasks reading newline-delimited JSON frames via `tokio::io::BufReader`.
- `client.rs`: opens via `tokio::net::windows::named_pipe::ClientOptions`, retrying on `ERROR_PIPE_BUSY` / `ERROR_FILE_NOT_FOUND` with 25ms backoff until `timeout`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p kiln-ipc`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml crates/kiln-ipc
git commit -m "feat(ipc): add user-SID DACL protected Named Pipe JSON-RPC transport"
```

---

### Task 3: Local Stable-Origin Gateway (`kiln-gateway` — PAC, Host-Rewrite Proxy, WebSocket, Live Static-to-Dev Swap)

**Files:**
- Create: `crates/kiln-gateway/Cargo.toml`
- Create: `crates/kiln-gateway/src/{lib.rs,pac.rs,routes.rs,proxy.rs,server.rs}`
- Test: `crates/kiln-gateway/tests/gateway_proxy.rs`

**Interfaces:**
- Consumes: none
- Produces:
  - `UpstreamTarget::{HttpBackend { port: u16 }, StaticDir { path: PathBuf }}`
  - `async fn GatewayServer::start() -> Result<Self, GatewayError>`
  - `GatewayServer::port(&self) -> u16`
  - `GatewayServer::pac_url(&self) -> String`
  - `GatewayServer::app_origin(app_id: &str) -> String` (`http://<app_id>.kiln.local/`)
  - `GatewayServer::set_route(&self, app_id: &str, target: UpstreamTarget)`
  - `GatewayServer::remove_route(&self, app_id: &str)`
  - `async fn GatewayServer::shutdown(self)`

- [ ] **Step 1: Add `crates/kiln-gateway` to workspace `Cargo.toml` and write failing tests in `crates/kiln-gateway/tests/gateway_proxy.rs`**

```rust
use axum::{
    extract::ws::{Message, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    routing::get,
    Router,
};
use futures_util::{SinkExt, StreamExt};
use kiln_gateway::{GatewayServer, UpstreamTarget};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

async fn spawn_strict_host_backend() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let expected_host = format!("127.0.0.1:{port}");
    let app = Router::new()
        .route(
            "/hello",
            get({
                let expected = expected_host.clone();
                move |headers: HeaderMap| async move {
                    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
                    if host != expected {
                        return (StatusCode::FORBIDDEN, format!("blocked host: {host}"));
                    }
                    (StatusCode::OK, "from-backend".to_string())
                }
            }),
        )
        .route(
            "/ws",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(Message::Text(txt))) = socket.next().await {
                        let _ = socket.send(Message::Text(format!("echo:{txt}").into())).await;
                    }
                })
            }),
        );
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (port, handle)
}

#[tokio::test]
async fn pac_host_rewrite_websocket_and_live_static_to_dev_swap() {
    let gateway = GatewayServer::start().await.unwrap();
    let client = reqwest::Client::new();

    // 1. PAC routes *.kiln.local to proxy and everything else DIRECT
    let pac = client.get(gateway.pac_url()).send().await.unwrap().text().await.unwrap();
    assert!(pac.contains(".kiln.local"));
    assert!(pac.contains(&format!("PROXY 127.0.0.1:{}", gateway.port())));
    assert!(pac.contains("DIRECT"));

    // 2. Serve StaticDir first
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("index.html"), "<h1>static-build</h1>").unwrap();
    gateway.set_route("a1b2c3d4", UpstreamTarget::StaticDir { path: tmp.path().to_path_buf() });

    let proxied_client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://127.0.0.1:{}", gateway.port())).unwrap())
        .build()
        .unwrap();
    let static_body = proxied_client
        .get("http://a1b2c3d4.kiln.local/")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(static_body.contains("static-build"));

    // 3. Hot-swap route to strict-Host HttpBackend (simulating Vite 6 allowedHosts)
    let (backend_port, backend_task) = spawn_strict_host_backend().await;
    gateway.set_route("a1b2c3d4", UpstreamTarget::HttpBackend { port: backend_port });

    let dev_resp = proxied_client
        .get("http://a1b2c3d4.kiln.local/hello")
        .send()
        .await
        .unwrap();
    assert_eq!(dev_resp.status(), StatusCode::OK);
    assert_eq!(dev_resp.text().await.unwrap(), "from-backend");

    // 4. WebSocket upgrade round-trip through gateway with Host: a1b2c3d4.kiln.local
    let mut ws_req = format!("ws://127.0.0.1:{}/ws", gateway.port())
        .into_client_request()
        .unwrap();
    ws_req.headers_mut().insert("Host", "a1b2c3d4.kiln.local".parse().unwrap());
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();
    ws_stream.send(tokio_tungstenite::tungstenite::Message::Text("hmr".into())).await.unwrap();
    let reply = ws_stream.next().await.unwrap().unwrap();
    assert_eq!(reply.into_text().unwrap(), "echo:hmr");

    backend_task.abort();
    gateway.shutdown().await;
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kiln-gateway`
Expected: FAIL with missing `kiln_gateway` crate items.

- [ ] **Step 3: Implement `crates/kiln-gateway/src/{pac.rs,routes.rs,proxy.rs,server.rs,lib.rs}`**

Key mechanics to implement cleanly:
- Handle both standard origin-form requests (`GET /path HTTP/1.1` + `Host: <id>.kiln.local`) AND HTTP forward-proxy absolute-URI requests (`GET http://<id>.kiln.local/path HTTP/1.1`) plus `CONNECT <id>.kiln.local:80` tunneling (used by Chromium when proxying `ws://` through an HTTP PAC proxy!).
- Normalize `<id>` by stripping `.kiln.local` (and optional `:80`), looking up `RouteTable`.
- For `HttpBackend { port }`: rewrite `Host` to `127.0.0.1:<port>`, forward HTTP via `hyper`, or on `Upgrade: websocket` perform bidirectional TCP/upgrade tunnel to `127.0.0.1:<port>` (also rewriting the `Host` header in the upgrade request).
- For `StaticDir { path }`: resolve canonical path safely inside `path` (preventing `..` traversal), serve file with MIME guess, falling back to `index.html` for SPA routes without extensions.
- Reserve `/v1/byok/{app_id}/*` returning `501 Not Implemented` JSON placeholder for M1.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p kiln-gateway`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml crates/kiln-gateway
git commit -m "feat(gateway): add PAC stable-origin proxy, Host rewrite, WebSocket tunnel and live static/dev swap"
```

---

### Task 4: Windows Userland Sandbox Core — Env Redirection, Python Shim, Job Object & PortBroker (`kiln-sandbox`)

**Files:**
- Create: `shims/python/sitecustomize.py`
- Create: `crates/kiln-sandbox/Cargo.toml`
- Create: `crates/kiln-sandbox/src/{lib.rs,driver.rs,env.rs,job.rs,port.rs}`
- Test: `crates/kiln-sandbox/tests/sandbox_primitives.rs`

**Interfaces:**
- Consumes: `kiln_core::{KilnManifest, KilnRoot, MirrorPreset, RuntimeSpec, Settings}`
- Produces:
  - `#[async_trait] pub trait SandboxDriver: Send + Sync` (`id`, `capabilities`, `ensure_runtimes`, `exec_command`, `launch_app`, `list_pids`, `terminate_tree`)
  - `EnvBuilder::build(root: &KilnRoot, sandbox_dir: &Path, settings: &Settings, extra_env: &HashMap<String, String>) -> HashMap<String, String>`
  - `JobObjectGuard::create() -> Result<Self, SandboxError>`
  - `JobObjectGuard::spawn_child(&self, program: &Path, args: &[String], cwd: &Path, env: &HashMap<String, String>, hide_window: bool) -> Result<SpawnedChild, SandboxError>`
  - `JobObjectGuard::list_pids(&self) -> Result<Vec<u32>, SandboxError>`
  - `JobObjectGuard::terminate_tree(&self) -> Result<(), SandboxError>`
  - `PortBroker::allocate_loopback_port() -> Result<u16, SandboxError>`
  - `async fn PortBroker::wait_http_ready(url: &str, timeout: Duration) -> Result<(), SandboxError>`

- [ ] **Step 1: Add `crates/kiln-sandbox` to workspace `Cargo.toml`, write `shims/python/sitecustomize.py`, and write failing tests in `crates/kiln-sandbox/tests/sandbox_primitives.rs`**

```rust
use kiln_core::{KilnRoot, MirrorPreset, Settings};
use kiln_sandbox::{EnvBuilder, JobObjectGuard, PortBroker};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

#[test]
fn env_builder_redirects_all_host_vars_and_injects_china_mirrors() {
    let tmp = tempfile::tempdir().unwrap();
    let root = KilnRoot::new(tmp.path().join("Kiln")).unwrap();
    root.ensure_layout().unwrap();
    let sandbox = root.sandbox_dir("a1b2c3d4");
    let mut settings = Settings::default();
    settings.mirror_preset = MirrorPreset::China;

    let env = EnvBuilder::build(&root, &sandbox, &settings, &HashMap::new());
    assert!(env["HOME"].starts_with(&sandbox.join("userdata").to_string_lossy().to_string()));
    assert_eq!(env["APPDATA"], sandbox.join("userdata/appdata/roaming").to_string_lossy());
    assert_eq!(env["LOCALAPPDATA"], sandbox.join("userdata/appdata/local").to_string_lossy());
    assert_eq!(env["TEMP"], sandbox.join("temp").to_string_lossy());
    assert_eq!(env["UV_CACHE_DIR"], root.store_dir().join("uv-cache").to_string_lossy());
    assert_eq!(env["PNPM_STORE_DIR"], root.store_dir().join("pnpm-store").to_string_lossy());
    assert!(env["PYTHONPATH"].contains(&root.shims_dir().join("python").to_string_lossy().to_string()));
    assert!(env["UV_INDEX_URL"].contains("tuna") || env["UV_INDEX_URL"].contains("aliyun") || env["UV_INDEX_URL"].contains("mirror"));
    assert!(env["NO_PROXY"].contains(".kiln.local"));
}

#[test]
fn job_object_kills_detached_grandchild_process_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("grandchild.pid");
    let script = format!(
        "import subprocess, sys, time; \
         p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)']); \
         open(r'{}', 'w').write(str(p.pid)); \
         time.sleep(60)",
        pid_file.display()
    );

    let job = JobObjectGuard::create().unwrap();
    let python = PathBuf::from("python");
    let _child = job
        .spawn_child(&python, &["-c".into(), script], tmp.path(), &HashMap::new(), true)
        .unwrap();

    // Wait up to 3s for grandchild PID file to appear
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !pid_file.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let grandchild_pid: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    let pids_before = job.list_pids().unwrap();
    assert!(pids_before.contains(&grandchild_pid));

    job.terminate_tree().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!kiln_sandbox::is_pid_alive(grandchild_pid));
}

#[test]
fn python_sitecustomize_shim_runs_safely_and_redirects_mock_platformdirs() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_pkg = tmp.path().join("fake_site");
    std::fs::create_dir_all(&fake_pkg).unwrap();
    // Create a mock platformdirs module to verify shim monkeypatch cleanly
    std::fs::write(
        fake_pkg.join("platformdirs.py"),
        "def user_data_dir(appname=None, *a, **kw): return r'C:\\REAL_HOST_POLLUTION'\n\
         def user_config_dir(appname=None, *a, **kw): return r'C:\\REAL_HOST_POLLUTION'\n\
         def user_cache_dir(appname=None, *a, **kw): return r'C:\\REAL_HOST_POLLUTION'\n",
    )
    .unwrap();

    let repo_shim = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shims/python");
    let userdata = tmp.path().join("userdata");
    std::fs::create_dir_all(&userdata).unwrap();

    // 1. Works cleanly without platformdirs/PySide6 installed
    let out_plain = Command::new("python")
        .args(["-c", "print('ok')"])
        .env("PYTHONPATH", &repo_shim)
        .env("APPKILN_DATA_DIR", &userdata)
        .output()
        .unwrap();
    assert!(out_plain.status.success(), "stderr: {}", String::from_utf8_lossy(&out_plain.stderr));

    // 2. Redirects platformdirs when present
    let py_path = format!("{};{}", repo_shim.display(), fake_pkg.display());
    let out_patched = Command::new("python")
        .args(["-c", "import platformdirs; print(platformdirs.user_data_dir('demo'))"])
        .env("PYTHONPATH", py_path)
        .env("APPKILN_DATA_DIR", &userdata)
        .output()
        .unwrap();
    assert!(out_patched.status.success(), "stderr: {}", String::from_utf8_lossy(&out_patched.stderr));
    let printed = String::from_utf8_lossy(&out_patched.stdout);
    assert!(printed.trim().starts_with(&userdata.to_string_lossy().to_string()), "got: {printed}");
}

#[tokio::test]
async fn port_broker_allocates_free_port() {
    let port = PortBroker::allocate_loopback_port().unwrap();
    assert!(port >= 1024);
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kiln-sandbox`
Expected: FAIL with missing `kiln_sandbox` items.

- [ ] **Step 3: Implement `shims/python/sitecustomize.py` and `crates/kiln-sandbox/src/{driver.rs,env.rs,job.rs,port.rs,lib.rs}`**

Implementation details:
- `shims/python/sitecustomize.py`: wrapped in `try/except` so it never breaks user Python apps; reads `APPKILN_DATA_DIR`; if `platformdirs` is importable, wraps `user_data_dir`, `user_config_dir`, `user_cache_dir`, `user_state_dir`, `user_log_dir` to resolve beneath `APPKILN_DATA_DIR`; installs a lightweight `sys.meta_path` import hook that triggers once when `PySide6.QtCore` or `PyQt6.QtCore` loads to call `QSettings.setDefaultFormat(QSettings.Format.IniFormat)` and `QSettings.setPath(...)` into `<APPKILN_DATA_DIR>/qt-settings`.
- `job.rs`: creates Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; spawns child with `CREATE_SUSPENDED` (+ optional `CREATE_NO_WINDOW`), assigns to Job Object via `AssignProcessToJobObject`, then calls `ResumeThread` (prevents race where child spawns grandchild before job assignment!). Implements `is_pid_alive(pid)` via `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `GetExitCodeProcess == STILL_ACTIVE`.
- `env.rs`: builds full redirected map, injects mirror URLs for `MirrorPreset::China` (e.g., Tsinghua PyPI / npmmirror), detects Windows WinINET proxy via `WinHttpGetIEProxyConfigForCurrentUser` when `settings.inherit_system_proxy == true`, and always sets `NO_PROXY=127.0.0.1,localhost,.kiln.local`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p kiln-sandbox`
Expected: PASS (all 4 tests, including real Windows grandchild kill and Python shim!).

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml shims/python/sitecustomize.py crates/kiln-sandbox
git commit -m "feat(sandbox): add SandboxDriver trait, EnvBuilder, Python shim, JobObjectGuard and PortBroker"
```

---

### Task 5: Portable Runtime Manager & `WinUserlandSandbox` Implementation (`kiln-sandbox::runtime`)

**Files:**
- Create: `crates/kiln-sandbox/src/{runtime.rs,win_userland.rs}`
- Modify: `crates/kiln-sandbox/src/lib.rs`
- Test: `crates/kiln-sandbox/tests/runtime_manager.rs`

**Interfaces:**
- Consumes: Task 1 (`KilnRoot`, `MirrorPreset`, `RuntimeSpec`), Task 4 (`SandboxDriver`, `EnvBuilder`, `JobObjectGuard`, `PortBroker`)
- Produces:
  - `RuntimeKind::{Uv, Node, Pnpm, MinGit}`
  - `RuntimeAsset { kind: RuntimeKind, version: String, urls_global: Vec<String>, urls_china: Vec<String>, sha256: String, archive_type: ArchiveType, binary_rel_path: String }`
  - `RuntimeCatalog::default_windows_x64() -> Self`
  - `RuntimeManager::new(root: KilnRoot, catalog: RuntimeCatalog) -> Self`
  - `async fn RuntimeManager::ensure_runtime(&self, kind: RuntimeKind, mirror: MirrorPreset, progress: Option<ProgressSink>) -> Result<PathBuf, SandboxError>`
  - `RuntimeManager::status_all(&self) -> Vec<RuntimeStatus>`
  - `verify_same_volume_hardlink(store_dir: &Path, sandbox_dir: &Path) -> Result<(), SandboxError>`
  - `WinUserlandSandbox::new(root: KilnRoot, settings: Settings) -> Self` (implements `SandboxDriver`)

- [ ] **Step 1: Write failing tests in `crates/kiln-sandbox/tests/runtime_manager.rs`**

```rust
use axum::{http::StatusCode, routing::get, Router};
use kiln_core::{KilnRoot, MirrorPreset};
use kiln_sandbox::{
    verify_same_volume_hardlink, ArchiveType, RuntimeAsset, RuntimeCatalog, RuntimeKind,
    RuntimeManager,
};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

#[tokio::test]
async fn downloads_verifies_sha256_falls_back_on_mirror_and_rejects_corrupt_artifact() {
    let good_payload = b"fake-uv-binary-payload-v1".to_vec();
    let good_hash = sha256_hex(&good_payload);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let payload_clone = good_payload.clone();
    let app = Router::new()
        .route("/broken", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
        .route("/good.exe", get(move || async move { payload_clone.clone() }))
        .route("/corrupt.exe", get(|| async { b"tampered-bytes".to_vec() }));
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let root = KilnRoot::new(tmp.path().join("Kiln")).unwrap();
    root.ensure_layout().unwrap();

    // 1. Primary fails -> falls back to secondary -> SHA256 passes -> cached on 2nd call
    let catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Uv,
        version: "0.9.0".into(),
        urls_global: vec![
            format!("http://127.0.0.1:{port}/broken"),
            format!("http://127.0.0.1:{port}/good.exe"),
        ],
        urls_china: vec![format!("http://127.0.0.1:{port}/good.exe")],
        sha256: good_hash.clone(),
        archive_type: ArchiveType::RawBinary,
        binary_rel_path: "uv.exe".into(),
    }]);
    let mgr = RuntimeManager::new(root.clone(), catalog);
    let bin = mgr.ensure_runtime(RuntimeKind::Uv, MirrorPreset::Global, None).await.unwrap();
    assert!(bin.is_file());
    assert_eq!(std::fs::read(&bin).unwrap(), good_payload);

    // 2. Corrupt SHA256 is rejected and leaves no broken target binary
    let bad_catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Pnpm,
        version: "10.0.0".into(),
        urls_global: vec![format!("http://127.0.0.1:{port}/corrupt.exe")],
        urls_china: vec![],
        sha256: good_hash,
        archive_type: ArchiveType::RawBinary,
        binary_rel_path: "pnpm.exe".into(),
    }]);
    let bad_mgr = RuntimeManager::new(root.clone(), bad_catalog);
    assert!(bad_mgr.ensure_runtime(RuntimeKind::Pnpm, MirrorPreset::Global, None).await.is_err());
    assert!(!root.runtimes_dir().join("pnpm/pnpm.exe").exists());

    // 3. Same-volume NTFS hardlink verification without admin privileges
    let sb = root.sandbox_dir("hltest");
    std::fs::create_dir_all(&sb).unwrap();
    verify_same_volume_hardlink(&root.store_dir(), &sb).unwrap();

    srv.abort();
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kiln-sandbox --test runtime_manager`
Expected: FAIL with missing `RuntimeManager` / `verify_same_volume_hardlink`.

- [ ] **Step 3: Implement `crates/kiln-sandbox/src/runtime.rs` and `crates/kiln-sandbox/src/win_userland.rs`**

Implementation notes:
- `RuntimeManager::ensure_runtime`: checks if `<KilnRoot>/runtimes/<kind>/<binary_rel_path>` already exists with matching `.version` marker; otherwise tries candidate URLs in order (China list first when `MirrorPreset::China`, then Global fallback), streams to `<KilnRoot>/temp/dl-<uuid>`, verifies SHA256 via `sha2`, extracts `.zip` via `zip` crate (or moves raw binary) into a staging dir, and atomically renames into `<KilnRoot>/runtimes/<kind>/`.
- `verify_same_volume_hardlink`: creates a tiny probe file in `store_dir`, calls `std::fs::hard_link` into `sandbox_dir`, verifies both exist, and removes both probes cleanly.
- `WinUserlandSandbox`: implements `SandboxDriver` (`id() == "win-userland"`), wiring `RuntimeManager`, `EnvBuilder`, `JobObjectGuard`, and `PortBroker`, plus storing active `JobObjectGuard`s in an `Arc<Mutex<HashMap<SandboxHandleId, JobObjectGuard>>>`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p kiln-sandbox`
Expected: PASS (all tests across both test files).

- [ ] **Step 5: Commit**

```powershell
git add crates/kiln-sandbox
git commit -m "feat(sandbox): add RuntimeManager with SHA256/mirror fallback, hardlink probe and WinUserlandSandbox"
```

---

### Task 6: Shadow Git Safe Delta Rollback & 3-Bucket Data Backup (`kiln-snapshot`)

**Files:**
- Create: `crates/kiln-snapshot/Cargo.toml`
- Create: `crates/kiln-snapshot/src/{lib.rs,git.rs,backup.rs,rollback.rs}`
- Test: `crates/kiln-snapshot/tests/snapshot_safety.rs`

**Interfaces:**
- Consumes: `kiln_core::KilnManifest`
- Produces:
  - `SnapshotEngine::new(sandbox_dir: PathBuf, git_exe: PathBuf) -> Self`
  - `SnapshotEngine::init_or_sync(&self, manifest: &KilnManifest) -> Result<(), SnapshotError>`
  - `SnapshotEngine::commit_snapshot(&self, summary: &str) -> Result<SnapshotInfo, SnapshotError>`
  - `SnapshotEngine::tag_milestone(&self, tag: &str) -> Result<(), SnapshotError>`
  - `SnapshotEngine::list_snapshots(&self) -> Result<Vec<SnapshotInfo>, SnapshotError>`
  - `SnapshotEngine::backup_runtime_data(&self, rev_id: &str, manifest: &KilnManifest, max_bytes: u64) -> Result<DataBackupResult, SnapshotError>`
  - `SnapshotEngine::rollback(&self, target_rev: &str, manifest: &KilnManifest, restore_data: bool, uncommitted_ai_paths: &[PathBuf]) -> Result<RollbackReport, SnapshotError>`

- [ ] **Step 1: Add `crates/kiln-snapshot` to workspace `Cargo.toml` and write failing tests in `crates/kiln-snapshot/tests/snapshot_safety.rs`**

```rust
use kiln_core::KilnManifest;
use kiln_snapshot::SnapshotEngine;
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
    assert!(Command::new("git").args(["init"]).current_dir(&ws).status().unwrap().success());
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
    let backup = engine.backup_runtime_data(&snap1.rev, &manifest, 50 * 1024 * 1024).unwrap();
    assert!(backup.created);
    assert!(!backup.backup_dir.join("webview2/EBWebView/Default/Cache").exists());

    // AI edit v2: modifies src/app.js, adds src/broken.js, corrupts sample.db
    std::fs::write(ws.join("src/app.js"), "console.log('broken-v2');").unwrap();
    std::fs::write(ws.join("src/broken.js"), "throw new Error();").unwrap();
    let _snap2 = engine.commit_snapshot("AI added feature").unwrap();

    // Rollback CODE ONLY (restore_data = false)
    engine.rollback(&snap1.rev, &manifest, false, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("src/app.js")).unwrap(), "console.log('v1');");
    assert!(!ws.join("src/broken.js").exists(), "AI-added file must be removed");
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
    assert_eq!(std::fs::read_to_string(wv_ls.join("leveldb.dat")).unwrap(), "ls-user-data");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kiln-snapshot`
Expected: FAIL with missing `kiln_snapshot` items.

- [ ] **Step 3: Implement `crates/kiln-snapshot/src/{git.rs,backup.rs,rollback.rs,lib.rs}`**

Key implementation contract:
- All git commands run with `--git-dir=<sandbox>/.kiln/history.git --work-tree=<sandbox>/workspace` and fixed author env (`GIT_AUTHOR_NAME=AppKiln`, `GIT_COMMITTER_NAME=AppKiln`, `core.autocrlf=false`, `core.quotepath=false`) so Shadow Git works even when the user has never configured global git name/email!
- `init_or_sync`: initializes bare repo at `.kiln/history.git`, writes `.kiln/history.git/info/exclude` containing mandatory ignores (`node_modules/`, `.venv/`, `__pycache__/`, `dist/`, `.next/`, `.env`, `.env.*`, `.git/`, `**/.git/`) plus every pattern in `manifest.userdata_paths`. Note: seed files matching `userdataPaths` are kept excluded from Shadow Git (or marked `--skip-worktree` if tracked) so `git checkout` never overwrites user modifications!
- `backup_runtime_data`: computes combined byte size of `userdata/`, matched `workspace/<userdataPaths>` (expanding SQLite sibling `-wal`/`-shm` files), and `webview2/EBWebView/Default/{Local Storage,IndexedDB}`; skips gracefully with `created: false` if exceeding `max_bytes`; prunes oldest backups beyond 10 slots.
- `rollback`: saves safety commit first, queries `git diff --name-status <target>..HEAD`, deletes ONLY paths marked `A` (added after `<target>`) plus explicit `uncommitted_ai_paths`, runs `git checkout <target> -- .` (scoped to tracked files, NEVER `git clean -fd`), and restores 3-bucket backup only when `restore_data == true`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p kiln-snapshot`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml crates/kiln-snapshot
git commit -m "feat(snapshot): add Shadow Git safe delta rollback and 3-bucket runtime data backup"
```

---

### Task 7: On-Demand Headless Daemon (`appkilnd`) & Zero-Flash Launcher (`appkiln-launcher`)

**Files:**
- Create: `apps/appkilnd/{Cargo.toml,src/main.rs,src/daemon.rs}`
- Create: `apps/appkiln-launcher/{Cargo.toml,build.rs,app.manifest,src/main.rs}`
- Test: `apps/appkilnd/tests/daemon_lifecycle.rs`

**Interfaces:**
- Consumes: `kiln_core`, `kiln_ipc`, `kiln_gateway`, `kiln_sandbox`, `kiln_snapshot`
- Produces:
  - `appkilnd.exe` CLI flags: `[--pipe <name>] [--kiln-root <dir>] [--idle-secs <n>]`
  - `appkiln-launcher.exe` CLI flags: `[--app <id>] [--studio] [--pipe <name>] [--daemon-bin <path>] [--ping-only]`
  - RPC methods handled by `appkilnd`: `ping`, `get_status`, `get_settings`, `update_settings`, `set_kiln_root`, `set_secret`, `list_secret_keys`, `runtime_status`, `list_apps`, `register_route`, `register_client`, `unregister_client`, `shutdown`

- [ ] **Step 1: Add `apps/appkilnd` and `apps/appkiln-launcher` to workspace `Cargo.toml` and write failing integration test in `apps/appkilnd/tests/daemon_lifecycle.rs`**

```rust
use kiln_ipc::IpcClient;
use serde_json::json;
use std::process::Command;
use std::time::Duration;

#[tokio::test]
async fn launcher_auto_spawns_daemon_serves_rpc_and_gateway_then_exits_when_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Kiln");
    let pipe = format!(r"\\.\pipe\appkilnd-lifecycle-{}", uuid::Uuid::new_v4());
    let daemon_bin = env!("CARGO_BIN_EXE_appkilnd");
    let launcher_bin = std::path::PathBuf::from(daemon_bin).with_file_name("appkiln-launcher.exe");

    // 1. Run launcher --ping-only against non-running pipe -> must silently spawn appkilnd
    let out = Command::new(&launcher_bin)
        .args([
            "--pipe", &pipe,
            "--daemon-bin", daemon_bin,
            "--kiln-root", &root.to_string_lossy(),
            "--idle-secs", "2",
            "--ping-only",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "launcher stderr: {}", String::from_utf8_lossy(&out.stderr));

    // 2. Connect directly, verify status & live PAC endpoint
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3)).await.unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let pac_url = status["pac_url"].as_str().unwrap();
    let pac = reqwest::get(pac_url).await.unwrap().text().await.unwrap();
    assert!(pac.contains(".kiln.local"));
    drop(client);

    // 3. With zero active clients/apps, daemon must auto-exit shortly after 2s idle timeout
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!kiln_sandbox::is_pid_alive(daemon_pid), "daemon pid {daemon_pid} did not auto-exit");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p appkilnd`
Expected: FAIL because `appkilnd` / `appkiln-launcher` binaries are not implemented yet.

- [ ] **Step 3: Implement `apps/appkilnd` and `apps/appkiln-launcher`**

Key details:
- `appkilnd`: starts `GatewayServer`, opens `RegistryDb` (if `KilnRoot` is configured; still starts cleanly in unconfigured state so First-Run Onboarding Wizard in Studio can set `KilnRoot` via `set_kiln_root` RPC!), serves Named Pipe RPC, and runs an idle watchdog task checking `active_clients == 0 && running_apps.is_empty() && !tray_keep_alive` every 250ms, triggering `CancellationToken` after `idle_exit_secs`.
- `appkiln-launcher`: `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` + `app.manifest` with `<longPathAware>true</longPathAware>`. Spawns `appkilnd.exe` with `CREATE_NO_WINDOW | DETACHED_PROCESS` if initial pipe connect returns `NotFound`, retries up to 5s, sends RPC, and exits `0`.

- [ ] **Step 4: Build launcher + run daemon lifecycle test**

Run: `cargo build -p appkiln-launcher; cargo test -p appkilnd`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml apps/appkilnd apps/appkiln-launcher
git commit -m "feat(daemon): add on-demand appkilnd with idle auto-exit and zero-flash appkiln-launcher"
```

---

### Task 8: Standalone WebView2 Window Shell (`kiln-window` + `appkiln-runner`) with Cross-Restart `localStorage` Proof

**Files:**
- Create: `crates/kiln-window/{Cargo.toml,src/lib.rs,src/aumid.rs,src/bridge.rs}`
- Create: `apps/appkiln-runner/{Cargo.toml,build.rs,app.manifest,src/main.rs}`
- Test: `crates/kiln-window/tests/aumid.rs`
- Test: `apps/appkiln-runner/tests/webview2_origin_persistence.rs`

**Interfaces:**
- Consumes: `kiln_gateway` (in integration test)
- Produces:
  - `kiln_window::app_aumid(app_id: &str) -> String` (`AppKiln.App.<app_id>`)
  - `kiln_window::set_process_aumid(app_id: &str) -> Result<String, WindowError>`
  - `kiln_window::get_process_aumid() -> Result<String, WindowError>`
  - `kiln_window::WindowBridge` trait (`mode`, `focus`, `capture_png`, `close`)
  - `appkiln-runner.exe` CLI flags: `--mode web --app-id <id> --title <title> --url <url> --user-data-dir <dir> --pac-url <pac> [--icon <ico>] [--smoke-script <js> --smoke-output <file>]`

- [ ] **Step 1: Add `crates/kiln-window` and `apps/appkiln-runner` to workspace `Cargo.toml` and write failing tests**

`crates/kiln-window/tests/aumid.rs`:
```rust
use kiln_window::{app_aumid, get_process_aumid, set_process_aumid};

#[test]
fn sets_and_reads_explicit_process_app_user_model_id() {
    let expected = app_aumid("a1b2c3d4");
    assert_eq!(expected, "AppKiln.App.a1b2c3d4");
    set_process_aumid("a1b2c3d4").unwrap();
    assert_eq!(get_process_aumid().unwrap(), expected);
}
```

`apps/appkiln-runner/tests/webview2_origin_persistence.rs`:
```rust
use kiln_gateway::{GatewayServer, UpstreamTarget};
use std::process::Command;

#[tokio::test]
async fn webview2_preserves_local_storage_across_gateway_and_port_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let static_dir = tmp.path().join("site");
    let wv_data = tmp.path().join("webview2");
    std::fs::create_dir_all(&static_dir).unwrap();
    std::fs::write(static_dir.join("index.html"), "<!doctype html><html><body>ok</body></html>").unwrap();

    let runner_bin = env!("CARGO_BIN_EXE_appkiln-runner");

    // Run 1 on Gateway #1 (random port A): write localStorage key on http://persist1.kiln.local/
    let gw1 = GatewayServer::start().await.unwrap();
    let port1 = gw1.port();
    gw1.set_route("persist1", UpstreamTarget::StaticDir { path: static_dir.clone() });
    let out1 = tmp.path().join("run1.txt");
    let st1 = Command::new(runner_bin)
        .args([
            "--mode", "web",
            "--app-id", "persist1",
            "--title", "Persist Test",
            "--url", &GatewayServer::app_origin("persist1"),
            "--user-data-dir", &wv_data.to_string_lossy(),
            "--pac-url", &gw1.pac_url(),
            "--smoke-script", "localStorage.setItem('kiln_k', 'clay-42'); window.ipc.postMessage(location.origin + '|' + localStorage.getItem('kiln_k'));",
            "--smoke-output", &out1.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(st1.success());
    assert_eq!(std::fs::read_to_string(&out1).unwrap().trim(), "http://persist1.kiln.local|clay-42");
    gw1.shutdown().await;

    // Run 2 on Gateway #2 (different port B): verify localStorage survived!
    let gw2 = GatewayServer::start().await.unwrap();
    assert_ne!(port1, gw2.port());
    gw2.set_route("persist1", UpstreamTarget::StaticDir { path: static_dir });
    let out2 = tmp.path().join("run2.txt");
    let st2 = Command::new(runner_bin)
        .args([
            "--mode", "web",
            "--app-id", "persist1",
            "--title", "Persist Test",
            "--url", &GatewayServer::app_origin("persist1"),
            "--user-data-dir", &wv_data.to_string_lossy(),
            "--pac-url", &gw2.pac_url(),
            "--smoke-script", "window.ipc.postMessage(location.origin + '|' + localStorage.getItem('kiln_k'));",
            "--smoke-output", &out2.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(st2.success());
    assert_eq!(std::fs::read_to_string(&out2).unwrap().trim(), "http://persist1.kiln.local|clay-42");
    gw2.shutdown().await;
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kiln-window; cargo test -p appkiln-runner`
Expected: FAIL with missing items.

- [ ] **Step 3: Implement `crates/kiln-window` and `apps/appkiln-runner`**

Implementation notes:
- `aumid.rs`: wraps `SetCurrentProcessExplicitAppUserModelID` and `GetCurrentProcessExplicitAppUserModelID` (`CoTaskMemFree` cleanup) from `windows::Win32::UI::Shell`.
- `appkiln-runner/src/main.rs`:
  1. Calls `set_process_aumid(&args.app_id)` BEFORE `EventLoop::new()`.
  2. Creates `wry::WebContext::new(Some(args.user_data_dir))` and passes `with_additional_browser_args(&format!("--proxy-pac-url={}", args.pac_url))` (using `wry::WebViewBuilderExtWindows`).
  3. Loads optional `.ico` into window icon.
  4. When `--smoke-script` & `--smoke-output` are set, creates window hidden (`with_visible(false)`), attaches `with_ipc_handler` (exposing `window.ipc.postMessage`), runs `--smoke-script` on `on_page_load_finished`, writes the IPC message to `--smoke-output`, and exits event loop cleanly (with a 15s watchdog timeout so CI never hangs).
  5. Embeds `app.manifest` with `<longPathAware>true</longPathAware>` and `<dpiAwareness>PerMonitorV2</dpiAwareness>`.

- [ ] **Step 4: Run tests to verify real WebView2 cross-restart `localStorage` persistence passes**

Run: `cargo test -p kiln-window; cargo test -p appkiln-runner`
Expected: PASS on real Windows WebView2!

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml crates/kiln-window apps/appkiln-runner
git commit -m "feat(window): add kiln-window AUMID/WindowBridge and standalone WebView2 appkiln-runner"
```

---

### Task 9: Tauri v2 Studio Shell & Bilingual React UI (`apps/web-ui` + `apps/appkiln-studio`)

**Files:**
- Create: `apps/web-ui/{package.json,vite.config.ts,tsconfig.json,vitest.config.ts,index.html}`
- Create: `apps/web-ui/src/{main.tsx,App.tsx,index.css,lib/kilnApi.ts}`
- Create: `apps/web-ui/src/i18n/{index.ts,locales/zh-CN.json,locales/en.json}`
- Create: `apps/web-ui/src/pages/{OnboardingWizard.tsx,StudioDashboard.tsx}`
- Create: `apps/web-ui/src/__tests__/i18n_and_validation.test.ts`
- Create: `apps/appkiln-studio/{Cargo.toml,build.rs,tauri.conf.json,capabilities/default.json,icons/,src/main.rs,src/commands.rs}`

**Interfaces:**
- Consumes: `kiln_core`, `kiln_ipc`, `appkilnd` RPCs
- Produces:
  - Tauri commands exposed to `apps/web-ui`: `get_daemon_status`, `suggest_kiln_root`, `validate_kiln_root`, `configure_kiln_root`, `get_settings`, `save_settings`, `save_byok_secret`, `list_runtime_status`, `launch_m0_demo_window`
  - React routes: `/studio` (Onboarding Wizard if `kiln_root` unset, else Studio Dashboard) and `/companion` (placeholder shell ready for M2)

- [ ] **Step 1: Scaffold `apps/web-ui` with pnpm (`react`, `react-dom`, `i18next`, `react-i18next`, `@tauri-apps/api`, `tailwindcss`, `vite`, `vitest`, `@tauri-apps/cli`) and write failing frontend unit tests in `apps/web-ui/src/__tests__/i18n_and_validation.test.ts`**

```ts
import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import { isValidAsciiRootPath } from "../lib/kilnApi";

function collectKeys(obj: Record<string, unknown>, prefix = ""): string[] {
  return Object.entries(obj).flatMap(([k, v]) => {
    const key = prefix ? `${prefix}.${k}` : k;
    return v && typeof v === "object" && !Array.isArray(v)
      ? collectKeys(v as Record<string, unknown>, key)
      : [key];
  });
}

describe("i18n bilingual parity", () => {
  it("keeps zh-CN and en translation keys strictly identical", () => {
    expect(collectKeys(zhCN).sort()).toEqual(collectKeys(en).sort());
  });
});

describe("KilnRoot client-side ASCII validation", () => {
  it("rejects Chinese characters and spaces, accepts short ASCII paths", () => {
    expect(isValidAsciiRootPath("D:\\软陶\\AppKiln")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App Kiln")).toBe(false);
    expect(isValidAsciiRootPath("D:\\AppKiln")).toBe(true);
  });
});
```

- [ ] **Step 2: Run frontend tests to verify they fail**

Run: `pnpm --dir apps/web-ui install; pnpm --dir apps/web-ui test`
Expected: FAIL because locale files and `kilnApi.ts` do not exist yet.

- [ ] **Step 3: Implement `apps/web-ui` (i18n, `OnboardingWizard`, `StudioDashboard`) and `apps/appkiln-studio` (Tauri v2 shell connecting to `appkilnd` via `kiln-ipc`)**

Key behaviors to implement:
- `apps/appkiln-studio`: on startup ensures `appkilnd` is running (spawning sibling `appkilnd.exe` silently if needed), registers itself as an active IPC client (`register_client` / `unregister_client` on exit), and bridges Tauri commands to `appkilnd` Named Pipe RPCs.
- `OnboardingWizard.tsx`: Step 1 — `KilnRoot` drive/path confirmation with live ASCII validation; Step 2 — Mirror preset (`Global` / `China Mirrors`) + system proxy toggle; Step 3 — Optional initial BYOK API Key (OpenAI-compatible / Anthropic / Gemini) saved via DPAPI `save_byok_secret`.
- `StudioDashboard.tsx`: Displays live `appkilnd` PID, `kiln-gateway` port, `KilnRoot`, runtime availability cards (`uv`, `node`, `pnpm`, `git`), instant `中文 / English` switcher, and a **"Launch M0 Verification Window"** button that spawns a real `appkiln-runner` window pointing to `http://m0demo.kiln.local/` proving the full M0 stack end-to-end.

- [ ] **Step 4: Run full frontend & full Cargo workspace verification**

Run:
```powershell
pnpm --dir apps/web-ui test
pnpm --dir apps/web-ui build
cargo test --workspace
cargo build --workspace
```
Expected: All Vitest tests PASS, Vite production build succeeds, all Rust workspace tests PASS, and all 4 binaries (`appkilnd.exe`, `appkiln-launcher.exe`, `appkiln-runner.exe`, `appkiln-studio.exe`) compile cleanly!

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml apps/web-ui apps/appkiln-studio
git commit -m "feat(studio): add Tauri v2 Studio shell and bilingual React onboarding/dashboard UI"
```

---

## M0 Completion Gate

M0 is complete only when all of the following succeed cleanly on this Windows machine:
1. `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build` -> exit 0
2. `cargo test --workspace` -> all unit & integration tests pass (including DPAPI ciphertext check, Named Pipe SID DACL check, Gateway Host-rewrite + WebSocket + Static-to-Dev swap, Job Object grandchild process termination, Python `sitecustomize.py` shim, Shadow Git safe rollback preserving `.git`/seed DB/unlisted user files, `appkilnd` auto-spawn + idle auto-exit, and real WebView2 cross-restart `localStorage` persistence)
3. `cargo build --workspace` -> builds `appkilnd.exe`, `appkiln-launcher.exe`, `appkiln-runner.exe`, and `appkiln-studio.exe` cleanly with zero warnings/errors.
