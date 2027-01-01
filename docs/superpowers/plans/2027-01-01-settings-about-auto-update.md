# Settings「关于」页与双渠道自动更新 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在「设置」侧栏新增「关于」页签，落地基于 GitHub Releases API 的正式版（Stable）/ 预览版（Preview）双渠道自动检查、安全校验下载、NSIS 无缝覆盖升级、一键复制脱敏诊断信息、快捷外链/目录打开及温和的跨页面更新提醒。

**Architecture:** 由 `kiln-core` 持久化更新偏好（`autoUpdateEnabled`、`updateChannel`、`skippedUpdateVersion`），`kiln-host::updater` 实现零新增第三方依赖的 SemVer 解析、GitHub Releases 双渠道筛选、`asset.digest` + 直连 `SHA256SUMS.txt` 校验、流式代理/直连下载与受限 `CreateProcessW` 拉起 NSIS；`appkilnd` 作为单一状态协调者管理后台定时检查、6 个更新 JSON-RPC 与防数据损坏的硬阻塞/优雅停服；`appkiln-studio` 提供 Tauri 命令桥接、严格白名单外链/目录打开与升级退出衔接；`apps/web-ui` 拆出独立 `AboutSettingsSection` 与纯函数模块并接入顶栏/侧栏/主页温和提醒。

**Tech Stack:** Rust (`kiln-core`, `kiln-host`, `kiln-sandbox`, `appkilnd`, `appkiln-studio`, `reqwest 0.12`, `sha2 0.10`, `tokio`, `windows 0.58`), TypeScript + React 19 + Tailwind CSS v4 + i18next + Vitest.

**Spec:** [2027-01-01-settings-about-auto-update-design.md](../specs/2027-01-01-settings-about-auto-update-design.md)

## Global Constraints

- 目标平台：Windows 10 1903+ / Windows 11 x64，全程零管理员权限（适配 NSIS `currentUser` 与 `NSIS_HOOK_PREINSTALL`）。
- 零新外部依赖：Rust 端仅复用 workspace 既有 crate 版本（`reqwest 0.12 (native-tls)`、`sha2 0.10`、`tokio`、`tokio-util`、`windows 0.58`、dev-dep `axum 0.8`）；前端不新增任何 npm 包。
- 所有 JSON 文件读取必须先剥离可选前导 UTF-8 BOM（`\u{feff}`）。
- `apps/web-ui/src/i18n/locales/zh-CN.json` 与 `en.json` 必须保持严格键对齐且无空值叶节点。
- 保持 `scripts/build-nsis.ps1` 与 `apps/appkiln-studio/nsis/hooks.nsh` 既有行为不变。
- Git 提交严格遵循仓库约定：`Conventional Commits + 中文主题`（`<type>(<scope>): <中文简明描述>`），禁止英文提交主题。

## Review Focus

- **代理返回 HTTP 200 HTML 报错页**：镜像代理常以 HTTP 200 返回 HTML/文本页而非 `.exe`；更新器必须通过 PE `MZ` 头 + 最小体积校验拒绝并清理 `.part`，并自动回退到 GitHub 直连地址（Task 2 测试钉死）。
- **GitHub 资产文件名空格转点号与多条目歧义**：GitHub Releases 上传 `AppKiln Studio_0.2.0_x64-setup.exe` 会自动变为 `AppKiln.Studio_0.2.0_x64-setup.exe`，而 `SHA256SUMS.txt` 保留空格；解析器必须优先精确匹配、再无歧义空格转点号回退，并在命中多条时 fail-closed（Task 2 测试钉死）。
- **下载中途切换更新渠道**：用户从 `preview` 切到 `stable`（或反之）时若正在下载旧渠道包，守护进程必须取消旧下载、清理 `.part`、清空旧渠道缓存与 ETag，不能让旧下载回调覆盖新渠道状态（Task 3 测试钉死）。
- **变更型后台操作期间强制更新**：即使传入 `allowStopRunningApps: true`，只要 Disk Saver、导入/装配、Companion、Studio Assistant 或固化安装/卸载任一活跃，`install_downloaded_update` 必须硬拒绝，不得拉起安装包或中止后台写操作（Task 3 测试钉死）。
- **外部链接与安装包定位的路径/域名越界**：`open_external_url` 必须拒绝非 `https://github.com/plumbauris/AppKiln` 前缀的任何 URL（含 `javascript:`、`file://`、相似前缀 `https://github.com/plumbauris/AppKiln-evil`）；`reveal_update_installer` 必须拒绝 `<KilnRoot>/temp/updates/` 之外的路径或符号链接/重解析点（Task 4 测试钉死）。

---

### Task 1: `kiln-core` 更新配置模型与向后兼容

**Files:**
- Modify: `crates/kiln-core/src/settings.rs`
- Modify: `crates/kiln-core/src/lib.rs`
- Test: `crates/kiln-core/src/settings.rs` (`mod tests`)

