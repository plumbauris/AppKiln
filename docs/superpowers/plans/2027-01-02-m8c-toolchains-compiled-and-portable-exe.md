# Fictil M8-C 实施计划：全内置多语言工具链池 × 编译型项目两阶段隔离构建 × 便携 `.exe` 托管与 CLI 壳化

- **对应设计文档**：`docs/superpowers/specs/2027-01-02-fictil-v04-universal-sandbox-design.md`（第 4.2、4.3 节及第 5 节 `M9` + `M10` 融合落地）
- **前置基线**：`main @ be84cbb`（M8-A + M8-B 全部完成并实机验证通过：475 Rust + 152 Web UI 测试）
- **核心约束**：
  - **零宿主机环境污染**：Go / CMake / Ninja / LLVM-MinGW / 便携 MSVC+WinSDK / Rust (`rustup+cargo`) / `sccache` / `.NET SDK` 100% 安装在 `<FictilRoot>/runtimes/`，缓存全部隔离在 `<FictilRoot>/store/`，绝不写入 `%USERPROFILE%\.cargo`、`.rustup`、`C:\Program Files` 或系统 `PATH`
  - **合规与透明**：专有 `MSVC + Windows SDK` 绝不随仓库分发，必须在 UI 显式确认微软官方许可协议（`licenseAccepted: true`）后直连微软官方 VS Release Manifest 纯用户态解包
  - **编译期防投毒**：两阶段隔离构建——依赖拉取阶段仅放行包仓库/镜像域名，源码编译阶段在 `WinAppContainerSandbox` 内默认断网执行
  - **克制且优雅的 `.exe` 托管**：免提权绿色单文件 `.exe` 默认进 AppContainer L2 + PE 图标提取 + `WM_CLOSE` 优雅停止；Console CLI `.exe` 支持一键生成零 Shell 拼接的可塑 Web GUI 壳

---

### Task 1: `fictil-sandbox` 全内置多语言工具链池与隔离环境变量

**Files:**
- Modify: `crates/fictil-core/src/manifest.rs`（`PROTECTED_MANIFEST_ENV_KEYS` 增补 Go/Rust/C++/MSVC/.NET 隔离变量）
- Modify: `crates/fictil-sandbox/src/toolchain.rs`（扩展 `ToolchainCatalog::default_windows_x64()` 覆盖 `uv`/`node`/`pnpm`/`git`/`go`/`cmake`/`ninja`/`llvm-mingw`/`rust`/`sccache`/`msvc`/`dotnet`）
- Create: `crates/fictil-sandbox/src/toolchain_manager.rs`（`ToolchainManager`、`ToolchainStatus`、下载校验解包、`rustup-init` 内部引导、微软 VS Manifest 协议门控解包、独立占用计量与一键卸载）
- Modify: `crates/fictil-sandbox/src/env.rs`（`EnvBuilder` 注入全工具链隔离环境变量、国内镜像与内置 `PATH`）
- Modify: `crates/fictil-sandbox/src/{win_userland,win_appcontainer,lib}.rs`（`ensure_runtimes` 与 `resolve_program` 支持 `toolchains` 映射）
- Create: `crates/fictil-sandbox/tests/toolchain_manager.rs`

### Task 2: `fictil-host` PE 元数据/签名检查与图标提取 + `WM_CLOSE` 优雅停止

**Files:**
- Create: `crates/fictil-host/src/pe_inspect.rs`（纯 Rust PE32/PE32+ 解析：SHA-256、GUI/Console 子系统、位宽、`requireAdministrator`、Authenticode 签名检测 + Win32 高清 `.ico` 提取）
- Modify: `crates/fictil-host/src/{icon,storage,lib}.rs`（`ensure_app_icon` 自动从 `.exe` 提取图标；`storage` 计量并清理新工具链缓存）
- Modify: `crates/fictil-sandbox/src/{job,win_userland,win_appcontainer}.rs`（实现 `graceful_stop` 先发 `WM_CLOSE` 等待优雅退出再兜底 `terminate_tree`）

### Task 3: `fictil-agent` 编译型项目识别、便携 `.exe` 导入与 CLI 可塑 Web 壳生成器

**Files:**
- Modify: `crates/fictil-agent/src/scanner.rs`（识别 Go / Rust / CMake C++ / .NET 与便携 `.exe`，返回 `required_toolchains` 与精确技术栈）
- Modify: `crates/fictil-agent/src/importer.rs`（新增 `ImportSource::PortableExe`，复制 `.exe`、提取 PE 图标、生成预建清单与可选零 Shell 拼接 CLI Web GUI 壳）
- Modify: `crates/fictil-agent/src/policy.rs`（放行沙盒内安全编译命令，阻断危险参数与 Shell 逃逸）
- Create: `crates/fictil-agent/tests/m8c_compiled_and_exe.rs`

### Task 4: `fictild` 两阶段离线编译（`outputBinary`）与多服务进程图（`services[]` + `routes[]`）

**Files:**
- Modify: `apps/fictild/src/supervisor/{build,launch,state}.rs`（支持 `outputBinary` 两阶段构建：fetch 白名单 + AppContainer 离线 compile；增量重编优雅重启；多服务 `services[]` 顺序启动与 `MultiRoute` 网关绑定；停止走 `graceful_stop`）

### Task 5: `fictild` 工具链管理与便携 `.exe` RPC

**Files:**
- Create: `apps/fictild/src/rpc/toolchains.rs`（`list_toolchains`、`ensure_toolchain`、`uninstall_toolchain`、`inspect_portable_exe`）
- Modify: `apps/fictild/src/rpc/{mod,apps}.rs`（注册新 RPC 与 `import_source(source_type: "portable_exe")`）
- Create: `apps/fictild/tests/m8c_toolchains_and_exe.rs`

### Task 6: `apps/fictil-studio` + `apps/web-ui` 工具链管理中心与便携 `.exe` 导入界面

**Files:**
- Modify: `apps/fictil-studio/src/{commands,main}.rs`（桥接新命令 + 原生 `.exe` 文件选择器 `pick_exe_file`）
- Modify: `apps/web-ui/src/lib/fictilApi.ts`
- Modify: `apps/web-ui/src/components/{SettingsView,ImportModal}.tsx`（内部工具链可视化装卸中心 + MSVC 协议确认框 + 便携 `.exe` 导入页签与 CLI 套壳开关）
- Modify: `apps/web-ui/src/i18n/locales/{zh-CN,en}.json`（严格键对齐）
- Create: `apps/web-ui/src/__tests__/m8c_toolchains.test.ts`

### Task 7: 全工作区回归测试与真机实测验收

**Deliverables:**
- `cargo test --workspace` 全绿零警告 + `pnpm --dir apps/web-ui test && build` 全绿
- 实机端到端验收脚本验证：工具链查询/协议门控/安装与卸载、便携 `.exe` 扫描与 PE 图标提取、CLI `.exe` 一键套 Web 壳运行、以及编译型项目两阶段隔离构建与多服务路由。
