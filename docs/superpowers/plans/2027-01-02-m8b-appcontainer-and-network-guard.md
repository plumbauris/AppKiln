# Fictil M8-B 实施计划：Windows AppContainer L2 隔离 × 文件夹 ACL 授权 × `FictilGuard` WFP 网络审计

- **对应设计文档**：`docs/superpowers/specs/2027-01-02-fictil-v04-universal-sandbox-design.md`（第 4.1 节 & 第 5 节 `M8-B`）
- **前置基线**：`main @ 838d175`（M8-A 全部 7 项任务完成并实机验证通过）
- **核心约束**：
  - 零内核驱动、零 DLL 注入：仅使用 Windows 官方用户态安全 API（AppContainer + NTFS DACL + `FWPM_SESSION_DYNAMIC` 纯用户态 WFP + Job Object）
  - 双态体验：纯静态/离线原生应用零管理员直接进入真 AppContainer；需要回环端口的 Web 后端在未装 `FictilGuard` 时优雅降级为 L1 + 按应用网关/WebView2 软过滤并引导一键安装护盾
  - 不重启热更新：运行中修改网络白名单、临时放行或永久拉黑即时生效
  - 全工作区 TDD + 真机红队测试 + 中英双语 i18n 严格键对齐

---

### Task 1: `fictil-sandbox` Windows AppContainer L2 驱动与文件夹 ACL 授权

**Files:**
- Modify: `Cargo.toml`（增补 `windows` 0.58 的 `Win32_Security_Isolation`、`Win32_NetworkManagement_WindowsFirewall`、`Win32_NetworkManagement_WindowsFilteringPlatform`、`Win32_System_Services`、`Win32_UI_Shell` 特性）
- Create: `crates/fictil-sandbox/src/win_appcontainer.rs`
- Modify: `crates/fictil-sandbox/src/job.rs`（抽象共享命令行/环境块构造辅助函数，避免重复）
- Modify: `crates/fictil-sandbox/src/lib.rs`
- Create: `crates/fictil-sandbox/tests/appcontainer_redteam.rs`

**Deliverables:**
- `WinAppContainerSandbox`（`id() == "win-appcontainer"`）：
  - `CreateAppContainerProfile` / `DeriveAppContainerSidFromAppContainerName` / `DeleteAppContainerProfile`（确定性档案名 `Fictil.App.<app_id>`）
  - NTFS DACL 精确授权：`<sandbox>/` 读写、`<FictilRoot>/{runtimes,store,shims}/` 只读执行、用户授权目录按 `ReadOnly` / `ReadWrite` 授放与精准撤销（拒绝系统敏感目录、`<FictilRoot>/config` 与符号链接/重解析点）
  - `CreateProcessW` + `STARTUPINFOEXW` + `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`（纯离线零能力 SID，联网/回环按需授 `InternetClient` + `PrivateNetworkClientServer`）+ 挂起态绑定 `JobObjectGuard`
- 真机内核级红队集成测试：验证沙盒内读写正常、越界读宿主机文件被内核拒绝、连宿主机 Named Pipe 被拒绝、写 `HKCU\...\Run` 被虚拟化/拒绝、纯离线断网、目录授权 `RO -> RW -> Revoke` 全闭环、`destroy_sandbox` 零残留

---

### Task 2: `fictil-gateway` 按应用出口域名白名单代理与实时审计

**Files:**
- Create: `crates/fictil-gateway/src/egress.rs`
- Modify: `crates/fictil-gateway/src/proxy.rs`
- Modify: `crates/fictil-gateway/src/pac.rs`
- Modify: `crates/fictil-gateway/src/server.rs`
- Modify: `crates/fictil-gateway/src/lib.rs`
- Create: `crates/fictil-gateway/tests/egress_proxy.rs`

**Deliverables:**
- `AppEgressPolicy`、`EgressPolicyRegistry`、`EgressCredentials`、`NetworkAuditSink`、`matches_domain_pattern`（精确域名 + `*.example.com` 通配符 + 私有/回环/链路本地 SSRF 防护）
- 支持通过 `Proxy-Authorization: Basic <app_id>:<token>` 识别应用身份的 HTTP 正向代理与 HTTPS `CONNECT` 透明隧道
- 零重启热更新（`update_egress_policy`、`allow_session_domain`、`block_domain`）与实时 `NetworkAuditEvent` 回调

---

### Task 3: `apps/fictil-guard` 可选纯用户态 WFP 护盾服务与客户端

**Files:**
- Modify: `Cargo.toml`（新增 workspace member `apps/fictil-guard`）
- Create: `apps/fictil-guard/Cargo.toml`
- Create: `apps/fictil-guard/src/{main,service,wfp,ipc}.rs`
- Create: `crates/fictil-sandbox/src/guard_client.rs`
- Modify: `crates/fictil-sandbox/src/lib.rs`
- Modify: `apps/fictil-studio/nsis/hooks.nsh`（卸载自动清理 `FictilGuard` 服务）