**Interfaces:**
- Consumes: `KilnCoreError::InvalidSetting`、`Settings::load_or_default`、`Settings::save`
- Produces:
  - `kiln_core::UpdateChannel`（`Stable` / `Preview`，`#[serde(rename_all = "snake_case")]`，默认 `Stable`）
  - `Settings` 新增字段（`#[serde(default, rename_all = "camelCase")]`）：
    - `pub auto_update_enabled: bool`（默认 `true`）
    - `pub update_channel: UpdateChannel`（默认 `UpdateChannel::Stable`）
    - `pub skipped_update_version: Option<String>`（默认 `None`）
  - `pub fn normalize_skipped_update_version(raw: Option<&str>) -> Result<Option<String>, KilnCoreError>`（导出于 `kiln_core` 根模块）

- [ ] **Step 1: 在 `crates/kiln-core/src/settings.rs` 编写失败测试**

在 `mod tests` 中新增两个测试函数：
- `v01_settings_json_defaults_update_fields_with_and_without_bom`：解析不含更新字段（带/不带 `\u{feff}`）的旧 JSON，断言 `auto_update_enabled == true`、`update_channel == UpdateChannel::Stable`、`skipped_update_version == None`，以及带 `"autoUpdateEnabled": false, "updateChannel": "preview", "skippedUpdateVersion": "0.2.0-beta.1"` 的往返序列化。
- `normalize_skipped_update_version_validates_and_trims`：断言 `None` / `Some("   ")` 返回 `Ok(None)`，`Some(" v0.2.0-beta.1 ")` 返回 `Ok(Some("v0.2.0-beta.1"))`，超 64 字符或含 `\n` / `\0` 控制字符返回 `Err(KilnCoreError::InvalidSetting(_))`。

- [ ] **Step 2: 运行测试验证其因未定义符号失败**

Run: `cargo test -p kiln-core settings::tests`
Expected: FAIL（`UpdateChannel` / `normalize_skipped_update_version` 未定义）。

- [ ] **Step 3: 实现 `UpdateChannel`、`Settings` 字段与 `normalize_skipped_update_version` 并重新导出**

在 `crates/kiln-core/src/settings.rs` 新增 `UpdateChannel`、`Settings` 三个字段及默认值（`true`、`UpdateChannel::Stable`、`None`）、`normalize_skipped_update_version`（裁剪空白、空串归 `None`、长度 `<= 64`、禁止 `char::is_control`），在 `Settings::load_or_default` 中规范化非法 `skipped_update_version` 为 `None`（不阻断旧文件读取），并在 `crates/kiln-core/src/lib.rs` 导出 `UpdateChannel` 与 `normalize_skipped_update_version`。

- [ ] **Step 4: 运行 `kiln-core` 测试验证通过**

Run: `cargo test -p kiln-core`
Expected: PASS（0 失败，0 警告）。

- [ ] **Step 5: 提交 Task 1**

```bash
git add crates/kiln-core/src/settings.rs crates/kiln-core/src/lib.rs
git commit -m "feat(core): 新增自动更新开关、更新渠道与跳过版本配置模型"
```

---

### Task 2: `kiln-host::updater` 核心更新引擎

**Files:**
- Modify: `crates/kiln-host/Cargo.toml`（仅复用 workspace 已有版本的 `reqwest`、`sha2`、`tokio`、`tokio-util`；`[dev-dependencies]` 复用 `axum = "0.8"`）
- Create: `crates/kiln-host/src/updater.rs`
- Modify: `crates/kiln-host/src/lib.rs`（导出 `pub mod updater;` 及公开类型/函数，并新增 `HostError::Update(String)`）
- Test: `crates/kiln-host/tests/updater_flow.rs`

