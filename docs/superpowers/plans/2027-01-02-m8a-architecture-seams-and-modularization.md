# M8-A（架构接缝加固与守护进程模块解耦）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在正式落地 M8-B（L2 AppContainer + WFP 网络护盾）与 M9–M11（多语言内部工具链 + `.exe` + 面向 B 端生态）之前，以**零对外功能回退、100% 向后兼容 `v0.1`–`v0.3`** 的原则，把当前 `v0.3.0-beta.1`（Fictil `9f973bd`）代码库中的 7 条防重构核心接缝全部拆松到位，为后续全部里程碑建立可插拔、低耦合的工程骨架。

**Architecture:**
1. **`fictil-core`**：扩展 100% 向后兼容 `schemaVersion: 1` 的蓝图清单模型（`AppKind::{Cli, Service}`、`AppMode`、`SurfaceKind`、`RuntimeSpec.toolchains`、`BuildSpec.output_binary`、`ServiceSpec`、`RouteRule`、`DeclaredPermissions`、`CapabilitySet`、`ShutdownSpec` 与面向灵动胶囊上下文唤起的 `triggers`）；拆出本机状态文件 `<sandbox>/.fictil/local-state.json`（`AppLocalState`）；在 `registry.db` 幂等追加 `app_permissions` / `network_audit_events` 表及 `apps.sync_id` 跨设备全局 UUID 列；在 `settings.rs` 明确区分可同步偏好与本机私有字段（`PortableSettings`）；在 `secrets.rs` / `root.rs` 抽出平台边界 Trait（`SecretVaultBackend`、平台路径校验拆解）。
2. **`fictil-ipc`**：抽象传输层 `IpcTransport` 边界，默认保留 Windows Named Pipe 实现（为未来 macOS/Linux Unix Domain Socket 留插槽）。
3. **`fictil-gateway`**：扩展 `UpstreamTarget` 支持非回环 `HttpEndpoint { host, port, tls }` 与路径前缀分流 `MultiRoute`，并预留按应用 `/pac/<app-id>.js` 路由入口。
4. **`fictil-sandbox`**：新增数据驱动 `ToolchainId` / `TargetTriple` / `ToolchainCatalog`（保留 `RuntimeKind` 双向桥接）；为 `SandboxDriver` Trait 增补带默认实现的生命周期与权限钩子（`prepare_sandbox`、`destroy_sandbox`、`graceful_stop`、`apply_folder_grants`）；新增 `SandboxDriverRegistry` 支持多驱动同机并存。
5. **`fictil-snapshot`**：在 Shadow Git 增加上游基线轨道 `refs/fictil/upstream`（`pin_upstream_ref` / `upstream_rev`）并在首次导入基线提交时自动锚定。
6. **`apps/fictild`**：将巨石文件 `app_runner.rs`（3,582 行）与 `daemon.rs`（6,644 行）机械拆分为领域子模块 `supervisor/` 与 `rpc/`，并把 `ManagedAppSupervisor` 从硬编码 `Arc<WinUserlandSandbox>` 切换为 `Arc<SandboxDriverRegistry>`。

**Tech Stack:** Rust workspace (`fictil-core`, `fictil-ipc`, `fictil-gateway`, `fictil-sandbox`, `fictil-snapshot`, `fictil-agent`, `fictild`), SQLite (`rusqlite`), Tokio, Hyper/Axum, Windows Win32 API (`windows 0.58`), PowerShell 5.1.

**Spec:** `docs/superpowers/specs/2027-01-02-fictil-v04-universal-sandbox-design.md`

---

## Global Constraints

