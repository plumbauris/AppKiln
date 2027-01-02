# 更新日志 / Changelog

All notable changes to **Fictil（软陶）** are documented in this file.
本项目遵循语义化版本（SemVer），发布记录采用中英双语维护。

## [0.4.1] - 2027-01-02

### 中文摘要

Fictil v0.4.1 体验与安装升级修复版——完善 NSIS 安装包品牌图标、实现应用内免重复选目录的原地静默升级，并优化更新说明与设置信息架构：

- **NSIS 安装包品牌图标与无感原地升级**：
  - 为安装程序与卸载程序完整配置 Fictil 品牌图标（`installerIcon` / `uninstallerIcon`）、右上角暖陶顶栏位图（`nsis-header.bmp`，`150×57`）与欢迎/完成页侧栏位图（`nsis-sidebar.bmp`，`164×314`），彻底替换默认 NSIS 地球图标。
  - 禁用冗余的启动前语言选择弹窗（`displayLanguageSelector: false`），按 Windows 系统语言自动匹配简体中文 / 英文。
  - 应用内「立即安装」改为传递 `/P /UPDATE /R`（并自动携带当前安装路径 `/D=<dir>`），跳过欢迎、许可、重选目录与完成页，直接显示轻量进度条原地覆盖升级并自动重启 Studio。
  - 守护进程启动时自动继承旧版 `%LOCALAPPDATA%\AppKiln\bootstrap.json` 的本地数据目录并迁移至 `Fictil\bootstrap.json`，从旧版 `AppKiln` 升级后无需重新选择数据目录。
- **更新说明 Markdown 渲染与设置页目录归位**：
  - 更新日志区域改用安全语义化 React Markdown 渲染（零 `innerHTML`），正确展示标题、加粗、行内代码标签与两级嵌套列表，按当前语言自动筛选「中文摘要 / English Summary」并剔除文末冗余 SHA-256 块。
  - 将「本地数据目录（`FictilRoot`）」统一迁至「设置 → 运行时与存储」顶部（集中提供路径展示、复制与打开文件夹），并移除「关于」与「高级」页中的重复入口。

### English Summary

Fictil v0.4.1 installer, updater, and settings polish release—shipping full Fictil NSIS branding, seamless passive in-place updates, and cleaner release notes & settings organization:

- **NSIS Installer Branding & Seamless In-Place Updates**:
  - Wired Fictil's `installerIcon`, `uninstallerIcon`, right-aligned header bitmap (`nsis-header.bmp`, `150×57`), and warm-clay sidebar bitmap (`nsis-sidebar.bmp`, `164×314`), replacing the default NSIS globe artwork.
  - Disabled the redundant pre-wizard language selector (`displayLanguageSelector: false`) so NSIS automatically matches the Windows OS language (Simplified Chinese / English).
  - Updated in-app **Install Now** to launch NSIS with `/P /UPDATE /R` (plus `/D=<install_dir>` when running from an installed folder), bypassing directory re-selection and wizard prompts to update in place and relaunch Studio automatically.
  - Added automatic legacy `%LOCALAPPDATA%\AppKiln\bootstrap.json` → `Fictil\bootstrap.json` migration on daemon startup so upgrading from `AppKiln` preserves your existing data directory without re-running onboarding.
- **Formatted Release Notes & Unified Data Directory Placement**:
  - Rendered GitHub Release notes as safe semantic React Markdown (zero `innerHTML`) with headings, bold, inline code pills, and 2-level nested lists, automatically selecting the active locale's summary and stripping trailing SHA-256 blocks.
  - Consolidated **Local data directory (`FictilRoot`)** at the top of **Settings → Runtimes & Storage** (with Copy & Open folder actions) and removed duplicate entries from About and Advanced.

## [0.4.0] - 2027-01-02

### 中文摘要

Fictil v0.4.0 正式版——从前端沙盒跃升为**通用 Windows 桌面安全沙盒、全内置多语言构建池与开放生态平台**（完整覆盖 M8-A 架构解耦、M8-B AppContainer L2 + WFP 网络护盾、M8-C 多语言内部工具链与便携 `.exe` 托管、M8-D 上下文触发器/配方包/上游三方合并，以及本轮实机体验与自更新加固）：

- **M8-A 防重构架构解耦与跨平台接缝**：
  - 扩展 `fictil.manifest.json` 能力模型（隔离级别、网络白名单、目录授权、触发器、多服务、构建产物与工具链声明），将机器本机态与同步态严格分离。
  - 抽象 `IpcTransport`、`SandboxDriverRegistry`（支持多驱动按应用路由）、数据驱动工具链目录与多前缀网关路由，并拆分守护进程 `fictild` 领域模块，为未来扩展奠定低耦合骨架。