**Interfaces:**
- Consumes: `kiln_core::{KilnRoot, MirrorConfig, MirrorPreset, Settings, UpdateChannel}`、`kiln_sandbox::apply_system_proxy_to_reqwest`、`crate::is_reparse_or_symlink`、`crate::write_atomic`
- Produces（导出于 `kiln_host` 根模块）：
  - `pub const DEFAULT_GITHUB_REPO_OWNER: &str = "plumbauris";`
  - `pub const DEFAULT_GITHUB_REPO_NAME: &str = "AppKiln";`
  - `pub const DEFAULT_RELEASES_API_URL: &str = "https://api.github.com/repos/plumbauris/AppKiln/releases?per_page=20";`
  - `pub struct AppSemVer`（实现 `Ord` / `PartialOrd` / `Display` / `FromStr`）
  - `pub enum ChecksumStatus { Verified, Unavailable }`（`#[serde(rename_all = "snake_case")]`）
  - `pub struct InstallerAssetInfo { pub name: String, pub download_url: String, pub size_bytes: u64, pub api_sha256: Option<String>, pub checksum_asset_url: Option<String>, pub has_checksum_anchor: bool }`
  - `pub struct ReleaseCandidate { pub version: String, pub tag_name: String, pub name: String, pub notes: String, pub published_at: Option<String>, pub html_url: String, pub is_prerelease: bool, pub installer_asset: Option<InstallerAssetInfo> }`
  - `pub struct UpdateCheckOutcome { pub candidate: Option<ReleaseCandidate>, pub etag: Option<String>, pub not_modified: bool, pub no_releases_for_channel: bool }`
  - `pub struct UpdateDownloadProgress { pub downloaded_bytes: u64, pub total_bytes: Option<u64>, pub percent: Option<f32> }`
  - `pub struct DownloadedUpdateRecord { pub version: String, pub channel: UpdateChannel, pub asset_name: String, pub file_path: String, pub file_size_bytes: u64, pub sha256: String, pub checksum_status: ChecksumStatus }`
  - `pub struct UpdateSourceConfig { pub releases_api_url: String, pub allow_loopback_http: bool, pub min_installer_bytes: u64 }`（含 `Default` 指向官方源、`allow_loopback_http = false`、`min_installer_bytes = 100 * 1024`）
  - `pub async fn check_github_releases(current_version: &str, channel: UpdateChannel, settings: &Settings, cached_etag: Option<&str>, source: &UpdateSourceConfig) -> Result<UpdateCheckOutcome, HostError>`
  - `pub fn parse_sha256sums_for_asset(content: &str, asset_name: &str) -> Result<Option<String>, HostError>`
  - `pub fn build_installer_download_urls(asset: &InstallerAssetInfo, mirror_preset: MirrorPreset, mirror_config: &MirrorConfig, allow_loopback_http: bool) -> Result<Vec<String>, HostError>`
  - `pub async fn download_and_verify_installer(root: &KilnRoot, channel: UpdateChannel, release: &ReleaseCandidate, settings: &Settings, source: &UpdateSourceConfig, cancel: CancellationToken, on_progress: Arc<dyn Fn(UpdateDownloadProgress) + Send + Sync>) -> Result<DownloadedUpdateRecord, HostError>`
  - `pub fn load_verified_cached_installer(root: &KilnRoot, version: &str, channel: UpdateChannel, min_installer_bytes: u64) -> Option<DownloadedUpdateRecord>`
  - `pub fn verify_and_launch_installer(root: &KilnRoot, record: &DownloadedUpdateRecord, min_installer_bytes: u64) -> Result<PathBuf, HostError>`（独立抽 `verify_downloaded_installer_on_disk` 便于单测无 GUI 弹窗验证）
  - `pub fn updates_root_dir(root: &KilnRoot) -> PathBuf`（`<KilnRoot>/temp/updates`）

- [ ] **Step 1: 在 `crates/kiln-host/Cargo.toml` 声明复用依赖，并编写 `crates/kiln-host/tests/updater_flow.rs` 失败测试**

覆盖以下测试点：
1. `semver_parses_and_orders_prerelease_and_build_metadata`：`v0.1.0 < 0.2.0-alpha.1 < 0.2.0-beta.2 < 0.2.0-beta.10 < 0.2.0-rc.1 < 0.2.0 == 0.2.0+win64`，非法 tag 解析报错。
2. `channel_filtering_etag_304_and_empty_or_404_releases`：使用本地 `axum` 服务：
   - 混合 `draft`、`0.2.0-beta.2`（prerelease）、`0.1.5`（stable）、`0.1.0`（stable）：`Stable` 选 `0.1.5`，`Preview` 选 `0.2.0-beta.2`；当新增 `0.2.0` 正式版时，`Preview` 也选 `0.2.0`；
   - 携带 `If-None-Match` 返回 `304` 时返回 `not_modified: true`；
   - 返回 `[]` 或 `404` 时返回 `Ok(UpdateCheckOutcome { candidate: None, no_releases_for_channel: true, .. })`。
3. `sha256sums_parser_handles_exact_space_to_dot_and_fails_closed_on_ambiguity`（Review Focus）：
   - 精确匹配 `AppKiln.Studio_0.2.0_x64-setup.exe`；
   - `SHA256SUMS.txt` 含 `AppKiln Studio_0.2.0_x64-setup.exe` 时自动回退匹配 `AppKiln.Studio_0.2.0_x64-setup.exe`；
   - 当存在两条规范化后同名条目时返回 `Err`（fail-closed）；
   - 带 `*` 二进制标记与 UTF-8 BOM 可正常解析。
4. `download_url_policy_gates_proxy_by_preset_and_checksum_anchor`：
   - `MirrorPreset::Global` 即使有 `githubProxyPrefix` 也仅返回直连 URL；
   - `MirrorPreset::China` / `Custom` 且 `has_checksum_anchor == true` 时返回 `[proxied, direct]`；
   - `has_checksum_anchor == false` 时即使在 `China`/`Custom` 也仅返回直连 URL；
   - 非白名单域名或 `http://`（在 `allow_loopback_http = false` 时）报错。