- **严格零功能回退**：M8-A 是纯架构接缝加固与模块解耦，不得改变既有 `v0.3.0-beta.1` 的任意 RPC 协议名称、返回字段语义、桌面小组件、灵动胶囊、伴生窗或安装/卸载行为。
- **100% 向后兼容存量数据**：既有 `v0.1`–`v0.3` 的 `fictil.manifest.json`（含 `staticDist`、仅含 `node`/`python`、无新字段）、`settings.json` 与 `registry.db` 必须无痛加载、不得报错。
- **UTF-8 BOM 剥离**：所有新增 JSON 读取路径（特别是 `AppLocalState::load` 与 `ToolchainCatalog`）必须先调用 `.trim_start_matches('\u{feff}')`。
- **路径与符号链接安全**：所有新增加的相对路径字段（如 `build.outputBinary`、`local-state.json`、`services[*].cwd`）均须做路径遍历与 NTFS 重解析点（symlink/junction）防护校验。
- **保持 Windows 家庭版零管理员运行**：M8-A 不引入任何 UAC 或新系统服务（`FictilGuard` 属于 M8-B）。
- **Git 提交规范**：所有提交（含子代理创建的提交）必须遵循 Conventional Commits + 中文主题格式：`<type>(<scope>): <中文简明描述>`，禁止英文提交主题。

## Review Focus

1. **旧版 `BuildSpec` 兼容性**：`v0.1`–`v0.3` 所有前端配方清单均写 `"staticDist": "dist"` 且无 `outputBinary`；将其改为 `Option<String>` 后，序列化时 `skip_serializing_if = "Option::is_none"`，反序列化旧清单必须保留 `static_dist == Some("dist")` 且校验要求 `static_dist` 与 `output_binary` 至少存在其一（Task 1）。
2. **`RuntimeSpec` 双向兼容**：旧清单写 `runtimes: { "node": "22", "python": null }`，新清单可写 `runtimes.toolchains: { "go": "1.24" }`；`effective_toolchains()` 必须按确定性合并规则输出统一 `BTreeMap<String, String>`，且不破坏既有直接读取 `spec.node` / `spec.python` 的所有调用方（Task 1 & Task 4）。
3. **蓝图与本机态严格隔离**：`<sandbox>/.fictil/local-state.json` 必须落盘在 `.fictil/` 内（天然受 `ToolPolicyGate` 禁止 AI 读写），且采用原子写入（`write_atomic`），绝不反向污染 `fictil.manifest.json`（Task 1）。
4. **`MultiRoute` 前缀匹配边界**：`/api` 路由必须匹配 `/api` 与 `/api/...`，绝不能误匹配 `/apiv2`；规则按前缀长度降序匹配，且 `/` 兜底规则优先级最低（Task 3）。
5. **Shadow Git `refs/fictil/upstream` 幂等性与不伤回滚**：重复调用 `init_or_sync` 或多次 AI 改造提交绝不可覆写已锚定的 `refs/fictil/upstream`；现有 `list_snapshots` 与 `rollback` 不得因新增 ref 出现重复条目或异常清理（Task 5）。
6. **`daemon.rs` 与 `app_runner.rs` 拆分的锁序与死锁安全**：拆分为 `rpc/` 与 `supervisor/` 子模块时，严禁改变既有的 `apps` / `launch_locks` / `registry` 获取顺序，所有 `fictild` 既有集成测试（`daemon_lifecycle`、`m1_onboarding_rpc`、`m2_companion_and_hybrid`、`m3_host_lifecycle`、`m4_release_regression`、`m5_pill_and_theme`、`ai_catalog_rpc`、`studio_assistant_rpc`）必须零修改全绿（Task 6）。

---

## File Structure

