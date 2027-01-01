# 设置「关于」页与自动更新（正式版 / 预览版）设计文档

- **日期**：2027-01-01
- **分支 / 工作树**：`feat/m5-pill-tray-dynamic-glass`
- **关联产品**：AppKiln（软陶）Windows x64 桌面端（`appkiln-studio` + `appkilnd` + `apps/web-ui`）
- **状态**：待用户审批

---

## 1. 背景与目标（Intent & Why）

当前 AppKiln「设置」页包含 5 个分组（常规、AI 模型、外观与胶囊、运行时与存储、高级与诊断），缺少统一的「关于」入口与软件更新管理能力：
- 用户无法在设置中直观查看当前版本号、运行环境、开源许可或一键复制诊断摘要。
- 当后续发布新版本或预览版时，用户无法配置自动检查更新、切换更新渠道（正式版 / 预览版），也无法在应用内直接查看更新日志、下载安装包并无缝升级。

本设计的目标是在**零外部新 crate / 零新 npm 依赖**的前提下，基于仓库已有的 `reqwest`、`sha2`、系统代理继承、`githubProxyPrefix` 国内加速与 `NSIS_HOOK_PREINSTALL` 停服钩子，构建一套完整、可靠、克制不打扰的 **「设置 → 关于」页与双渠道自动更新系统**。

### 核心目标（Goals）
1. 在「设置」左侧导航栏末尾新增 **「关于」（`about`）** 分组，集中承载产品身份、软件更新中心、诊断摘要复制与项目快捷入口。
2. 持久化更新偏好至 `settings.json`：
   - `autoUpdateEnabled`（是否启用自动检查更新，默认 `true`）
   - `updateChannel`（更新渠道：`stable` 正式版 / `preview` 预览版，默认 `stable`）
   - `skippedUpdateVersion`（用户主动跳过的版本号，默认 `null`）
3. 实现基于 **GitHub Releases API（`plumbauris/AppKiln`）** 的双渠道检查、更新日志展示、流式下载（带实时进度与取消）、`SHA256SUMS.txt` 完整性校验、以及拉起免管理员 NSIS 安装包无缝覆盖升级。
4. 全程复用现有网络与安全基线：继承 Windows 系统代理（`apply_system_proxy_to_reqwest`）、安装包下载支持 `mirrorConfig.githubProxyPrefix` 加速并自动回退直连、通过 `If-None-Match` ETag 避免触发 GitHub API 限流、无已发布 Release 时优雅显示「已是最新」而非报错。
5. 提供温和的新版本提醒（顶栏「设置」徽点、侧栏「关于」徽点、主页可关闭的一行提示条），下载与安装始终由用户主动确认，绝不静默强退用户正在使用的应用。

### 非目标与反目标（Non-Goals & Anti-Goals）
- **非目标**：不引入 `tauri-plugin-updater` 与 Minisign 签名私钥基础设施；不自动修改 GitHub 仓库的 CI/Release 工作流；不支持应用降级（downgrade）或跨架构（ARM64）分发。
- **反目标**：
  - 绝不在用户不知情时后台静默下载数十 MB 安装包或强制重启正在运行的应用。
  - 绝不执行未通过 HTTPS 白名单校验或非 PE (`MZ`) 头部校验的下载文件；当 Release 提供了 `SHA256SUMS.txt` 时，校验失败必须立即删除临时文件并阻断安装。
  - 绝不在「复制诊断信息」或日志中泄露任何 DPAPI 密钥、BYOK 令牌或 API Key。

---

## 2. 约束条件（Constraints）