- **M8-B Windows AppContainer L2 内核隔离、静态安全体检与 FictilGuard WFP 网络护盾**：
  - 落地纯用户态 Windows AppContainer L2 沙盒驱动与细粒度目录 ACL 授权，支持按应用单文件临时只读授权与零残留撤销；在独立 Web 窗口与共享桌面小组件中同步接入按应用网络过滤。
  - 新增纯用户态 WFP 网络审计/拦截服务 `FictilGuard`（已随 NSIS 安装包打包并在卸载钩子自动清理）、按应用出口域名白名单代理与 SSRF 防护，并提供「人话权限卡」、文件夹授权管理、护盾开关与实时外联拦截提醒界面。
  - 新增导入前静态安全体检引擎与三档信任模式（严格 / 标准 / 信任），支持基于预检风险推荐装配模式、审批卡中途一键提级，并自动识别应用内置安装包自更新器（Tauri / Electron）给出防越界提示。
- **M8-C 全内置多语言工具链池、隔离编译与便携 `.exe` / CLI 托管**：
  - 新增全内置多语言工具链管理中心（Node / Python / Rust / Go / LLVM-MinGW / CMake / Ninja / .NET / MSVC），所有环境收敛在 `FictilRoot/runtimes`；支持本机 VS Build Tools / MSVC 只读自动兜底与显式官方协议确认门控。
  - 落地编译型应用两阶段离线构建（Stage 1 仅放行官方与国内镜像包仓库拉依赖，Stage 2 在断网 AppContainer 内离线编译），原生支持 Tauri（自动补齐 Release `tauri/custom-protocol` 特性内置前端资源）、Wails、Go、Rust、C++、.NET 与便携 `.exe` 导入及 PE 图标/元数据提取，并预创建沙盒标准 Windows 资料夹修复原生文件对话框报错。
- **M8-D 上下文直达、零隐私配方包、上游三方合并与一句话捏造**：
  - 灵动胶囊与主页新增系统剪贴板与文件拖放上下文直达推荐、一句话自然语言捏造初始应用。
  - 新增零隐私 `.fictil` 配方包导出/体检/导入（自动剔除密钥与本地用户数据）。
  - 在 Shadow Git 新增 `refs/fictil/upstream` 上游基线轨道，支持 Git 仓库与本地源码目录三方合并（保留你的本地定制与合并前安全快照），合并后对编译型应用与依赖变更自动执行增量重编；同时排除了 `target/` 与 `venv/` 防止编译产物膨胀快照。
- **工作室界面与实机体验打磨**：
  - AI 模型设置重构为默认折叠提供商列表与按需原地展开编辑；修复设置页开关联动闪动、Windows 中文控制台 GBK 日志乱码，并将装配步骤条升级为无边框连接线时间轴。

### English Summary

Fictil v0.4.0 Stable—evolving from a web-app sandbox into a **universal Windows security sandbox, self-contained multi-language toolchain & build engine, and open malleable-software ecosystem** (shipping M8-A architecture seams, M8-B AppContainer L2 + WFP Guard, M8-C internal toolchains & portable `.exe` hosting, M8-D context triggers / `.fictil` recipe packages / 3-way upstream sync, plus live-verified desktop polish):

- **M8-A Extensible Architecture Seams & Modularization**:
  - Extended `fictil.manifest.json` with declarative permissions, network policies, triggers, multi-service graphs, build specs, and toolchains while cleanly separating machine-local state from portable definitions.
  - Introduced `IpcTransport`, `SandboxDriverRegistry`, a data-driven toolchain catalog, multi-prefix gateway routing, and modularized `fictild` domain modules.
- **M8-B Windows AppContainer L2 Isolation, Pre-Install Security Audit & FictilGuard WFP**:
  - Implemented Windows AppContainer L2 isolation with scoped folder ACL grants, ephemeral single-file read-only grants, and per-app WebView2 network filtering across standalone windows and shared desktop widgets.
  - Added the user-mode WFP firewall companion service `FictilGuard` (bundled in the NSIS installer with clean uninstall hooks), per-app egress domain allowlist proxy with SSRF protection, plain-language Permissions Cards, live egress-block alerts, and pre-install security tiering with 3 trust modes (Strict / Standard / Trusted) plus in-app self-updater detection (Tauri / Electron).
- **M8-C Built-In Multi-Language Toolchain Pool, Offline Isolated Builds & Portable `.exe` Hosting**:
  - Built an internal toolchain manager under `FictilRoot/runtimes` (Node, Python, Rust, Go, LLVM-MinGW, CMake, Ninja, .NET, MSVC with license gating and read-only host VS Build Tools fallback).
  - Implemented two-stage isolated binary builds (Stage 1 registry-only dependency fetch, Stage 2 offline AppContainer compile), native Tauri (auto-injecting `--features tauri/custom-protocol` for release builds), Wails, Go, Rust, C++, .NET, portable `.exe` import with PE icon/metadata extraction, and pre-created standard Windows profile folders inside sandbox home directories.