- `crates/fictil-core/src/permissions.rs`（新建）：`IsolationLevel`、`NetworkPolicy`、`CapabilitySet`、`DeclaredPermissions`、`GrantedFolder`、`AppPermissionsRecord`、`NetworkAuditEvent`、`AppLocalState`（读写 `<sandbox>/.fictil/local-state.json`）。
- `crates/fictil-core/src/manifest.rs`、`registry.rs`、`settings.rs`、`secrets.rs`、`root.rs`、`lib.rs`（修改）：扩展蓝图清单字段（含 `triggers`）、`registry.db` 增量表与 `apps.sync_id` 幂等列迁移、`Settings` 可同步/本机字段划分（`PortableSettings`）、`SecretVaultBackend` Trait（`WinDpapiVault`）与平台路径校验拆分。
- `crates/fictil-ipc/src/transport.rs`（新建）与 `lib.rs`（修改）：抽象 `IpcTransport` Trait 与默认 `NamedPipeTransport` 封装。
- `crates/fictil-gateway/src/routes.rs`、`pac.rs`、`proxy.rs`、`server.rs`、`lib.rs`（修改）：扩展 `UpstreamTarget` 支持 `HttpEndpoint` 与 `MultiRoute`，支持 `/pac/<app-id>.js` 路径路由。
- `crates/fictil-sandbox/src/toolchain.rs`（新建）、`registry.rs`（新建）、`driver.rs`、`runtime.rs`、`win_userland.rs`、`lib.rs`（修改）：`ToolchainId` / `TargetTriple` / `ToolchainCatalog` 兼容桥接、`SandboxDriver` 默认钩子与 `SandboxDriverRegistry`。
- `crates/fictil-snapshot/src/git.rs`、`lib.rs`（修改）及 `crates/fictil-agent/src/onboarding.rs`（微调）：新增 `UPSTREAM_REF = "refs/fictil/upstream"`、`pin_upstream_ref`、`upstream_rev`。
- `apps/fictild/src/supervisor/{mod,state,launch,build,byok,logs}.rs`（新建，取代巨石 `app_runner.rs` 并接入 `SandboxDriverRegistry`）。
- `apps/fictild/src/rpc/{mod,system,apps,widgets,companion,assistant,ai,updater}.rs`（新建，从巨石 `daemon.rs` 拆出按领域路由的处理函数）。
- `docs/manifest-schema.md`（修改）：同步记录 `schemaVersion: 1` 新增可选字段规范。

---

### Task 1: `fictil-core` 蓝图/本机态分离、能力权限模型、平台边界 Trait 与 `registry.db` 增量表

**Files:**
- Create: `crates/fictil-core/src/permissions.rs`
- Modify: `crates/fictil-core/src/manifest.rs`
- Modify: `crates/fictil-core/src/registry.rs`
- Modify: `crates/fictil-core/src/settings.rs`
- Modify: `crates/fictil-core/src/secrets.rs`
- Modify: `crates/fictil-core/src/root.rs`
- Modify: `crates/fictil-core/src/lib.rs`

**Interfaces:**
- Produces:
  - `fictil_core::AppKind::{Web, NativeGui, Cli, Service}`
  - `fictil_core::AppMode::{Source, PrebuiltExe}`（默认 `Source`）
  - `fictil_core::SurfaceKind::{WebWindow, DesktopWidget, NativeOverlay, TerminalWindow, Headless}`
  - `fictil_core::IsolationLevel::{AppContainer, UserlandCompat, HostUser, HostAdmin}`（默认 `AppContainer`）
  - `fictil_core::NetworkPolicy::{Offline, Allowlist, Full}`（默认 `Offline`）
  - `fictil_core::{CapabilitySet, DeclaredPermissions, GrantedFolder, FolderAccessMode, AppPermissionsRecord, NetworkAuditEvent, AppLocalState}`
  - `fictil_core::{ServiceSpec, RouteRule, ShutdownSpec, TriggerRule, TriggerInputKind}`
  - `fictil_core::RuntimeSpec::effective_toolchains(&self) -> BTreeMap<String, String>`
  - `fictil_core::BuildSpec { cmd, args, static_dist: Option<String>, output_binary: Option<String> }`
  - `fictil_core::AppRecord.sync_id: Option<String>`（`RegistryDb::open` 幂等补齐 `apps.sync_id` 列并在新建写入时生成稳定 UUID）
  - `fictil_core::PortableSettings` 与 `Settings::to_portable(&self) -> PortableSettings`
  - `fictil_core::SecretVaultBackend` Trait + `WinDpapiVault`
  - `fictil_core::RegistryDb::{upsert_app_permissions, get_app_permissions, record_network_audit_event, list_network_audit_events}`