- **目标平台**：Windows 10 1903+ / Windows 11 x64（免管理员权限，适配 NSIS `currentUser` 安装模式）。
- **零新依赖**：Rust 端直接复用 workspace 已有依赖（`reqwest 0.12`、`sha2 0.10`、`tokio`、`serde`、`windows`）；前端复用 React 19 + Tailwind CSS v4 + i18next，不引入新 npm 包。
- **BOM 与双语约束**：所有 JSON 读取继续剥离可选前导 UTF-8 BOM（`\u{feff}`）；`zh-CN.json` 与 `en.json` 保持严格键对齐且无空值叶节点。
- **NSIS 打包约定**：沿用 `scripts/build-nsis.ps1` 既有产物约定——`*-setup.exe` 安装包与同目录 `SHA256SUMS.txt`（格式 `<64位小写hex>  <filename>\n`），以及 `apps/appkiln-studio/nsis/hooks.nsh` 的 `NSIS_HOOK_PREINSTALL`（升级前自动调用 `appkiln-launcher.exe --shutdown-all --no-ui` 安全停服）。
- **测试可控性**：更新客户端必须支持依赖注入的基准 API URL（仅在测试或显式测试覆盖中使用）以及可选环境变量覆盖，便于 `axum` 本地 Mock HTTP 测试和实机离线/模拟验证。

---

## 3. 备选方案对比（Approaches）

| 维度 | 方案 A（已选）：GitHub Releases API + 自研轻量更新器 + NSIS | 方案 B：官方 `tauri-plugin-updater`（Minisign 强制验签） | 方案 C：仅检查提醒 + 浏览器跳转下载页 |
| :--- | :--- | :--- | :--- |
| 依赖与密钥门槛 | 零新依赖，无需提前托管签名私钥即可完整工作 | 需新增插件、生成并长期保管 Minisign 私钥 | 零新依赖 |
| 双渠道支持 | 原生解析 GitHub Releases 的 `prerelease` + SemVer 过滤 `stable` / `preview` | 需额外维护 `latest.json` 与 `preview.json` 两份签名清单及发版 CI | 同方案 A |
| 国内加速与代理 | 完整复用 `inheritSystemProxy` + `githubProxyPrefix` + 直连回退 | 签名清单内下载链接写死，难以直接复用 `githubProxyPrefix` | 依赖用户浏览器网络 |
| 升级闭环体验 | 应用内检查、看日志、带进度下载、校验 SHA-256、一键拉起 NSIS 覆盖升级 | 应用内静默验签与安装 | 用户需手动去网页找包并双击 |
| 校验安全强度 | HTTPS 白名单 + PE 头部检查 + `SHA256SUMS.txt` 强校验（缺失时明确提示） | 强制 Ed25519/Minisign 公钥验签 | 依赖浏览器与用户判断 |

**选型结论**：用户已确认采用 **方案 A**。它与现有 `scripts/build-nsis.ps1`（已生成 `SHA256SUMS.txt`）和 `hooks.nsh` 高度契合，零私钥运维负担即可交付完整的应用内升级体验；未来若引入签名发版，可在同一 `kiln-host::updater` 模块内平滑扩展公钥验签。

---

## 4. 详细架构设计

### 4.1 配置模型扩展（`crates/kiln-core/src/settings.rs`）

在 `kiln-core` 新增 `UpdateChannel` 枚举并扩展 `Settings`（使用 `#[serde(default, rename_all = "camelCase")]` 保持旧 `settings.json` 完全向后兼容）：

```rust
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Preview,
}
```

`Settings` 新增三个字段：
- `pub auto_update_enabled: bool`（默认 `true`）
- `pub update_channel: UpdateChannel`（默认 `UpdateChannel::Stable`）
- `pub skipped_update_version: Option<String>`（默认 `None`）

规范化规则：
- `skipped_update_version` 经 `normalize_skipped_update_version` 裁剪空白，空字符串归为 `None`，长度上限 64 字符且禁止控制字符。
- 当用户主动切换 `update_channel` 时，不清除已跳过的版本（或若当前渠道最新版本与 `skipped_update_version` 不同则自然显示新版本）。

### 4.2 更新引擎核心模块（`crates/kiln-host/src/updater.rs`）