- **M8-D Context Triggers, Zero-Secret `.fictil` Recipes, Upstream 3-Way Sync & Prompt-to-App**:
  - Added clipboard & drag-and-drop context quick-match in Studio and Pill, one-sentence prompt-to-app creation, and zero-secret `.fictil` recipe export/inspect/import.
  - Added `refs/fictil/upstream` 3-way merge supporting both Git repositories and local source directories, automatic incremental rebuild after merge, and `target/` + `venv/` exclusions from Shadow Git and runtime data backups.
- **Studio UX & Windows Live-Machine Polish**:
  - Redesigned AI Model Settings into a collapsible provider list with inline expand-to-edit, fixed settings toggle flicker and Chinese GBK console log encoding, and refreshed the onboarding stepper into a frameless connected timeline.

## [0.3.0-beta.1] - 2027-01-02

### 中文摘要

AppKiln 首个 **Preview 预览版**，落地 **M6 AI 可塑桌面小组件（Widget Mode）**——任意沙盒 Web 应用（含纯静态前端与带后台服务应用）均可一键「贴到桌面」，并像普通窗口一样随时用伴生 AI 视觉改造：

- **单进程共享桌面小组件宿主（`appkiln-runner --mode widget-host`）**：
  - 多个桌面小组件共享单一 `WebContext`（合并浏览器主进程、GPU 与网络服务以降低常驻内存），同时保留 Chromium 默认每 Origin 独立渲染进程隔离；零 `WorkerW` 父窗口劫持、零管理员权限、零 DLL 注入。
  - 原生 `WS_POPUP | WS_EX_TOOLWINDOW` 无任务栏占位窗口，支持「贴在桌面（`HWND_BOTTOM`）」与「悬浮置顶（`HWND_TOPMOST`）」实时切换、`WM_MOUSEACTIVATE -> MA_ACTIVATE` 点击即交互、未锁定时 8dp 四边/四角原生拖拽缩放，以及兼容 Windows 10 与 Windows 11 24H2 的 `Win+D` 桌面显示保护（`SetWinEventHook` 监听 `Progman` / `WorkerW + SHELLDLL_DefView` 前台切换）。
  - 通过隔离闭合 Shadow DOM（零 `<style>` 节点，严格 CSP 友好）注入悬停磨砂顶栏（拖拽、置顶/贴桌面、锁定、AI 伴生 `Alt+K`、收起）与 `--kiln-*` 壁纸动态玻璃主题变量；实机双静态小组件冒烟测试实测整棵共享进程树私有工作集约 **100.77 MB**。
- **守护进程托管、严格单形态互斥与零残留卸载**：
  - `kiln.manifest.json` 新增可选 `widget` 配置段（保持 `schemaVersion: 1` 向下兼容），`registry.db` 新增 `widgets` 状态表（`ON DELETE CASCADE`），支持位置/尺寸/层级/锁定/透明度持久化及守护进程重启后自动恢复。
  - 新增 7 个小组件 RPC（`list_widgets`、`enable_widget`、`disable_widget`、`update_widget_layout`、`set_widget_layer`、`set_widget_locked`、`open_widget_companion`），全面支持 `kind: "web"` 静态托管与后台服务 Job Object 托管；关闭最后一个小组件时立即退出 `widget-host` 释放内存。
  - 严格执行单形态互斥：小组件激活时再次点击应用将聚焦并闪烁提示而非重复开窗；支持热切换「贴到桌面」与「切为独立窗口」（保持后台服务温热不冷重启）；卸载应用时通过 CDP `Storage.clearDataForOrigin` 精准清理该虚拟域名缓存，不误伤其他小组件。
- **2 个透明玻璃桌面小组件空白模板与工作室/胶囊控制界面**：
  - 新增 `blank-widget-notes`（桌面便签小组件）与 `blank-widget-pomodoro`（桌面番茄钟小组件）透明玻璃 React 模板，在导入弹窗中带「桌面小组件」徽章展示。
  - 应用卡片与灵动胶囊（Kiln Pill）新增一键「贴到桌面 / 收起小组件」、置顶与锁定快捷按钮、「切为独立窗口」菜单项、含后台服务内存提示及首次切换形态的浏览器存储分离说明；伴生 AI（截图、元素点选、浏览器错误回传、实时热重载）对小组件原生生效（并自动跳过 M7 双窗并排）。

### English Summary

AppKiln's first **Preview (`Pre-release`)** build, introducing **M6 AI Malleable Desktop Widgets (`Widget Mode`)**—pin any sandboxed Web app (static or full-stack) directly onto the Windows desktop and reshape it live with Companion AI:

- **Single-Process Shared Desktop Widget Host (`appkiln-runner --mode widget-host`)**:
  - Hosts multiple desktop widgets inside a single shared `WebContext` (pooling browser, GPU, and network processes to keep resident RAM low) while preserving Chromium's per-origin renderer process isolation—zero `WorkerW` parent hijacking, zero admin elevation, zero DLL injection.
  - Uses `WS_POPUP | WS_EX_TOOLWINDOW` frameless taskbar-free windows with live `desktop` (`HWND_BOTTOM`) ↔ `top` (`HWND_TOPMOST`) toggling, `WM_MOUSEACTIVATE -> MA_ACTIVATE` immediate click interaction, unlocked 8dp edge/corner native resizing, and Win10/Win11 24H2 `Win+D` Show-Desktop visibility protection (`SetWinEventHook` tracking `Progman` / `WorkerW + SHELLDLL_DefView`).
  - Injects a strict-CSP-safe closed Shadow DOM hover bar (drag, desktop/top toggle, lock, Companion `Alt+K`, hide) and live `--kiln-*` dynamic wallpaper theme tokens; live real-machine smoke test hosting 2 active static widgets measured **100.77 MB** total Private Working Set across the shared process tree.
- **Daemon Supervision, Strict Single-Surface Mutual Exclusion & Per-Origin Uninstall Purge**:
  - Added optional `widget` section to `kiln.manifest.json` (`schemaVersion: 1` preserved) and `widgets` SQLite table (`ON DELETE CASCADE`) for layout/layer/lock/opacity persistence and automatic restore on daemon startup.
  - Wired all 7 widget RPCs (`list_widgets`, `enable_widget`, `disable_widget`, `update_widget_layout`, `set_widget_layer`, `set_widget_locked`, `open_widget_companion`), full `kind: "web"` static + backend-service Job Object management, and immediate `widget-host` exit when the last widget closes.
  - Enforced strict single-surface mutual exclusion (launching an active widget focuses and flashes it instead of duplicating windows; switching between desktop widget and standalone window keeps the backend warm) plus CDP `Storage.clearDataForOrigin` per-origin cleanup on uninstall.
- **2 Transparent-Glass Widget Templates & Studio/Pill Controls**:
  - Added built-in `blank-widget-notes` (frosted sticky note) and `blank-widget-pomodoro` (frosted Pomodoro timer) templates badged as "Desktop Widget" in ImportModal.
  - Added one-click Pin/Hide, Top/Desktop layer, Lock/Unlock, Switch-to-Window controls, backend-service memory hints, and a one-time per-surface browser storage notice in Studio AppCards and Kiln Pill; Companion AI (screenshots, element picker, browser errors, hot reload) works natively on widgets while skipping M7 auto-tile.

## [0.2.2] - 2027-01-02

### 中文摘要

AppKiln v0.2.2 功能完善与精选扩充版，聚焦 **M7 智能双窗临时并排、精选开源工坊扩充至 13 个真机验收配方，以及自动化 CI 与双渠道发版流水线**：

- **M7 伴生窗智能双窗临时并排（Auto-Tile Pair）与安全还原**：
  - 正式激活设置项 `autoTileCompanion`（默认开启）：当目标应用最大化或屏幕两侧不足以无遮挡贴靠伴生窗时，若显示器工作区满足最小宽度（`480dp + 340dp + 8dp` 间距 + 边距），自动温和还原最大化状态并将目标窗（约 66% 宽）与伴生窗（约 34% 宽，钳制在 `360–460 dp`）临时并排平铺，精准补偿 Windows DWM 隐形缩放边框。
  - 关闭伴生窗、切换改造目标或 Studio 正常退出时，校验目标 `HWND`、所属 PID 及 `±24px` 位移容差后调用 `SetWindowPlacement` 精确还原原位（含恢复原本的最大化状态）；若用户在伴生期间手动拖动或缩放过目标窗，自动放弃还原以尊重用户排版。
  - 扩展 `CompanionWindowState` 返回 `auto_tiled`，伴生窗顶栏同步展示「双窗并排」状态标识。
- **精选工坊扩充至 13 个宽松协议开源配方（全部 6 个新配方真机全链路固化验收通过）**：
  - 新增 `regex-vis`（MIT，正则可视化编辑器，静态构建秒启）、`svgomg`（MIT，可视化 SVG 压缩工坊，静态构建秒启）、`icones`（MIT，离线百套开源图标检索台，静态构建秒启）、`datasette`（Apache-2.0，本地 SQLite 数据探索与 JSON/CSV 发布台）、`sqlite-web`（MIT，轻量 SQLite 可视化管理器）及 `ttkbootstrap-showcase`（MIT，30+ 现代主题 Python 原生桌面组件集）。
  - 同步放行绿灯白名单 `pnpm exec vite build`（与 `npx --no-install vite build` 对齐），解决部分上游 `package.json` 含类 Unix 环境变量前缀导致 Windows 静态构建被拦截的问题。
- **GitHub Actions 自动化 CI 与双渠道自动发版**：
  - 新增 `.github/workflows/ci.yml`（Windows x64 自动化 Web UI 测试/构建与全工作区 Rust 测试）与 `.github/workflows/release.yml`（推送 `v*` 标签自动校验版本号一致性、运行核心测试、打包 NSIS 安装包 + `SHA256SUMS.txt`、自动提取 `CHANGELOG.md` 对应章节并根据 SemVer 预发布后缀区分正式版 `Latest` 与预览版 `Pre-release`）。