- [ ] **Step 1: 编写失败测试覆盖旧清单向后兼容、新字段校验、本机态隔离、旧库迁移、`PortableSettings` 与 `WinDpapiVault`**
- [ ] **Step 2: 运行 `cargo test -p fictil-core` 确认失败**
- [ ] **Step 3: 实现 `permissions.rs`、`manifest.rs`、`registry.rs`、`settings.rs`、`secrets.rs`、`root.rs` 与 `lib.rs` 重导出**
- [ ] **Step 4: 适配工作区受 `BuildSpec.static_dist` 与 `AppKind` 影响的调用方，运行 `cargo test -p fictil-core; cargo check --workspace` 验证通过**
- [ ] **Step 5: 提交 `refactor(core): 扩展蓝图清单能力模型、分离本机态并建立平台抽象边界`**

---

### Task 2: `fictil-ipc` 传输层 `IpcTransport` 抽象边界

**Files:**
- Create: `crates/fictil-ipc/src/transport.rs`
- Modify: `crates/fictil-ipc/src/lib.rs`

**Interfaces:**
- Produces: `fictil_ipc::{IpcEndpoint, IpcTransport, NamedPipeTransport}`

- [ ] **Step 1: 在 `crates/fictil-ipc/tests/pipe_ipc.rs` 添加 `IpcTransport` 端点与往返失败测试**
- [ ] **Step 2: 运行 `cargo test -p fictil-ipc` 确认失败**
- [ ] **Step 3: 实现 `crates/fictil-ipc/src/transport.rs` 并在 `lib.rs` 重导出（100% 兼容既有 `IpcServer`/`IpcClient`）**
- [ ] **Step 4: 运行 `cargo test -p fictil-ipc` 验证通过**
- [ ] **Step 5: 提交 `refactor(ipc): 抽象 IpcTransport 传输层边界以预留跨平台通信插槽`**

---

### Task 3: `fictil-gateway` 多前缀路由、非回环上游与按应用 PAC 路径接缝

**Files:**
- Modify: `crates/fictil-gateway/src/routes.rs`
- Modify: `crates/fictil-gateway/src/pac.rs`
- Modify: `crates/fictil-gateway/src/proxy.rs`
- Modify: `crates/fictil-gateway/src/server.rs`
- Modify: `crates/fictil-gateway/src/lib.rs`

**Interfaces:**
- Produces: `fictil_gateway::{RouteTarget, PrefixRoute}`, `UpstreamTarget::{HttpEndpoint, MultiRoute}`, `UpstreamTarget::resolve_for_path`, `GatewayServer::app_pac_url`

- [ ] **Step 1: 编写多前缀路由段边界防误匹配、`/pac/<app-id>.js` 与 `HttpEndpoint` 失败测试**
- [ ] **Step 2: 运行 `cargo test -p fictil-gateway` 确认失败**
- [ ] **Step 3: 实现 `routes.rs`、`pac.rs`、`proxy.rs`、`server.rs` 与 `lib.rs` 扩展**
- [ ] **Step 4: 运行 `cargo test -p fictil-gateway` 验证通过**
- [ ] **Step 5: 提交 `feat(gateway): 扩展多前缀路由、非回环上游与按应用 PAC 路径接缝`**

---

### Task 4: `fictil-sandbox` 数据驱动工具链目录与多驱动注册表 `SandboxDriverRegistry`

**Files:**
- Create: `crates/fictil-sandbox/src/toolchain.rs`
- Create: `crates/fictil-sandbox/src/registry.rs`
- Modify: `crates/fictil-sandbox/src/driver.rs`
- Modify: `crates/fictil-sandbox/src/runtime.rs`
- Modify: `crates/fictil-sandbox/src/win_userland.rs`
- Modify: `crates/fictil-sandbox/src/lib.rs`

**Interfaces:**
- Produces: `fictil_sandbox::{TargetTriple, ToolchainId, ToolchainDescriptor, ToolchainInstallerKind, ToolchainCatalog, SandboxDriverRegistry}` 及 `SandboxDriver` 默认钩子方法（`prepare_sandbox`、`destroy_sandbox`、`graceful_stop`、`apply_folder_grants`）