在 `crates/kiln-host` 中新增 `pub mod updater;`（复用 workspace 已有 `reqwest 0.12 (native-tls)`、`sha2 0.10`、`tokio` 与 `kiln-sandbox::apply_system_proxy_to_reqwest`，零新增第三方 crate）：

#### (1) 严格 SemVer 解析与比较（零外部 crate）
- `AppSemVer { major: u64, minor: u64, patch: u64, prerelease: Vec<PrereleaseIdent> }`
- 支持剥离前导 `v` / `V` 与忽略 `+build` 元数据（如 `v0.2.0-beta.2+win64`）。
- 比较规则遵循 SemVer 2.0.0：
  - 先比较 `(major, minor, patch)`；
  - 同核心版本下：正式版（无 prerelease）`>` 预览版（有 prerelease），例如 `0.2.0 > 0.2.0-rc.1`；
  - prerelease 标识符逐段比较：纯数字段按数值比较（`beta.10 > beta.2`），数字段 `<` 字母数字段，字母数字段按 ASCII 字典序比较。

#### (2) GitHub Releases 渠道筛选与缓存
- 默认源：`https://api.github.com/repos/plumbauris/AppKiln/releases?per_page=20`（测试可通过 `UpdateSourceConfig` 注入本地 Mock URL；`appkilnd` 仅在 debug 构建或显式测试环境支持 `APPKILN_UPDATE_API_BASE` 环境变量，release 构建始终锁定官方源）。
- 请求头：`User-Agent: AppKiln/<current_version>`、`Accept: application/vnd.github+json`，若存在上次缓存的 `ETag` 则附带 `If-None-Match`（收到 `304 Not Modified` 直接沿用缓存列表，消耗 0 限流配额）。
- 筛选规则（始终跳过 `draft == true` 及无法解析为合法 SemVer 的 tag）：
  - `UpdateChannel::Stable`：仅匹配 `prerelease == false` 且解析后的 SemVer 无 prerelease 后缀；选出版本号最大者。
  - `UpdateChannel::Preview`：同时匹配正式版与 `prerelease == true`；选出版本号最大者（确保当 `0.2.0` 正式版发布后，预览版用户也能升到 `0.2.0`）。
- 判定逻辑：
  - 若列表为空或无匹配渠道的 Release（或仓库尚未发布任何 Release 返回 `404`）→ 返回 `UpdateStatusKind::UpToDate` 并标记 `no_releases_for_channel: true`（温和提示，不报红错）。
  - 若匹配到的最高版本 `<= current_version` → 返回 `UpdateStatusKind::UpToDate`。
  - 若匹配到的最高版本 `> current_version` → 提取 `ReleaseCandidate`（版本号、tag、标题、发布时间、更新日志正文、Release 页面 URL、是否为预览版、可选安装包资产信息、可选 `SHA256SUMS.txt` 资产 URL）。