**Deliverables:**
- `fictil-guard.exe`（`--service` / `--install` / `--uninstall` / `--status`）：纯用户态 `FWPM_SESSION_DYNAMIC` 会话，崩溃/停止自动清空全部规则；按 `FWPM_CONDITION_ALE_PACKAGE_ID`（AppContainer SID）与 `FWPM_CONDITION_ALE_APP_ID` 实施回环豁免、仅放行网关与自身后端端口、阻断直连外网与横向本地端口探测
- `FictilGuardClient`：免管理员探活、策略热下发、一次性 UAC 提权安装/卸载

---

### Task 4: `fictil-agent` 导入前静态安全体检与最紧默认权限推荐

**Files:**
- Create: `crates/fictil-agent/src/security_audit.rs`
- Modify: `crates/fictil-agent/src/onboarding.rs`
- Modify: `crates/fictil-agent/src/lib.rs`
- Create: `crates/fictil-agent/tests/security_audit.rs`

**Deliverables:**
- 扫描 `package.json` 生命周期脚本、常见遥测/埋点 SDK、外联域名分类（API / Auth / CDN / Telemetry / Unknown）、混淆执行、敏感宿主机路径与 PE `requireAdministrator` 标记
- 输出红/黄/绿 `SecurityAuditReport` 并自动生成最紧默认 `DeclaredPermissions`（纯本地默认 `offline`，带 API/登录默认 `allowlist` 且自动剔除遥测域名）

---

### Task 5: `fictil-runner` + `fictil-window` WebView2 按应用网络拦截与热更新

**Files:**
- Modify: `crates/fictil-window/src/bridge.rs`
- Create: `apps/fictil-runner/src/network_filter.rs`
- Modify: `apps/fictil-runner/src/control_ipc.rs`
- Modify: `apps/fictil-runner/src/web_mode.rs`
- Modify: `apps/fictil-runner/src/widget_host_mode.rs`
- Modify: `apps/fictil-runner/src/main.rs`

**Deliverables:**
- `RunnerNetworkPolicy` 与 `RunnerEventPayload::NetworkBlocked`
- 在独立 `web` 模式与共享 `widget-host` 模式的每个 `ICoreWebView2` 上注册 `WebResourceRequested` 过滤器，按 `app_id` 实时执行 `offline` / `allowlist` / `full` 拦截与上报，并支持 `update_network_policy` 零重启热推

---

### Task 6: `apps/fictild` 安全 RPC、双态降级调度、实时拦截提醒与卸载清理

**Files:**
- Create: `apps/fictild/src/rpc/security.rs`
- Modify: `apps/fictild/src/rpc/{mod,apps,companion}.rs`
- Modify: `apps/fictild/src/supervisor/{state,launch,byok}.rs`
- Modify: `apps/fictild/src/{daemon,window_hub,widget_host}.rs`
- Create: `apps/fictild/tests/m8b_security_rpc.rs`

**Deliverables:**
- `ManagedAppSupervisor` 同时注册 `WinAppContainerSandbox` 与 `WinUserlandSandbox`，实现离线零管理员 L2 与无护盾 Web 后端优雅降级
- 新增安全 RPC：`get_app_permissions`、`update_app_permissions`、`grant_app_folder`、`revoke_app_folder`、`list_network_audit_events`、`poll_network_alerts`、`resolve_network_alert`、`run_security_audit`、`get_guard_status`、`install_fictil_guard`、`uninstall_fictil_guard`
- `teardown_and_uninstall_app` 自动调用 `destroy_sandbox`、撤销网关出口策略与清理 WFP 规则

---

### Task 7: `apps/fictil-studio` + `apps/web-ui` 人话权限卡、实时拦截提醒与全量验证

**Files:**
- Modify: `apps/fictil-studio/src/{commands,main}.rs`
- Modify: `apps/web-ui/src/lib/fictilApi.ts`
- Create: `apps/web-ui/src/components/AppPermissionsModal.tsx`
- Create: `apps/web-ui/src/components/NetworkAlertToast.tsx`
- Modify: `apps/web-ui/src/components/{AppCard,SettingsView}.tsx`
- Modify: `apps/web-ui/src/pages/{StudioDashboard,PillView}.tsx`
- Modify: `apps/web-ui/src/i18n/locales/{zh-CN,en}.json`
- Create: `apps/web-ui/src/__tests__/m8b_security.test.ts`

**Deliverables:**
- 人话「应用权限卡」（文件视野与目录授权、网络策略与白名单、安全体检、可选护盾开关）与胶囊/主页非打扰实时外联拦截轻提醒（支持本次放行/加入白名单/永久拦截，零重启生效）
- 全工作区 Rust + 前端测试 + 真机红队验收全部通过