5. `download_rejects_html_200_proxy_error_falls_back_to_direct_and_verifies_digest`（Review Focus）：
   - 本地 `axum` 模拟 proxy 路由返回 HTTP 200 HTML 页、direct 路由返回合法 `MZ` + 填充字节，断言自动拒绝 HTML、不残留 `.part`、自动回退直连并校验 `asset.digest` 成功（`ChecksumStatus::Verified`）且写入 sidecar。
6. `download_fails_closed_on_hash_mismatch_and_cleans_part_on_cancel`：
   - 篡改的 `asset.digest` 或 `SHA256SUMS.txt` 与 `asset.digest` 冲突 → 返回错误且无残留 `.part`/`.exe`；
   - 慢速流响应触发 `cancel.cancel()` → 返回取消错误且删除 `.part`。
7. `verify_downloaded_installer_on_disk_rejects_escape_and_tampered_file`：
   - 篡改已落地 `.exe` 后校验失败；指向 `<KilnRoot>/temp/updates/` 之外的路径返回 `HostError::PathEscape`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p kiln-host --test updater_flow`
Expected: FAIL（`updater` 模块未定义）。

- [ ] **Step 3: 实现 `crates/kiln-host/src/updater.rs` 并在 `crates/kiln-host/src/lib.rs` 导出**

关键实现约束：
- `reqwest::Client::builder()` 复用 `kiln_sandbox::apply_system_proxy_to_reqwest(builder, settings.inherit_system_proxy)`，配置 `connect_timeout(15s)`、`timeout(30s)`（元信息与 `SHA256SUMS`）及流式下载每 chunk 读超时（60s），禁用重定向到非白名单主机（自定义 `reqwest::redirect::Policy` 或验证最终 URL 主机）。
- `SHA256SUMS.txt` 严格只使用原始直连 URL 获取（绝不拼接 `githubProxyPrefix`）；`asset.digest` 仅接受 `"sha256:<64-hex>"` 前缀。
- 目标路径使用安全目录名/文件名清理（禁止 `..`、路径分隔符、冒号、控制字符，仅保留 `[A-Za-z0-9._-]`），写入 `<file>.part` 并在成功后原子重命名，sidecar 写 `<file>.meta.json`（使用 `write_atomic`）。
- `verify_and_launch_installer` 在验证路径边界（无重解析点）+ PE `MZ` + 最小体积 + SHA-256 一致后，通过 Win32 `CreateProcessW`（`CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS`，显式传 `lpApplicationName`）独立拉起，不经过 `cmd.exe` 或 shell。

- [ ] **Step 4: 运行 `kiln-host` 全量测试验证通过**

Run: `cargo test -p kiln-host`
Expected: PASS（含新增 `updater_flow` 全部用例，0 失败，0 警告）。

- [ ] **Step 5: 提交 Task 2**

```bash
git add crates/kiln-host/Cargo.toml crates/kiln-host/src/lib.rs crates/kiln-host/src/updater.rs crates/kiln-host/tests/updater_flow.rs
git commit -m "feat(host): 实现基于 GitHub Releases 的双渠道更新检查、校验下载与安全拉起引擎"
```

---

### Task 3: `appkilnd` 更新协调器、后台定时检查与 6 个 JSON-RPC 接口

**Files:**
- Create: `apps/appkilnd/src/updater.rs`
- Modify: `apps/appkilnd/src/main.rs`（注册 `mod updater;`）
- Modify: `apps/appkilnd/src/daemon.rs`（持有 `Arc<UpdateCoordinator>`、路由 6 个 RPC、`update_settings` 联动渠道切换与自动更新开关、启动后台检查协程、`disk_saver` 协同保护）
- Test: `apps/appkilnd/src/updater.rs` (`mod tests`) 与 `apps/appkilnd/src/daemon.rs` (`mod tests`)

**Interfaces:**
- Consumes: Task 1 (`Settings` 更新字段、`UpdateChannel`、`normalize_skipped_update_version`)、Task 2 (`kiln_host::updater::*`)、`DaemonHandler`（`disk_saver_gate`、`in_flight_imports`、`in_flight_host_ops`、`jobs`、`companion`、`studio_assistant`、`supervisor`、`shutdown_token`）
- Produces（JSON-RPC 方法，挂在 `DaemonHandler`）：
  1. `get_update_state` (`{}`) -> `UpdateStateSnapshot`
  2. `check_for_updates` (`{ "force"?: bool }`) -> `UpdateStateSnapshot`
  3. `download_update` (`{}`) -> `UpdateStateSnapshot`
  4. `cancel_update_download` (`{}`) -> `UpdateStateSnapshot`
  5. `install_downloaded_update` (`{ "allowStopRunningApps"?: bool }`) -> `{ "launched": true, "installerPath": string }`（或结构化错误码/消息：`RUNNING_APPS_CONFIRM_REQUIRED:<count>:<names>` 或硬阻塞错误）
  6. `skip_update_version` (`{ "version": string | null }`) -> `UpdateStateSnapshot`
  - 全部 `UpdateStateSnapshot` 字段名严格对齐设计文档 4.3 节 camelCase JSON 契约（`currentVersion`、`channel`、`autoUpdateEnabled`、`skippedVersion`、`status`、`noReleasesForChannel`、`lastCheckedAt`、`availableRelease`、`downloadProgress`、`downloadedUpdate`、`error`）。

- [ ] **Step 1: 在 `apps/appkilnd/src/updater.rs` 与 `daemon.rs` 编写失败测试**

覆盖以下测试点：
1. `update_coordinator_check_download_cancel_and_reuse_cached_installer`：本地 `axum` Mock Releases 服务，验证 `idle -> available -> downloading -> ready_to_install`、再次 `download_update` 复用已校验缓存、以及 `cancel_update_download` 回退 `available`。
2. `channel_switch_cancels_inflight_download_and_clears_stale_release`（Review Focus）：在慢速下载中途调用 `on_settings_updated` 切换 `UpdateChannel::Preview -> Stable`，断言旧下载任务被取消、`.part` 被删除、`availableRelease == None`、`etag == None`、`channel == Stable`，且旧下载回调无法写回新状态。
3. `install_downloaded_update_hard_blocks_mutating_ops_even_with_allow_stop`（Review Focus）：当 `in_flight_imports > 0`、`in_flight_host_ops > 0`、`jobs` 有活跃任务、`companion` 或 `studio_assistant` 活跃、或 `disk_saver_gate` 被写锁占用时，即使传 `allowStopRunningApps: true` 也必须硬拒绝。
4. `install_downloaded_update_requires_confirmation_when_running_apps_exist`：当无变更型操作但存在运行中受管应用时，`allowStopRunningApps: false` 返回带运行中应用信息的错误，不拉起安装包；无运行中应用时可校验通过。
5. `disk_saver_removal_reconciles_ready_to_install_back_to_available`：当 `<KilnRoot>/temp/updates/...` 文件被外部/Disk Saver 清除后，`get_update_state` 自动检测文件缺失并将 `ready_to_install` 回退为 `available`（并清空 `downloadedUpdate`）。

- [ ] **Step 2: 运行 `appkilnd` 单测确认失败**

Run: `cargo test -p appkilnd --bin appkilnd updater`
Expected: FAIL（`updater` 模块未定义）。

- [ ] **Step 3: 实现 `apps/appkilnd/src/updater.rs` 并接入 `daemon.rs`**

关键实现要点：
- `UpdateCoordinator` 维护世代号 `generation: u64`（渠道切换或取消时自增），所有异步检查/下载写回状态前校验 `generation` 一致，根治并发覆盖竞态。
- `UpdateSourceConfig` 默认官方源；仅在 `#[cfg(debug_assertions)]` 下读取可选环境变量 `APPKILN_UPDATE_API_BASE`（允许 `http://127.0.0.1:<port>/...` 用于实机 Mock 验证），release 构建忽略该变量。
- 后台自动检查协程：在 `DaemonHandler` 初始化或 `set_kiln_root` 后启动一次（监听 `shutdown_token`），首次延迟 8 秒，之后每 12 小时执行一次；仅在 `auto_update_enabled == true` 且距上次检查 `>= 10 分钟` 且当前为 `idle`/`up_to_date`/`error` 时静默触发，**不调用 `state.touch_activity()`**，保证守护进程闲时仍正常退出。
- `download_update` 在后台任务持有一份 `Arc<RwLock<()>>` (`disk_saver_gate.read_owned()`)，防止下载途中被 Disk Saver 删除 `temp/`。
- `install_downloaded_update`：先检查全部 6 类硬阻塞条件（`disk_saver_gate.try_read()`、`in_flight_imports > 0`、`in_flight_host_ops > 0`、`jobs.has_active_jobs()`、`companion.has_active_activity()`、`studio_assistant.is_busy()`），再检查 `supervisor.running_app_ids()` 与 `allowStopRunningApps`；确认后先调用 `verify_and_launch_installer` 拉起 NSIS，拉起成功后再调用 `supervisor.shutdown_all()` 并返回 `{ "launched": true, "installerPath": ... }`。
- `handle_update_settings`：规范化 `skipped_update_version`，并在保存成功后调用 `self.updater.on_settings_updated(&next)`；若 `next.update_channel != prev_channel` 则触发取消旧下载 + 清空旧缓存。