#### (3) 资产匹配、镜像加速与安全校验（含设计裁决）
- **安装包匹配**：在 `release.assets` 中查找文件名以 `-setup.exe` 结尾（不区分大小写）的资产；若有多个，优先匹配包含 `x64` / `x86_64` 的 Windows x64 安装包；排除包含 `arm64` / `aarch64` / `x86`（非 `x86_64`）的资产。
- **校验信任锚与解析（设计裁决）**：
  1. **首选锚点——GitHub API 原生 `asset.digest`**：直接读取 `api.github.com` 响应中目标安装包资产的 `digest` 字段（格式 `"sha256:<64位hex>"`）。由于 `api.github.com` 元数据始终直连官方 HTTPS（不经第三方下载代理），该摘要可安全锚定镜像代理下载的安装包，无需依赖文件名匹配，也彻底规避 GitHub 上传资产时将文件名空格替换为点号（`AppKiln Studio_...` → `AppKiln.Studio_...`）导致的问题。
  2. **次选锚点 / 交叉验证——直连 `SHA256SUMS.txt`**：若 Release 同时附带 `SHA256SUMS.txt` / `SHA256SUMS` 资产，**仅通过官方 GitHub 直连 HTTPS 获取（绝不走 `githubProxyPrefix`）**，防止被劫持的第三方镜像同时伪造 `.exe` 与校验文件。解析 `<64-hex>  [*]<filename>` 时先执行不区分大小写的精确匹配；若未命中，则回退到无歧义的 GitHub 空格转点号规范化匹配（`entry_name.replace(' ', ".").eq_ignore_ascii_case(asset_name)`，若命中多条则 fail-closed 拒绝）。若同时存在 `asset.digest` 与 `SHA256SUMS` 条目且两者不一致，fail-closed 阻断安装。
  3. **无校验锚点时的代理限制（设计裁决）**：仅当既无 `asset.digest` 又无 `SHA256SUMS` 资产时标记 `ChecksumStatus::Unavailable { sha256 }`；此时**禁止通过第三方 `githubProxyPrefix` 下载安装包**，强制仅走官方 GitHub 直连 HTTPS，并在 UI 透明标注「未附带官方校验摘要」。
  4. 保持 `scripts/build-nsis.ps1` 既有产物与校验和输出不变，无需修改打包脚本。
- **下载 URL 安全白名单与 `mirrorPreset` 规则（设计裁决）**：
  - 原始安装包与 `SHA256SUMS` URL 必须为 `https://` 且主机名属于 GitHub 发行域名白名单（`github.com`、`objects.githubusercontent.com`、`release-assets.githubusercontent.com`、`api.github.com`）；测试模式允许注入的 `http://127.0.0.1:<port>`。
  - `mirrorConfig.githubProxyPrefix` 仅在 **`mirrorPreset` 为 `china` 或 `custom`** 且存在可信校验锚点（`asset.digest` 或直连 `SHA256SUMS`）时生效，构造 `[proxied_url, direct_url]` 优先代理、失败自动回退直连；当用户显式切回 **`mirrorPreset == global`** 时一律直连官方 GitHub（避免残留的旧代理前缀持续生效）。
- **流式下载与完整性验证**：
  - 目标路径严格约束在 `<KilnRoot>/temp/updates/<sanitized-version>/<sanitized-asset-name>`，先写入 `.part` 临时文件并每 150ms 回调进度（`downloaded_bytes`、`total_bytes`），支持 `CancellationToken` 中途取消并清理 `.part`。
  - 下载完成后执行两项强制验证：
    1. **PE 文件头与最小体积校验**：文件大小 `>= 100 KiB`（测试可配置更小阈值或生成合法最小 MZ+padding 测试样本）且前两字节为 `b"MZ"`（拦截镜像代理返回的 HTTP 200 HTML 报错页）。
    2. **SHA-256 校验**：存在预期摘要（`asset.digest` 或 `SHA256SUMS`）时严格比对；不匹配或 `SHA256SUMS` 存在但无法解析/核验时，**立即删除 `.part` 文件并报错阻断安装**（fail-closed）。
  - 校验通过后原子重命名 `.part` → 最终 `.exe`，并写入轻量元数据 sidecar（记录 `version`、`channel`、`sha256`、`checksum_status`、`asset_name`）以便重启守护进程后可复用已验证的安装包。

