# 更新日志 / Changelog

All notable changes to **AppKiln（软陶）** are documented in this file.
本项目遵循语义化版本（SemVer），发布记录采用中英双语维护。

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