- [ ] **Step 4: 运行 `appkilnd` 单元测试验证通过**

Run: `cargo test -p appkilnd --bin appkilnd`
Expected: PASS（0 失败，0 警告）。

- [ ] **Step 5: 提交 Task 3**

```bash
git add apps/appkilnd/src/main.rs apps/appkilnd/src/updater.rs apps/appkilnd/src/daemon.rs
git commit -m "feat(daemon): 新增更新状态协调器、后台自动检查与更新 JSON-RPC 接口"
```

---

### Task 4: `appkiln-studio` Tauri 命令、安全外链/目录打开与 `kilnApi.ts` 桥接

**Files:**
- Modify: `apps/appkiln-studio/src/commands.rs`
- Modify: `apps/appkiln-studio/src/main.rs`（注册 10 个新 Tauri 命令）
- Modify: `apps/web-ui/src/lib/kilnApi.ts`（扩展 `Settings` 类型，新增 `AppMeta`、`UpdateStateSnapshot` 及 10 个调用封装）
- Test: `apps/appkiln-studio/src/commands.rs` (`mod tests`)

**Interfaces:**
- Consumes: Task 1 (`UpdateChannel`)、Task 3（6 个 `appkilnd` 更新 RPC）
- Produces（Tauri commands + `apps/web-ui/src/lib/kilnApi.ts` 导出）：
  - `get_app_meta` / `getAppMeta(): Promise<AppMeta>`（返回 `{ appName, version, buildArch, osPlatform, license, repoUrl, releasesUrl, issuesUrl, licenseUrl }`）
  - `get_update_state` / `getUpdateState(): Promise<UpdateStateSnapshot>`
  - `check_for_updates` / `checkForUpdates(force?: boolean): Promise<UpdateStateSnapshot>`
  - `download_update` / `downloadUpdate(): Promise<UpdateStateSnapshot>`
  - `cancel_update_download` / `cancelUpdateDownload(): Promise<UpdateStateSnapshot>`
  - `install_downloaded_update` / `installDownloadedUpdate(allowStopRunningApps?: boolean): Promise<InstallUpdateResult>`（后端在 `launched == true` 后 300ms 延迟设置 `state.set_explicit_quit(true)` 并调用 `app_handle.exit(0)`）
  - `skip_update_version` / `skipUpdateVersion(version: string | null): Promise<UpdateStateSnapshot>`
  - `open_external_url` / `openExternalUrl(url: string): Promise<void>`（仅允许 `https://github.com/plumbauris/AppKiln` 及其 `/...` 子路径，通过 Win32 `ShellExecuteW` 打开）
  - `open_kiln_root_dir` / `openKilnRootDir(): Promise<void>`（验证当前 `KilnRoot` 存在且非重解析点后用 `ShellExecuteW` 打开）
  - `reveal_update_installer` / `revealUpdateInstaller(filePath: string): Promise<void>`（严格校验路径位于 `<KilnRoot>/temp/updates/` 内、为常规 `.exe` 文件且无符号链接/重解析点，通过 `explorer.exe /select,"<path>"` 定位）