#### (4) 安全拉起 NSIS 安装包与进程清理归属（设计裁决）
- **不可绕过的硬阻塞（防数据损坏）**：若当前存在任何正在执行的变更型后台操作——`Disk Saver` 清理（通过 `disk_saver_gate.try_read()` 检查）、`in_flight_imports > 0`、活跃 `onboarding` 任务、活跃 `Companion` 对话/重建/回滚、活跃 `Studio Assistant` 对话、或活跃宿主操作（`install_app` / `uninstall_app`）——`install_downloaded_update` **一律硬拒绝**（不可通过 `allowStopRunningApps: true` 绕过），返回明确提示待其完成后再更新。
- **需用户确认的受管应用停止**：仅针对正在运行的普通受管应用（`supervisor.running_app_ids()`）：
  - 若存在运行中的应用且 `allowStopRunningApps == false`，返回结构化提示（含运行中应用数量/名称），由前端「关于」页展示内联二次确认（「将停止正在运行的 N 个应用并关闭软陶以启动安装向导」）。
  - 确认后（`allowStopRunningApps == true` 或无运行中应用），按严格顺序执行：
    1. 重新校验目标 `.exe` 位于 `<KilnRoot>/temp/updates/` 边界内、非符号链接/重解析点，且 PE `MZ` 头与 sidecar SHA-256 一致；
    2. 先通过 Windows `CreateProcessW`（非 shell、独立进程组、免提权）拉起 `<installer>.exe`（若拉起失败，不杀任何现有进程）；
    3. 拉起成功后，由 `appkilnd` 主动温和停止运行中的受管应用（`supervisor.shutdown_all()`）并返回 `{ "launched": true, "installerPath": "..." }`；
    4. `appkiln-studio` 收到 `launched: true` 后在 300ms 延迟后执行 `state.set_explicit_quit(true)` 并 `app.exit(0)`，释放自身 `.exe` 并让 `appkilnd` 在最后客户端断开后干净退出（与 `NSIS_HOOK_PREINSTALL` 形成双保险，避免 `appkiln-launcher` 10s 超时冲突，并兼容非默认 `$INSTDIR` 或开发版目录场景）。

### 4.3 守护进程状态机与 IPC（`apps/appkilnd`）

由 `appkilnd` 作为单一状态协调者管理 `UpdateCoordinator`（确保主窗口关闭/重开、托盘驻留或后续扩展均共享同一状态，避免重复并发下载）：

#### 状态快照结构 `UpdateStateSnapshot`
```json
{
  "currentVersion": "0.1.0",
  "channel": "stable",
  "autoUpdateEnabled": true,
  "skippedVersion": null,
  "status": "idle | checking | up_to_date | available | downloading | ready_to_install | error",
  "noReleasesForChannel": false,
  "lastCheckedAt": "2027-01-01T09:00:00Z",
  "availableRelease": {
    "version": "0.2.0",
    "tagName": "v0.2.0",
    "name": "AppKiln v0.2.0",
    "notes": "### Highlights\n...",
    "publishedAt": "2027-01-01T08:00:00Z",
    "htmlUrl": "https://github.com/plumbauris/AppKiln/releases/tag/v0.2.0",
    "isPrerelease": false,
    "installerAsset": {
      "name": "AppKiln.Studio_0.2.0_x64-setup.exe",
      "sizeBytes": 18452016,
      "hasChecksumAnchor": true
    }
  },
  "downloadProgress": {
    "downloadedBytes": 4194304,
    "totalBytes": 18452016,
    "percent": 22.7
  },
  "downloadedUpdate": {
    "version": "0.2.0",
    "filePath": "D:\\AppKiln\\temp\\updates\\0.2.0\\AppKiln Studio_0.2.0_x64-setup.exe",
    "fileSizeBytes": 18452016,
    "sha256": "...",
    "checksumStatus": "verified | unavailable"
  },
  "error": null
}
```