- [ ] **Step 1: 编写 `ToolchainId`/`ToolchainCatalog` 与 `SandboxDriverRegistry` 多驱动路由失败测试**
- [ ] **Step 2: 运行 `cargo test -p fictil-sandbox` 确认失败**
- [ ] **Step 3: 实现 `toolchain.rs`、`registry.rs` 并更新 `driver.rs`、`runtime.rs`、`lib.rs`（100% 兼容既有 `RuntimeKind`/`RuntimeManager`）**
- [ ] **Step 4: 运行 `cargo test -p fictil-sandbox` 验证通过**
- [ ] **Step 5: 提交 `refactor(sandbox): 引入数据驱动工具链目录与多驱动注册表 SandboxDriverRegistry`**

---

### Task 5: `fictil-snapshot` Shadow Git 上游基线轨道（`refs/fictil/upstream`）

**Files:**
- Modify: `crates/fictil-snapshot/src/git.rs`
- Modify: `crates/fictil-snapshot/src/lib.rs`
- Modify: `crates/fictil-agent/src/onboarding.rs`

**Interfaces:**
- Produces: `fictil_snapshot::UPSTREAM_REF = "refs/fictil/upstream"`, `SnapshotEngine::{pin_upstream_ref, upstream_rev}`

- [ ] **Step 1: 在 `crates/fictil-snapshot/tests/snapshot_safety.rs` 编写 `refs/fictil/upstream` 幂等锚定与回滚无干扰失败测试**
- [ ] **Step 2: 运行 `cargo test -p fictil-snapshot` 确认失败**
- [ ] **Step 3: 实现 `pin_upstream_ref`/`upstream_rev` 并在 `onboarding.rs` 首次基线提交后锚定**
- [ ] **Step 4: 运行 `cargo test -p fictil-snapshot; cargo test -p fictil-agent` 验证通过**
- [ ] **Step 5: 提交 `feat(snapshot): 在 Shadow Git 新增 refs/fictil/upstream 上游基线轨道`**

---

### Task 6: 拆解 `apps/fictild` 巨石文件（`supervisor/` 与 `rpc/`）并切换至 `SandboxDriverRegistry`

**Files:**
- Replace `apps/fictild/src/app_runner.rs` with `apps/fictild/src/supervisor/{mod,state,launch,build,byok,logs}.rs`
- Slim `apps/fictild/src/daemon.rs` and create `apps/fictild/src/rpc/{mod,system,apps,widgets,companion,assistant,ai,updater}.rs`
- Modify `apps/fictild/src/main.rs`

- [ ] **Step 1: 编写 `ManagedAppSupervisor` 通过 `SandboxDriverRegistry` 路由与多驱动共存的失败测试**
- [ ] **Step 2: 拆解 `app_runner.rs` 至 `supervisor/` 子模块并迁移至 `Arc<SandboxDriverRegistry>`，运行 `cargo test -p fictild --lib` 验证**
- [ ] **Step 3: 按领域拆解 `daemon.rs` 至 `rpc/` 子模块（严格保持锁序与全部 RPC 契约字节级兼容）**
- [ ] **Step 4: 运行 `cargo test -p fictild` 验证全部单元与集成测试 100% 通过**
- [ ] **Step 5: 提交 `refactor(daemon): 拆分守护进程领域模块并切换为多沙盒驱动注册表`**

---

### Task 7: 同步清单文档并执行全工作区回归验收

**Files:**
- Modify: `docs/manifest-schema.md`

- [ ] **Step 1: 更新 `docs/manifest-schema.md` 补充 `schemaVersion: 1` 新增可选字段（含 `triggers`）与蓝图/本机态边界说明**
- [ ] **Step 2: 运行全工作区验收：`cargo check --workspace`、`cargo test --workspace`、`pnpm --dir apps/web-ui test`、`pnpm --dir apps/web-ui build`**
- [ ] **Step 3: 提交 `docs(manifest): 补充 M8-A 蓝图清单可选扩展字段与本机态分离规范`**