### English Summary

AppKiln v0.2.2 feature and curated gallery release, delivering **M7 Smart Auto-Tile Pair, 6 newly live-verified permissive curated recipes (13 total), and automated Windows CI & dual-channel GitHub Releases**:

- **M7 Smart Auto-Tile Pair & Safe Layout Restoration**:
  - Activated the `autoTileCompanion` preference (enabled by default): when the target app is maximized or screen space on both sides is too tight for non-overlapping docking—and the monitor work area fits at least `480dp + 340dp + 8dp` gap plus outer margins—AppKiln gently un-maximizes and tiles the target window (~66% width) alongside Companion (~34% width, clamped to `360–460 dp`) with invisible DWM resize-border compensation.
  - On Companion close, app switch, or normal Studio exit, AppKiln verifies HWND validity, owning PID, and a `±24px` drift tolerance before calling `SetWindowPlacement` to restore the original layout (including maximized state); if the user manually moved or resized the target window, restoration is skipped to respect user intent.
  - Extended `CompanionWindowState` with `auto_tiled` and added an "Auto-tiled" status badge to the standalone Companion header.
- **Curated Gallery Expanded to 13 Permissive Open-Source Recipes (6/6 New Recipes Live-Verified End-to-End)**:
  - Added `regex-vis` (MIT, static dist), `svgomg` (MIT, static dist), `icones` (MIT, static dist), `datasette` (Apache-2.0, local SQLite explorer), `sqlite-web` (MIT, SQLite browser/editor), and `ttkbootstrap-showcase` (MIT, native Python desktop GUI).
  - Green-lighted `pnpm exec vite build` in `ToolPolicyGate` (matching `npx --no-install vite build`) so static builds work cleanly on Windows even when upstream `package.json` `"build"` scripts use POSIX env prefixes.
- **Automated Windows CI & Dual-Channel Release Workflows**:
  - Added `.github/workflows/ci.yml` (Windows x64 Web UI tests/build + full Rust workspace test suite) and `.github/workflows/release.yml` (tag-triggered version consistency checks, sanity tests, NSIS + `SHA256SUMS.txt` build, automatic `CHANGELOG.md` notes extraction, and automatic Stable `Latest` vs Preview `Pre-release` publishing).

## [0.2.1] - 2027-01-01

### 中文摘要

AppKiln v0.2.1 稳定性与扩展补丁版，聚焦 **三协议 AI 兼容排雷、存量精选配方真机全链路固化验收，以及本地 CLI 桥接**：

- **三协议 AI 流式推理/工具回放与 BYOK 代理加固**：
  - OpenAI 兼容协议支持 `reasoning_content` 多轮回放（兼容 DeepSeek Reasoner / Qwen / Moonshot）、无 `index` 并行工具调用防撞槽、官方 `o1`/`o3`/`o4`/`gpt-5` 默认使用 `max_completion_tokens` 且省略 `temperature`、第三方中转不支持 `stream_options` 时自动回退重试一次，以及 HTTP 200 JSON 响应体错误检测。
  - Anthropic 与 Gemini 原生协议按原始顺序原样回放 `thinking`（含 `signature`）、`redacted_thinking` 及 Gemini `thoughtSignature`（满足多轮工具调用签名校验），并支持 `/models` 分页拉取（Anthropic `after_id` / Gemini `pageToken`，上限 10 页）。
  - 本地 BYOK 代理随 `inheritSystemProxy` 动态同步系统代理（环回地址始终直连），并在 `kiln.manifest.json` 新增 `byokBaseUrlEnv` 字段（如 NextChat `BASE_URL`）；新增可选实机三协议冒烟测试 `crates/kiln-agent/tests/live_ai_smoke.rs`。
- **存量 7 个精选配方 + 2 个空白模板真机全链路固化验收（9/9 通过）**：
  - 修复 pnpm 12 在含 `"packageManager": "yarn@..."` 仓库下报错（注入 `pnpm_config_pm_on_fail=ignore`）、国内 npm 镜像 404 自动回退官方源重试、Node 沙盒构建调用 `git` 自动补齐便携 `MinGit`，以及过滤布尔开关类假密钥（如 `HIDE_USER_API_KEY`）与精选配方误报维护者 `.env.example` 密钥（如 `LOCIZE_API_KEY`）。
  - 对齐上游仓库更新 Flatnotes（Python 3.13）、Excalidraw、Omni-Tools、Mermaid Live Editor（`docs` 静态产物 + `svelte-kit sync`）与 NextChat（`byokBaseUrlEnv: "BASE_URL"`）清单，新增真机全链路验收测试与 `scripts/verify-recipes-live.ps1`。