- [ ] **Step 1: 在 `apps/appkiln-studio/src/commands.rs` 编写安全白名单失败测试**

在 `mod tests` 中新增两个测试函数（覆盖 Review Focus）：
- `validate_allowed_external_url_enforces_exact_repo_prefix`：断言允许 `https://github.com/plumbauris/AppKiln`、`https://github.com/plumbauris/AppKiln/releases`、`https://github.com/plumbauris/AppKiln/releases/tag/v0.2.0`、`https://github.com/plumbauris/AppKiln/issues`、`https://github.com/plumbauris/AppKiln/blob/main/LICENSE`；拒绝 `http://github.com/plumbauris/AppKiln`、`https://github.com/plumbauris/AppKiln-evil`、`https://github.com/other/repo`、`javascript:alert(1)`、`file:///C:/Windows/win.ini`、带换行/空格/凭证的 URL。
- `validate_update_installer_reveal_path_enforces_updates_root_and_exe`：使用 `tempfile::tempdir()`，断言 `<KilnRoot>/temp/updates/0.2.0/AppKiln.Studio_0.2.0_x64-setup.exe` 通过；拒绝 `..` 穿越、`<KilnRoot>/config/settings.json`、非 `.exe` 文件与不存在文件。

- [ ] **Step 2: 运行 `appkiln-studio` 单元测试确认失败**

Run: `cargo test -p appkiln-studio validate_allowed_external_url`
Expected: FAIL（辅助函数未定义）。

- [ ] **Step 3: 实现 10 个 Tauri 命令、注册至 `main.rs` 并补全 `apps/web-ui/src/lib/kilnApi.ts`**

- 在 `apps/appkiln-studio/src/commands.rs` 实现 `validate_allowed_external_url`、`validate_update_installer_reveal_path` 与 10 个 `#[tauri::command]` 函数，使用 `windows::Win32::UI::Shell::ShellExecuteW`（`SW_SHOWNORMAL`）打开外链/目录。
- 在 `apps/appkiln-studio/src/main.rs` 的 `tauri::generate_handler![...]` 注册全部新命令。
- 在 `apps/web-ui/src/lib/kilnApi.ts` 的 `Settings` 接口补充 `autoUpdateEnabled?: boolean`、`updateChannel?: UpdateChannel`、`skippedUpdateVersion?: string | null`，导出 `UpdateChannel`、`UpdateStatusKind`、`ChecksumStatus`、`AppMeta`、`UpdateReleaseInfo`、`UpdateDownloadProgress`、`DownloadedUpdateInfo`、`UpdateStateSnapshot`、`InstallUpdateResult` 及全部 10 个异步包装函数（保留 `isDesktopRuntime()` 非桌面端安全兜底）。