#### 新增 JSON-RPC 方法（`apps/appkilnd/src/daemon.rs`）
1. `get_update_state`：返回当前 `UpdateStateSnapshot`（只读、零网络开销）。
2. `check_for_updates`：`{ "force": bool }` — 并发合并（若已在检查则等待或返回当前状态）；更新缓存与 `lastCheckedAt`；若已在下载中则返回 `invalid_request` 提示等待或取消下载。
3. `download_update`：开始后台流式下载当前 `availableRelease` 的 NSIS 安装包（受 `Disk Saver` 读锁保护，避免清理 `temp/` 时删除正在下载的更新包！）；若相同版本安装包已在磁盘且 SHA-256 校验通过，直接秒切 `ready_to_install`。
4. `cancel_update_download`：触发 `CancellationToken` 取消下载并删除 `.part`，状态回退为 `available`。
5. `install_downloaded_update`：验证已下载安装包路径与校验和；若存在任何变更型后台任务（Disk Saver、导入/装配、Companion/主页助手活跃回合、固化安装/卸载）则硬拒绝；若存在运行中的受管应用且未传 `{ "allowStopRunningApps": true }`，返回结构化确认请求；确认后先拉起 NSIS 安装包，再温和停止运行中应用并返回 `{ "launched": true, "installerPath": "..." }`。
6. `skip_update_version`：`{ "version": string | null }` — 写入 `settings.skipped_update_version`（传 `null` 恢复提醒）并同步快照。

#### 自动后台检查调度
- 当 `KilnRoot` 已配置且 `settings.auto_update_enabled == true` 时，`appkilnd` 在后台启动一个轻量定时协程（受 daemon `shutdown_token` 约束，**不阻止** daemon 闲时自动退出，不调用 `touch_activity()`！）：
  - 启动后延迟 8 秒执行首次自动检查（如距上次检查不足 10 分钟则跳过）；
  - 若 daemon 持续运行，每 12 小时自动检查一次；
  - 若在设置中关闭 `autoUpdateEnabled`，协程跳过检查；重新开启后若从未检查过则执行一次检查；
  - 当用户通过 `update_settings` 切换 `updateChannel` 时：若正在下载旧渠道包则自动取消，清除旧渠道缓存的 `availableRelease` / `ETag`，状态重置为 `idle`。

#### 与 `Disk Saver` 的协同
- `disk_saver` 清理 `<KilnRoot>/temp/` 时保留当前 `ready_to_install` 对应的更新目录（或清理后若已下载文件不存在，下次 `get_update_state` 自动检测并将状态回退为 `available`），同时 `download_update` 持有 `disk_saver_gate.read()` 防止竞态。

### 4.4 Tauri 宿主命令扩展（`apps/appkiln-studio/src/commands.rs`）

新增 8 个轻量 Tauri 命令并在 `main.rs` 注册：
- `get_app_meta`：返回只读编译期元信息 `{ appName, version, buildArch, osVersion, license, repoUrl, releasesUrl, issuesUrl, licenseUrl }`（版本取自 `CARGO_PKG_VERSION`）。
- `get_update_state`、`check_for_updates`、`download_update`、`cancel_update_download`、`skip_update_version`：透传至 `appkilnd` RPC。
- `install_downloaded_update`：透传 RPC 拉起 NSIS 安装包，成功后若 `launched == true`，在短延迟（300ms）后执行 `state.set_explicit_quit(true)` 并 `app_handle.exit(0)`，让 NSIS 顺利覆盖。
- `open_external_url`：严格白名单校验——仅允许 `https://github.com/plumbauris/AppKiln` 及其子路径（`/releases`、`/issues`、`/blob/` 等），使用 Windows `ShellExecuteW` (`"open"`) 在默认浏览器打开，拒绝任何其他协议或域名的任意 URL 执行。
- `open_kiln_root_dir` / `reveal_update_installer`：使用 Windows `ShellExecuteW` 在资源管理器中打开已验证存在的 `KilnRoot` 目录或定位已下载安装包（严格限制在 `<KilnRoot>` / `<KilnRoot>/temp/updates/` 边界内）。

### 4.5 前端 UI 与细节打磨（`apps/web-ui`）