- **本地 CLI 桥接（Claude Code / Codex / Gemini CLI）**：
  - 新增 `claude_cli`、`codex_cli`、`gemini_cli` 协议支持与 `detect_local_clis` 检测接口，直接调用本机官方 CLI 无头流式模式且不读取外部凭据文件；每次调用在空临时目录运行并禁用 CLI 内置工具，通过增量 `<kiln_tool_call>` 协议统一交回 AppKiln 沙盒与审批门控执行，支持 Windows `.cmd` 包装脚本自动解包与 Job Object 进程树回收。
  - AI 模型设置页新增「本地 CLI 订阅」快捷模板、实时状态卡片（含版本号、路径、登录指引、Gemini CLI 认证说明与自定义路径输入）及动态模型获取，同时保持第三方应用 BYOK 代理隔离。

### English Summary

AppKiln v0.2.1 stability and capability release, focusing on **three-protocol AI fixes, real-machine curated recipe verification, and local CLI bridging**:

- **Three-Protocol AI Streaming/Thinking Replay & BYOK Proxy Hardening**:
  - OpenAI-compatible provider now replays `reasoning_content` across tool turns (DeepSeek Reasoner / Qwen / Moonshot), fixes unindexed parallel `tool_calls` collisions, defaults official `o1`/`o3`/`o4`/`gpt-5` models to `max_completion_tokens` without `temperature`, automatically falls back when relays reject `stream_options`, and handles HTTP 200 JSON responses/errors.
  - Anthropic and Gemini providers preserve block-ordered `thinking`/`signature`, `redacted_thinking`, and Gemini `thoughtSignature` across multi-turn tool loops, and paginate `/models` discovery (Anthropic `after_id` / Gemini `pageToken`, up to 10 pages).
  - Local BYOK proxy now honors `inheritSystemProxy` dynamically (while keeping loopback direct) and supports `byokBaseUrlEnv` aliases in `kiln.manifest.json` (e.g., `BASE_URL` for NextChat); added opt-in `crates/kiln-agent/tests/live_ai_smoke.rs`.
- **Real-Machine End-to-End Verification Across All 7 Curated Recipes & 2 Templates (9/9 Passing)**:
  - Fixed pnpm 12 `ERR_PNPM_OTHER_PM_EXPECTED` on yarn-pinned repos (`pnpm_config_pm_on_fail=ignore`), automatic fallback to `https://registry.npmjs.org` on npm mirror HTTP 404, auto-provisioned portable `MinGit` for Node/Vite build scripts and git imports, boolean toggle filtering (`HIDE_USER_API_KEY`), and author-verified `requiredSecrets` trust for curated recipes/templates (`LOCIZE_API_KEY`).
  - Updated manifests for Flatnotes (Python 3.13), Excalidraw, Omni-Tools, Mermaid Live Editor (`svelte-kit sync` + `docs` static dist), and NextChat (`byokBaseUrlEnv: "BASE_URL"`), and added `apps/appkilnd/tests/curated_recipes_live.rs` + `scripts/verify-recipes-live.ps1`.
- **Local CLI Bridging (Claude Code / Codex / Gemini CLI)**:
  - Added `claude_cli`, `codex_cli`, and `gemini_cli` protocols plus `detect_local_clis` detection without ever reading credential files; each turn runs headless in an empty scratch directory with CLI built-in tools disabled and bridges tool calls back through AppKiln's sandbox/approval gate via incremental `<kiln_tool_call>` parsing, with Windows `.cmd` shim unwrapping and Job Object process-tree cleanup.
  - Added Local CLI templates, live detection cards (version, resolved path, sign-in hint, Gemini CLI auth note, custom executable path), and dynamic model fetching in AI Settings while preserving BYOK proxy isolation.

## [0.2.0] - 2027-01-01

### 中文摘要

AppKiln v0.2 体验升级版，落地 **M5 桌面原生融入、产品主页重设计、全局主页 AI 助手、动态多服务商 AI 目录与双渠道自动更新**：

- **M5 灵动顶栏胶囊、系统托盘与壁纸动态玻璃**：新增无边框顶栏悬浮灵动胶囊（自动贴边收缩、鼠标靠近动态展开图标、全屏自动避让、窗口位置与屏幕记忆）与 Windows 系统托盘常驻托管（主页关闭最小化至托盘、支持开机自启）；新增桌面壁纸主色提取与动态玻璃主题（可在「壁纸动态玻璃」与「暖陶白」间切换）；装配完成及首次启动自动提取并缓存应用 `.kiln/icon.ico`；新增实时依赖下载/安装明细进度条与自定义独立应用下载目录及浮窗状态提醒。
- **产品主页重设计与设置中心**：推出全新 Omni 搜索/直导命令栏、应用卡片筛选与精选工坊主视图，以及分区式设置中心（常规与环境、AI 模型、外观与胶囊、运行时与存储、高级与诊断、关于）；支持一键按键录制自定义全局呼出快捷键与 1–8 px 沙盒微框滑块自定义。
- **全局主页 AI 助手**：主界面右上角常驻可展开的「软陶主页助手」侧栏（支持 `Ctrl+J` 快捷键与按单应用聚焦上下文），具备流式对话、运行时/磁盘/日志排查工具调用、高风险操作审批卡与失败应用一键「AI 排查」入口；同步修复 Flatnotes 配方启动入口与纯数据目录预创建。
- **零预设多服务商 AI 模型目录与实时动态拉取**：默认零服务商、零写死模型空态，按需从 7 个常用模板（OpenAI / Anthropic / Google Gemini / DeepSeek / OpenRouter / SiliconFlow / Ollama）或自定义 OpenAI 兼容端点添加；填写 API Key 或本地回环地址后自动防抖实时拉取 `/models` 可用列表，支持搜索过滤与即勾即用，保留手动添加、思考/推理深度档位配置及兼容 WebView2 的 Pointer Events 拖拽与键盘 `↑`/`↓` 排序。
- **设置「关于」页与双渠道自动更新**：新增基于 GitHub Releases API 的零新增依赖更新引擎，支持**正式版（Stable）**与**预览版（Preview）**双渠道切换、自动检查与跳过指定版本、ETag 缓存、镜像代理、SHA-256（含 `asset.digest` / `SHA256SUMS.txt`）与 PE 头部校验、安全拉起 NSIS 安装包及运行中应用关闭确认，并提供不含敏感信息的一键诊断摘要复制。

