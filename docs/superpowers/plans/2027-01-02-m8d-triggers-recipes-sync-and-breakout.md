# Fictil M8-D 实施计划：灵动胶囊上下文直达 × `.fictil` 安全配方流转 × 上游三方合并 × 一句话捏造与高级宿主机模式

- **对应设计文档**：`docs/superpowers/specs/2027-01-02-fictil-v04-universal-sandbox-design.md`（第 4.3、4.4 节及第 5 节 `M11`）
- **前置基线**：`main @ 9759170`（M8-A + M8-B + M8-C 全部完成并实机验证通过：488 Rust + 155 Web UI 测试）
- **核心目标**：
  1. **灵动胶囊上下文直达（uTools 级高频交互 + 零整盘暴露）**：基于蓝图 `triggers`（文件后缀 / 剪贴板文本 / 图片 / 受限正则）在灵动胶囊中自动匹配沙盒应用，唤起时对目标单文件授予临时只读 AppContainer ACL（应用退出自动回收），并安全传递触发载荷。
  2. **`.fictil` 便携安全配方包导出与导入**：基于蓝图/本机态分离与 `refs/fictil/upstream`，一键导出零个人数据、零密钥、零本机路径的轻量 `.fictil` 包；导入前自动执行静态安全体检并推荐最紧权限。
  3. **上游开源同步三方合并**：依托 Shadow Git 的 `refs/fictil/upstream` 基线轨道，自动先打安全回滚点、安全拉取上游新版并执行三方合并，无冲突自动前进基线，有冲突清晰回报并可交由 AI 伴生助手消化或一键回滚。
  4. **面向大众的「一句话捏造」向导**：在导入弹框首推零技术黑话入口，输入自然语言描述并选择「独立窗口」或「桌面透明小组件」，秒建对应坯子并自动进入 AI 工坊完成定制。
  5. **克制折叠的高级宿主机工具模式**：`host_user` / `host_admin` 驱动（`HostToolSandbox`）默认隐藏在设置页「高级开发者选项」开关之后，启用需红字风险确认，停止优先 `WM_CLOSE` 优雅退出。

---

### Task 1: `fictil-core` + `fictil-sandbox` 单文件临时 ACL 与 `HostToolSandbox` 驱动
- Modify `crates/fictil-core/src/settings.rs`（新增 `advanced_developer_mode: bool`，默认 `false`）
- Modify `crates/fictil-sandbox/src/win_appcontainer.rs`（新增 `validate_grantable_host_file`、`grant_ephemeral_file`、`revoke_ephemeral_files` 并在停止/销毁时自动回收）
- Create `crates/fictil-sandbox/src/host_tool.rs`（实现 `HostToolSandbox`，支持 `host_user` + `JobObjectGuard` + `WM_CLOSE` 优雅退出，以及 `host_admin` 的显式 `ShellExecuteExW("runas")`）
- Modify `crates/fictil-sandbox/src/lib.rs` & `apps/fictild/src/supervisor/state.rs`（注册 `HostToolSandbox`）
- Create `crates/fictil-sandbox/tests/m8d_ephemeral_and_host_tool.rs`

### Task 2: `fictil-snapshot` 上游三方合并（`refs/fictil/upstream`）与差量补丁导出
- Modify `crates/fictil-snapshot/src/{lib,git}.rs`（新增 `export_upstream_patch` 与 `sync_upstream_and_merge`，含自动安全回滚点、隔离拉取、三方合并与冲突检测）
- Create `crates/fictil-snapshot/tests/m8d_upstream_sync.rs`

### Task 3: `fictil-agent` `.fictil` 安全配方包导出/导入与「一句话捏造」坯子选择器
- Create `crates/fictil-agent/src/recipe_pkg.rs`（零隐私/零密钥导出、ZIP 安全校验体检与导入、`select_starter_for_prompt`）
- Modify `crates/fictil-agent/src/{lib,importer}.rs`（新增 `ImportSource::FictilPackage`）
- Create `crates/fictil-agent/tests/m8d_recipe_pkg_and_prompt.rs`

### Task 4: `apps/fictild` 触发器调度、配方包、上游同步与一句话捏造 RPC
- Create `apps/fictild/src/rpc/triggers.rs`（`match_triggers`、`invoke_trigger` 含单文件临时 ACL 授权）
- Create `apps/fictild/src/rpc/ecosystem.rs`（`export_fictil_package`、`inspect_fictil_package`、`sync_app_upstream`、`create_app_from_prompt`）
- Modify `apps/fictild/src/rpc/{mod,apps}.rs`（注册 6 个新 RPC 与 `import_source("fictil_package")`）
- Create `apps/fictild/tests/m8d_ecosystem_rpc.rs`

### Task 5: `apps/fictil-studio` 系统剪贴板上下文读取、`.fictil` 对话框与 Tauri 桥接
- Modify `apps/fictil-studio/src/{commands,main}.rs`（新增 `read_clipboard_context`、`pick_fictil_package_file`、`save_fictil_package_file` 及全部 M8-D 命令桥接）

### Task 6: `apps/web-ui` 灵动胶囊上下文直达、一句话捏造、配方流转、上游同步与高级模式门控
- Modify `apps/web-ui/src/lib/fictilApi.ts`
- Modify `apps/web-ui/src/pages/PillView.tsx`（拖放文件 + 一键读取剪贴板 + `match_triggers` 匹配芯片与单文件临时授权直达）
- Modify `apps/web-ui/src/components/ImportModal.tsx`（新增「一句话捏造」与「.fictil 配方包」页签）
- Modify `apps/web-ui/src/components/{AppCard,SettingsView,AppPermissionsModal}.tsx` & `apps/web-ui/src/pages/StudioDashboard.tsx`（导出配方包、同步上游更新、高级开发者模式开关与红字风险确认）
- Modify `apps/web-ui/src/i18n/locales/{zh-CN,en}.json`（严格键对齐）
- Create `apps/web-ui/src/__tests__/m8d_ecosystem.test.ts`

### Task 7: 全工作区回归测试与 M8-D 真机端到端验收
- `cargo test --workspace` 全绿零警告 + `pnpm --dir apps/web-ui test && build` + `cargo build --workspace`
- 执行 `scratch/live_verify_m8d.mjs` 实机验证触发器单文件临时 ACL 唤起、`.fictil` 零隐私导出导入、上游三方合并及一句话捏造全链路。