#### (1) 设置侧栏与全局提示入口
- `SettingsSection` 联合类型（`apps/web-ui/src/lib/homeView.ts`）新增 `"about"`；`SettingsView.tsx` 左侧 `NAV_ITEMS` 末尾新增 **「关于」**（配 `InfoIcon`）。
- **状态同步**：`App.tsx` / `StudioDashboard.tsx` 在桌面端启动后轻量轮询/读取一次 `getUpdateState()`（并在后台检查完成后刷新；仅当 `status === "checking" || status === "downloading"` 时按 400ms 短轮询，其余状态零轮询）。
- **克制的新版本徽点**：
  - 定义 `hasActionableUpdate(state)`：`available` 或 `ready_to_install`，且 `availableRelease.version !== state.skippedVersion`。
  - 顶栏「设置」按钮：已有未配置 AI 密钥时保留琥珀点；否则若有可操作新版本，显示清新的主题强调色圆点并更新 `aria-label`。
  - 设置侧栏「关于」项：有可操作新版本时显示柔和圆点徽标。
  - 主页顶部：当存在可操作新版本且本次会话未点 `×` 临时收起时，在搜索栏下方展示一行温和提示条（如「发现新版本 v0.2.0（预览版）」+「前往查看」直达 `设置 → 关于` + `×` 暂不提醒）。

#### (2) 「设置 → 关于」页三段式布局（严格遵循 Warm Clay / Wallpaper Dynamic 风格）

```text
┌───────────────────────────────────────────────────────────────────┐
│  [软陶图标]  AppKiln · 软陶    v0.1.0   [正式版]    [复制诊断信息] │
│  把开源项目一键变成可塑的独立 Windows 桌面软件                     │
│  Windows x64 · Tauri v2 · Apache-2.0 · 守护进程正常               │
├───────────────────────────────────────────────────────────────────┤
│  软件更新                                         [↻ 检查更新]    │
│  ┌─────────────────────────────────────────────────────────────┐  │
│  │ 自动检查更新                                         [开关] │  │
│  │ 启动时与后台定期检查新版本并温和提醒，下载与安装由你确认。     │  │
│  ├─────────────────────────────────────────────────────────────┤  │
│  │ 更新渠道                       [ 正式版 ]  [ 预览版 ]       │  │
│  │ 正式版：经完整验证的稳定发行版。（切换为预览版时显示对应说明）  │  │
│  └─────────────────────────────────────────────────────────────┘  │
│  状态区（按状态动态切换）：                                        │
│  - 已是最新：✓ 当前已是最新版本 (v0.1.0) · 上次检查：刚刚          │
│    （如已跳过某版本，附一行「已跳过 v0.2.0 · 恢复提醒」）          │
│  - 发现新版本：v0.1.0 → v0.2.0 [预览版] · 发布日期                 │
│    [可滚动更新日志摘要]                                           │
│    [下载更新 (17.6 MB)]  [跳过此版本]  [在 GitHub 查看 ↗]         │
│    （若该 Release 暂未附带 Windows 安装包，主按钮为「前往下载页 ↗」）│
│  - 下载中：进度条 42% (7.4 / 17.6 MB)                    [取消]   │
│  - 已就绪：✓ 安装包已就绪 · SHA-256 已校验（或未附带校验清单标注）  │
│    （若有运行中应用，内联温馨提示将先停止运行中的应用）            │
│    [立即安装并重启]  [打开安装包目录]                              │
│  - 检查/下载失败：柔和错误提示 + [重试] + [打开 Releases 页面 ↗]  │
├───────────────────────────────────────────────────────────────────┤
│  项目与资源                                                       │
│  [GitHub 仓库 ↗]  [更新日志 ↗]  [问题反馈 ↗]  [开源许可 ↗]        │
│  [打开数据目录 (D:\AppKiln)]                                      │
└───────────────────────────────────────────────────────────────────┘
```