### English Summary

AppKiln v0.2 desktop experience release, adding **M5 floating pill & wallpaper glass, Studio Home redesign, Home AI Assistant, dynamic multi-provider AI catalog, and dual-channel auto-update**:

- **M5 Floating Top Pill, System Tray & Wallpaper Dynamic Glass**: Frameless top-edge floating pill with auto-hide hover expansion, fullscreen auto-avoidance, and remembered window bounds; Windows system tray keep-alive (minimize Studio to tray on close, optional autostart); desktop wallpaper palette extraction with dynamic glass theme (`WallpaperDynamic` / `WarmClay`); automatic `.kiln/icon.ico` extraction on onboarding and first launch; real-time dependency install progress breakdown plus customizable per-app download folder and download toast status.
- **Studio Home Redesign & Settings Center**: Omni command bar (search/paste URL/path), filterable My Apps grid + Curated Gallery home layout, and structured Settings Center (General, AI Models, Appearance & Pill, Runtimes & Storage, Advanced & Diagnostics, About) with interactive global hotkey recording and customizable 1–8 px sandbox border width slider.
- **Global Home AI Assistant**: Dockable side-drawer Studio Assistant (`Ctrl+J`, optional single-app focus context) with streaming replies, runtime/storage/log diagnostic tools, high-risk approval cards, and one-click "AI Troubleshoot" entry on failed apps; fixed Flatnotes entry command and plain user-data directory initialization.
- **Zero-Default Multi-Provider AI Catalog & Live Model Discovery**: Clean zero-provider / zero-model default onboarding with 7 quick presets (OpenAI, Anthropic, Google Gemini, DeepSeek, OpenRouter, SiliconFlow, Ollama) and custom OpenAI-compatible endpoints; automatic debounced `/models` discovery after entering an API key or loopback URL with searchable instant-toggle selection, manual model add, reasoning tiers, and WebView2-native Pointer Events drag + `↑`/`↓` keyboard reordering.
- **Settings "About" Page & Dual-Channel Auto-Update**: Zero-new-dependency GitHub Releases updater supporting **Stable** and **Preview** channels, automatic background checks, skip-version tracking, ETag caching, mirror proxy support, SHA-256 (`asset.digest` / `SHA256SUMS.txt`) + PE header verification, safe NSIS installer launch with running-app confirmation, and secret-free one-click diagnostics copy.

## [0.1.0] - 2026-12-31

### 中文摘要

AppKiln 首个 MVP 版本，完成 **M0–M4** 全部核心链路：