- [ ] **Step 4: 运行 Rust 测试与前端类型检查验证通过**

Run: `cargo test -p appkiln-studio; pnpm --dir apps/web-ui run typecheck`
Expected: PASS（0 失败，0 错误，0 警告）。

- [ ] **Step 5: 提交 Task 4**

```bash
git add apps/appkiln-studio/src/commands.rs apps/appkiln-studio/src/main.rs apps/web-ui/src/lib/kilnApi.ts
git commit -m "feat(studio): 新增关于页与更新宿主命令、安全外链校验及前端 API 封装"
```

---

### Task 5: 前端「设置 → 关于」界面、双语国际化与跨页面更新提醒

**Files:**
- Create: `apps/web-ui/src/lib/about.ts`
- Create: `apps/web-ui/src/components/AboutSettingsSection.tsx`
- Create: `apps/web-ui/src/__tests__/about_and_updates.test.ts`
- Modify: `apps/web-ui/src/lib/homeView.ts`（`SettingsSection` 新增 `"about"`）
- Modify: `apps/web-ui/src/components/Icons.tsx`（新增 `InfoIcon`、`ExternalLinkIcon`、`ShieldCheckIcon`）
- Modify: `apps/web-ui/src/components/SettingsView.tsx`（侧栏新增 `about` 项 + 新版本圆点 + 渲染 `AboutSettingsSection`）
- Modify: `apps/web-ui/src/pages/StudioDashboard.tsx`（管理 `updateState` 同步与活跃短轮询、主页顶部可关闭更新提示条、透传给 `SettingsView`）
- Modify: `apps/web-ui/src/App.tsx`（接收 `hasActionableUpdate` 并在顶栏「设置」按钮展示主题色圆点及 `aria-label`）
- Modify: `apps/web-ui/src/i18n/locales/zh-CN.json`
- Modify: `apps/web-ui/src/i18n/locales/en.json`

**Interfaces:**
- Consumes: Task 4 (`kilnApi.ts` 中全部更新与 `getAppMeta` / `openExternalUrl` / `openKilnRootDir` / `revealUpdateInstaller` API)
- Produces:
  - `apps/web-ui/src/lib/about.ts`：
    - `hasActionableUpdate(state: UpdateStateSnapshot | null): boolean`
    - `shouldPollUpdateState(state: UpdateStateSnapshot | null): boolean`
    - `parseRunningAppsInstallError(rawError: string): { count: number; names: string[] } | null`
    - `buildDiagnosticsSummary(input: DiagnosticsSummaryInput): string`（严格脱敏，不包含任何路径中的敏感凭据或 API Key，KilnRoot 仅输出盘符/是否已配置）
    - `formatByteProgress(downloaded: number, total: number | null): string`
  - `SettingsSection = "general" | "ai" | "appearance" | "runtimes" | "advanced" | "about"`
  - `AboutSettingsSection` 组件（三段式布局：产品与环境概览 + 软件更新中心 + 项目与资源快捷入口）

- [ ] **Step 1: 编写 `apps/web-ui/src/__tests__/about_and_updates.test.ts` 失败测试**

覆盖以下测试点：
1. `hasActionableUpdate`：`available`/`ready_to_install` 且未跳过返回 `true`；版本号等于 `skippedVersion` 返回 `false`；`up_to_date`/`idle`/`checking`/`downloading`/`error` 返回 `false`。
2. `shouldPollUpdateState`：仅在 `checking` 或 `downloading` 时返回 `true`，其余状态返回 `false`。
3. `parseRunningAppsInstallError`：解析 `RUNNING_APPS_CONFIRM_REQUIRED:2:Flatnotes,Omni-Tools` 与非匹配普通错误。
4. `buildDiagnosticsSummary`：包含版本、渠道、平台、守护进程状态、已装运行时与应用统计，且不泄露任何传入或常见密钥格式；仅输出 KilnRoot 盘符/配置状态。
5. `about & settings.sections.about & home.updateBanner i18n parity`：验证 `zh-CN.json` 与 `en.json` 中 `settings.sections.about`、`about.*`、`home.updateBanner.*` 键集合完全一致且全为非空字符串。

- [ ] **Step 2: 运行 Vitest 确认失败**

Run: `pnpm --dir apps/web-ui exec vitest run src/__tests__/about_and_updates.test.ts`
Expected: FAIL（`../lib/about` 模块不存在）。

- [ ] **Step 3: 实现 `about.ts`、图标、双语文案、`AboutSettingsSection.tsx` 及 `SettingsView` / `StudioDashboard` / `App` 联动**