#### (3) 其他细节打磨
- **一键复制诊断摘要**：生成纯文本 Markdown/KV 摘要（版本、更新渠道、系统/架构、守护进程状态、网关状态、已装便携运行时列表、应用数量、KilnRoot 磁盘盘符但不含敏感路径或任何密钥），点击后按钮瞬时切换为「已复制 ✓」2 秒。
- **渠道切换即时联动**：在「关于」页将渠道从 `正式版` 切换为 `预览版`（或反之）后，自动保存设置并立即触发一次 `checkForUpdates(true)`，无需用户再手动点「检查更新」；若当前正在下载旧渠道安装包，先提示并自动取消旧下载再切换。
- **原生无障碍与双语一致**：
  - 开关沿用现有 `SettingsView` 的原生 `<input type="checkbox" switch />` 样式；
  - 渠道分段控件使用 `role="radiogroup"` + `aria-checked`（或原生按钮组配 `aria-pressed`）确保键盘与读屏完整可用；
  - 「复制诊断信息」「下载进度」「错误提示」配有 `aria-live="polite"` / `role="alert"`。
  - `zh-CN.json` 与 `en.json` 新增 `settings.sections.about`、`about.*`、`home.updateBanner.*` 全部键值并增加单测校验严格键对齐。

---

## 5. 测试与实机验证策略

1. **Rust 单元测试与本地 `axum` Mock 集成测试（`crates/kiln-host` + `crates/kiln-core` + `apps/appkilnd`）**：
   - `kiln-core`：`Settings` 旧 JSON（含 UTF-8 BOM）向后兼容默认 `autoUpdateEnabled: true`、`updateChannel: "stable"`、`skippedUpdateVersion: null`；`skippedUpdateVersion` 合法化校验。
   - `kiln-host::updater`：
     - SemVer 解析与排序（含 `v` 前缀、`beta.2 < beta.10 < rc.1 < release`、`+build` 忽略、非法 tag 跳过）；
     - 双渠道过滤（`stable` 忽略 prerelease；`preview` 取 prerelease 与 stable 中最高版本；无匹配或 404 返回 `UpToDate`）；
     - `If-None-Match` 304 缓存命中；
     - `githubProxyPrefix` 优先与失败自动回退直连；
     - 流式下载进度回调、中途取消清理 `.part`、`MZ` PE 头校验拦截 HTML 报错页、`SHA256SUMS.txt` 校验成功与篡改哈希 fail-closed 阻断。
   - `appkilnd`：RPC 状态机流转测试（`get_update_state` → `check_for_updates` → `download_update` → `skip_update_version`、渠道切换取消旧下载、与 `disk_saver` 并发互斥）。
2. **前端单元测试（`apps/web-ui` Vitest）**：
   - 纯函数测试：`hasActionableUpdate`、渠道/状态格式化、诊断摘要拼装（确认零密钥字段）；
   - `zh-CN.json` 与 `en.json` 严格键对齐与非空校验。
3. **真机桌面端实机体验与视觉核验**：
   - 构建并运行最新 `appkiln-studio.exe`，实机打开「设置 → 关于」验证：
     - 默认状态（空/无 Release 时温和展示「已是最新」）；
     - 切换 `正式版` / `预览版`、开关「自动检查更新」、点击「复制诊断信息」；
     - 配合本地 Mock Releases HTTP 服务实机演练「发现预览版更新 → 展示更新日志 → 实时进度下载 + SHA-256 校验通过 → 显示立即安装并重启 → 跳过此版本 / 恢复提醒」以及中/英文双语视觉检查（不触发真实覆盖安装），最后清理临时测试配置。

---

## 6. 留给实施者的自主空间（What's Left to the Builder）

- 具体的组件拆分粒度（如将「关于」页拆为独立的 `AboutSettingsSection.tsx` 组件以避免 `SettingsView.tsx` 过度膨胀）。
- 图标绘制细节（如在 `Icons.tsx` 新增 `InfoIcon`、`ExternalLinkIcon`、`ShieldCheckIcon` 等轻量内联 SVG）。
- 本地 Mock HTTP 测试的端口分配与最小合法 PE 测试样本构造。
- 错误文案在限流（403）、断网、超时、SHA-256 不匹配等分支的具体中英双语文案微调（需保持准确、简洁、友好）。