- **M0 核心原语与运行底座**：完成 `kiln-core`（`KilnRoot`、DPAPI、SQLite WAL 注册表、`kiln.manifest.json` v1）、`kiln-ipc`（用户 SID DACL 保护的 Named Pipe JSON-RPC）、`kiln-gateway`（动态 PAC、`http://<app-id>.kiln.local/` 稳定 Origin、WebSocket 隧道、静态/开发态热切）、`kiln-sandbox`（`SandboxDriver`、`WinUserlandSandbox`、便携运行时、SHA-256 校验/镜像回退、硬链接探测、Job Object 回收）、`kiln-snapshot`（Shadow Git 安全差量回滚与三桶运行数据冷备）、`kiln-window`（AUMID 与 WebView2 桥接），以及 `appkilnd`、`appkiln-runner`、`appkiln-launcher` 和 Tauri v2 `appkiln-studio` 双语界面。
- **M1 源码导入、密钥/BYOK 代理与智能装配**：支持 Git URL、本地目录、ZIP 压缩包与空白模板四模式导入；实现 Tier 1 / 1.5 / 2+ 兼容性扫描器；接入 OpenAI 兼容 / Anthropic / Gemini 原生 SSE 流式客户端；落地确定性三区 `ToolPolicyGate`（绿/黄/红审批）与 `OnboardingOrchestrator`（极速路径与最多 5 轮自愈）；新增每应用 DPAPI 密钥库与可撤销本地令牌 BYOK 代理（含实时日志脱敏）；全面兼容 Windows UTF-8 BOM JSON 读取。
- **M2 双轨窗口联动与磁吸伴生 AI**：WebView2 宿主注入 Shadow DOM 微框、边缘耳标、`Alt+K` 快捷键、元素点选与 `CapturePreview` 桥接；原生 Python GUI 采用零 DLL 注入分层微框叠加层与 `Windows.Graphics.Capture` 截屏；推出磁吸 `Kiln Companion` 伴生窗、红框/画笔截屏标注画板、`CustomizerOrchestrator` 写前数据冷备、静态与开发混合态无缝切换及快照回滚时间轴。
- **M3 宿主托管式固化安装与零残留卸载**：新增 `kiln-host` 支持图标提取与生成（ICO）、COM 桌面/开始菜单快捷方式与 `AppUserModelID` 绑定；`appkiln-launcher` 支持快捷方式双击直启、单实例窗口聚焦与应用图标透传；提供一键零残留卸载（回收进程树、快捷方式、密钥库与沙盒目录）与 Disk Saver 共享缓存清理面板。
- **M4 精选配方、回归验证与 NSIS 发布**：新增 `recipes/curated/catalog.json`（7 个精选开源配方）及导入画廊分类筛选；Python 精选配方接入 `uv venv` / `uv run`；补齐标杆配方、中文用户名路径、高分屏 DPI、BYOK 防泄露与镜像离线回归测试；新增 `appkiln-launcher --shutdown-daemon`、`apps/appkiln-studio/tauri.bundle.conf.json`、`apps/appkiln-studio/nsis/hooks.nsh` 与 `scripts/build-nsis.ps1`（`pnpm run bundle:nsis`）NSIS 打包链路及完整双语 v0.1 文档。

### English Summary

Initial MVP release of AppKiln, completing milestones **M0–M4**:

- **M0 Core Primitives & Runtime Shell**: `kiln-core` (`KilnRoot`, DPAPI, SQLite WAL registry, `kiln.manifest.json` v1), `kiln-ipc` (user-SID DACL Named Pipe JSON-RPC), `kiln-gateway` (dynamic PAC, permanent `http://<app-id>.kiln.local/` origins, WebSocket tunneling, static/dev hot-switching), `kiln-sandbox` (`SandboxDriver`, `WinUserlandSandbox`, portable runtimes with SHA-256 verification and mirror fallback, hard-link probing, Job Objects), `kiln-snapshot` (Shadow Git delta rollback & three-bucket user-data backups), `kiln-window` (AUMID & WebView2 bridge), plus `appkilnd`, `appkiln-runner`, `appkiln-launcher`, and the bilingual Tauri v2 `appkiln-studio` shell.
- **M1 Multi-Source Import, Secrets/BYOK Proxy & Onboarding Agent**: Four-mode import (Git URL, local dir, ZIP, blank template); Tier 1 / 1.5 / 2+ compatibility scanner; native SSE streaming clients for OpenAI-compatible, Anthropic, and Gemini APIs; deterministic three-zone `ToolPolicyGate` (green/yellow/red approval) and `OnboardingOrchestrator` (fast path + up to 5 self-healing rounds); per-app DPAPI vaults and revocable local BYOK token proxy with real-time log redaction; UTF-8 BOM tolerance for external/user JSON files.
- **M2 Dual-Track Window Coordination & Magnetically Docked Companion**: WebView2 Shadow DOM border/edge tab, `Alt+K` companion shortcut, element picker, and `CapturePreview` bridge; DLL-free layered overlay and `Windows.Graphics.Capture` for native Python GUIs; magnetically docked `Kiln Companion`, box/brush screenshot annotator, `CustomizerOrchestrator` with pre-edit cold backups, static/dev hybrid switching, and snapshot rollback timeline.
- **M3 Host-Managed Install, Shortcut Launch & Zero-Residue Uninstall**: `kiln-host` icon extraction/ICO generation, COM Desktop/Start Menu shortcuts with `AppUserModelID`; direct shortcut launch and single-instance window focus via `appkiln-launcher`; zero-residue uninstall and Disk Saver shared cache cleanup panel.
- **M4 Curated Recipes, Regression Suite & NSIS Packaging**: 7 curated open-source recipes (`recipes/curated/catalog.json`) with import gallery filtering; `uv venv` / `uv run` setup for Python recipes; offline regression tests for recipes, non-ASCII usernames, high DPI, BYOK secret isolation, and mirror fallback; `appkiln-launcher --shutdown-daemon`, Tauri v2 NSIS packaging (`tauri.bundle.conf.json`, `nsis/hooks.nsh`, `scripts/build-nsis.ps1`, `pnpm run bundle:nsis`), and bilingual v0.1 documentation.