关键 UX 与细节：
- `AboutSettingsSection.tsx` 三段卡片完整对齐设计文档 4.5(2) 线框图与 Warm Clay / Wallpaper Dynamic token（不使用硬编码颜色，严格遵守 `.kiln-input` 边框对比度）：
  - **产品与环境概览卡**：软陶图标、`AppKiln · 软陶`、版本号胶囊（`v0.1.0`）、当前渠道徽章（`正式版` / `预览版`）、标语、环境元信息行、`复制诊断信息`按钮（复制后 2 秒内显示「已复制」+ `aria-live="polite"`）。
  - **软件更新中心卡**：
    - 顶栏标题 + `检查更新`按钮（检查中旋转动画，下载中禁用）；
    - `自动检查更新`开关（沿用 `SettingsView` 的原生 `<input type="checkbox" switch />`）；
    - `更新渠道`分段选择（`正式版` / `预览版`，带 `aria-pressed` 与对应 1 行渠道说明；切换渠道后保存设置并自动触发 `checkForUpdates(true)`）；
    - 动态状态区：`up_to_date`（含 `noReleasesForChannel` 温和文案 + 上次检查时间 + 若有 `skippedVersion` 则附「已跳过 vX · 恢复提醒」）、`available`（版本跃迁、预览徽标、发布日期、可滚动更新日志、下载按钮或无包时的「前往下载页」、跳过此版本、在 GitHub 查看）、`downloading`（进度条 + MB 计数 + 百分比 + 取消按钮）、`ready_to_install`（SHA-256 已校验 / 未附带校验清单徽章 + 运行中应用内联二次确认态 + 「立即安装并重启」主按钮 + 「打开安装包目录」）、`error`（友好错误提示 + 重试 + 打开 Releases 页）。
  - **项目与资源卡**：GitHub 仓库、更新日志 / Releases、问题反馈 / Issues、Apache-2.0 许可协议（均走 `openExternalUrl`）与「打开数据目录」（走 `openKilnRootDir`，未配置 KilnRoot 时禁用）。
- **设置页中文细节顺手补齐**：将 `zh-CN.json` 中遗留英文的 `dashboard.prefs.global` / `china` 改为「全球官方源」「国内镜像」（以及 `wizard.network.globalTitle` / `chinaTitle` 同步为纯中文，`en.json` 保持 `Global` / `China Mirrors`）。
- `StudioDashboard.tsx` & `App.tsx`：
  - 启动加载后读取 `getUpdateState()` + `getAppMeta()`，仅当 `shouldPollUpdateState(updateState)` 时按 400ms 轮询（非活跃状态零轮询）；
  - 顶栏「设置」按钮：未配置 AI 密钥仍显示琥珀点；AI 密钥已配置且 `hasActionableUpdate` 为 `true` 时显示主题强调色圆点；
  - 设置侧栏「关于」项在 `hasActionableUpdate` 时显示圆点；
  - 主页顶部在 `hasActionableUpdate` 且本次会话未点 `×` 时显示单行温和提示条，点击直达 `设置 → 关于`。

- [ ] **Step 4: 运行前端全量测试、类型检查与生产构建**

Run: `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build`
Expected: PASS（全部测试文件通过、`tsc --noEmit && vite build` 0 错误）。

- [ ] **Step 5: 提交 Task 5**

```bash
git add apps/web-ui/src/lib/about.ts apps/web-ui/src/lib/homeView.ts apps/web-ui/src/components/Icons.tsx apps/web-ui/src/components/AboutSettingsSection.tsx apps/web-ui/src/components/SettingsView.tsx apps/web-ui/src/pages/StudioDashboard.tsx apps/web-ui/src/App.tsx apps/web-ui/src/i18n/locales/zh-CN.json apps/web-ui/src/i18n/locales/en.json apps/web-ui/src/__tests__/about_and_updates.test.ts
git commit -m "feat(ui): 新增设置关于页、双渠道更新中心、诊断复制与温和更新提醒"
```

---

### Final Verification & Live Desktop QA (After Task 5)

1. 运行全仓库自动化验证：
   - `pnpm --dir apps/web-ui test`
   - `pnpm --dir apps/web-ui build`
   - `cargo test --workspace`
   - `cargo build --bin appkilnd --bin appkiln-runner --bin appkiln-studio`
2. 真机桌面端实机验证：
   - 启动最新 `appkiln-studio.exe`，进入「设置 → 关于」验证默认真实 GitHub 检查（无 Release 时温和展示「已是最新」）、切换正式版/预览版、开关自动更新、复制诊断信息、中英文切换视觉核验；
   - 通过 debug 环境变量 `APPKILN_UPDATE_API_BASE` 指向本地 Mock HTTP 服务实机走通「发现预览版更新 → 展示更新日志 → 实时下载进度 + SHA-256 校验通过 → 显示立即安装并重启 → 跳过此版本 / 恢复提醒 + 主页温和提示条」（不触发真实覆盖安装），随后恢复默认正式环境并确认 `settings.json` 干净。
