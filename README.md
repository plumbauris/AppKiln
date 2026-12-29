<div align="center">

# AppKiln（软陶）

**把 GitHub 开源项目一键变成可塑的独立 Windows 桌面软件**

[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11-0078D6.svg)](#系统要求与安全边界)
[![Status](https://img.shields.io/badge/Status-Early%20Development%20(v0.1)-orange.svg)](#文档与参考)

**简体中文** | [English](./README.en.md)

</div>

---

> [!NOTE]
> **项目当前处于 MVP v0.1 早期开发阶段**，暂未发布预编译安装包。欢迎查阅 [系统架构与 MVP 设计文档](./docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md) 了解完整技术方案。

## 什么是 AppKiln（软陶）？

**AppKiln（软陶）** 是一款面向普通用户的桌面端 **「可塑软件（Malleable Software）」沙盒与 AI 定制平台**。

今天的大多数软件都像已经烧制定型的瓷器：作者做成什么样，用户就只能将就着用；而 GitHub 上虽然有海量高质量开源工具、效率软件与 AI 应用，普通用户却往往被挡在环境配置、代码修改和软件清理三道高墙之外。

**AppKiln 想让软件重新变回“软陶”**——你可以直接拿来一个开源项目或空白坯子，免折腾放进独立沙盒跑起来；一边像普通桌面软件一样使用它，一边随时用自然语言让 AI 帮你捏改界面与功能；满意后一键定型安装到桌面，未来任何时候都可以继续二次改造、秒级回滚或彻底零残留卸载。

---

## 它解决什么痛点？

| 传统使用开源软件的痛点 | 使用 AppKiln（软陶）的体验 |
| :--- | :--- |
| **环境配不起来**：Node/Python 版本打架、依赖报错、Windows 中文用户名与长路径踩坑 | **源码进沙盒自动跑通**：隔离拉起便携运行时，AI 自动识别技术栈、装依赖并自愈排错 |
| **软件改不动、怕改崩**：想改个布局、加个导出按钮或汉化界面，但看不懂代码也不敢动 | **看着界面用嘴改**：磁吸伴生 AI 窗支持元素点选与截屏画框，改前自动留档快照、一键回滚且不伤用户数据 |
| **体验割裂、卸不干净**：黑框命令行 + 浏览器标签页、关掉留僵尸进程、注册表与缓存残留遍地 | **独立桌面软件体验**：独立窗口与任务栏图标、桌面快捷方式双击秒启、一键彻底卸载零残留 |
| **开源 AI 工具密钥难管**：到处手改 `.env` 填 API Key，担心被第三方代码或日志泄露 | **安全密钥隔离与复用**：每应用独立 DPAPI 加密库，支持本地可吊销 BYOK 代理，日志实时脱敏 |

---

## 四步核心体验

### 1. 源码进沙盒，免折腾跑起来
粘贴 GitHub 仓库链接、拖入本地源码/ZIP，或者从内置精选开源配方与空白模板起步。AppKiln 会在不污染宿主机环境、无需管理员权限的隔离沙盒中准备便携运行时（`uv` / `Node` / `pnpm` / `MinGit`），由 Onboarding Agent 自动完成依赖安装、启动探活与报错自愈。

### 2. 像普通软件一样独立运行
运行起来的应用不会被硬塞进一个庞大的主控台或浏览器标签页里，而是以**独立的 Windows 桌面窗口**呈现——拥有专属任务栏图标与窗口聚合体验。窗口外围仅保留极轻量（1–2px 可选）的沙盒微框和可折叠的边缘「软陶耳标」，不干扰正常使用。

### 3. 看着界面用嘴改，改崩随时秒回滚
点击边缘耳标（或按下 `Alt+K`），目标应用窗口侧边会自动滑出磁吸伴生 AI 窗（`Kiln Companion`），不挤压原应用排版。伴生窗会自动携带精准窗口截屏与前后端/Console 日志，并支持：
- **Web 应用**：宿主级「指哪改哪」元素点选（精准捕获 DOM 节点与组件线索）；
- **原生桌面应用**：无黑屏 GPU 单窗截屏 + 红框画笔标注；
- **安全护栏**：每次改动前自动创建代码快照与运行数据冷备，改坏一键回滚，默认绝不抹掉你的个人数据。

### 4. 固化安装，随时再塑或彻底卸载
调试满意后可一键固化安装：自动提取/生成图标，在桌面与开始菜单生成快捷方式。下次双击快捷方式会跳过主控台直接秒启应用窗（纯前端/Vite 类固化后优先以内置静态服务毫秒级冷启，唤起 AI 时自动无缝切回开发热更新态）。不想用了？一键彻底卸载，连同沙盒文件、独立密钥库、快捷方式与后台进程一起干干净净清零。

---

## 典型使用场景

- **把 GitHub 宝藏项目变成日常软件**：将开源的个人笔记、本地效率工具、数据处理面板、格式转换器一键变成桌面应用，并顺手让 AI 帮你中文化、调整配色或增删字段。
- **开箱体验开源 AI Web 应用**：轻松运行 Streamlit、Gradio、Next.js、FastAPI 等开源 AI 工具，通过原生安全弹窗管理密钥，或一键复用你在 AppKiln 中已配置好的 BYOK 模型代理。
- **从零捏一个专属小工具**：从内置的 Web（Vite + React）或 Python GUI（CustomTkinter）空白模板出发，边看界面边用自然语言迭代，做完直接固化成桌面小软件长期使用。

---

## 核心特性与工程亮点

| 能力模块 | 设计亮点 |
| :--- | :--- |
| **Windows 家庭版免管理员可用** | 无需 Hyper-V、WSL2 或管理员提权；首次启动引导选择纯 ASCII 短路径 `KilnRoot`（规避中文路径与 260 字符 `MAX_PATH` 限制），并通过同盘 NTFS 硬链接共享依赖缓存（Disk Saver）。 |
| **Web + Python 原生 GUI 双轨支持** | **Tier 1（Web / 全栈）**：HTML/CSS/JS、Vite、React、Vue、Svelte、Next.js、Node/TS、Streamlit、Gradio、NiceGUI、FastAPI 等，由独立 WebView2 进程托管。<br>**Tier 1.5（Python 桌面 GUI）**：Tkinter、CustomTkinter、PySide6/PyQt6、Flet 等预编译 Wheel 应用，原生 Win32 窗口运行并支持伴生微框与截屏联动。 |
| **永久稳定 Origin，本地数据不丢失** | 通过内置本地网关与动态 PAC，为每个 Web 应用分配永久免端口虚拟域名 `http://<app-id>.kiln.local/`，根治动态端口变化导致 `localStorage` / `IndexedDB` 重启清空的问题。 |
| **代码与数据双轨安全回滚** | 源码由独立的 Shadow Git（`.kiln/history.git`）管理，不污染原仓库，回滚严格按变更差量清理，绝不盲目执行 `git clean -fd`；改造前自动对用户运行数据与 WebView2 本地存储做轻量冷备。 |
| **确定性风控与密钥零泄露** | AI 工具调用 100% 经过 Rust 侧 **Tool Policy Gate**（写路径硬边界 + 绿/黄/红三级人话风险审批）；应用进程树受 **Windows Job Object** 强回收；每应用独立 **DPAPI** 密钥库 + 可选本地临时 Token BYOK 代理，真实 API Key 永不落盘第三方沙盒，日志流实时脱敏。 |
| **开放三协议 BYOK + 本地与国内适配** | 原生流式支持 **OpenAI 兼容（含 DeepSeek、OpenRouter、本地 Ollama / LM Studio 等）/ Anthropic / Gemini**；内置中英双语 i18n、系统代理继承与一键国内镜像预设。 |

---

## 架构概览

AppKiln 采用 **Rust Workspace（Tauri v2 一体化内核）+ React/TypeScript** 架构，兼顾极小安装包体积、任务栏独立进程隔离与跨平台演进能力：

```text
AppKiln/
├── crates/
│   ├── kiln-core/        # 领域模型、kiln.manifest.json 规范、SQLite 注册表、DPAPI 加密
│   ├── kiln-ipc/         # Named Pipe 本地 JSON-RPC 协议（用户 SID DACL 保护）
│   ├── kiln-sandbox/     # SandboxDriver Trait、WinUserlandSandbox、便携运行时、Job Object
│   ├── kiln-gateway/     # 本地反向代理、动态 PAC、固化静态托管、BYOK 临时 Token 代理
│   ├── kiln-snapshot/    # Shadow Git 安全差量回滚 & 三桶运行数据冷备
│   ├── kiln-agent/       # 三协议流式 LLM、Onboarding/Customizer Agent、Tool Policy Gate
│   ├── kiln-window/      # WebView2 宿主集成、原生窗追踪（无 DLL 注入）、WGC 截屏
│   └── kiln-host/        # 固化安装、AppUserModelID 快捷方式、一键零残留卸载与缓存回收
├── apps/
│   ├── appkilnd/         # 按需启动、闲时自退的轻量守护进程（单写协调者）
│   ├── appkiln-studio/   # Tauri v2 桌面端（主控台 Studio + 磁吸伴生窗 Companion）
│   ├── appkiln-runner/   # 独立应用窗口壳（WebView2 进程 / 原生窗微框覆盖层）
│   ├── appkiln-launcher/ # 极小 Win32 GUI 启动器（快捷方式目标，无黑框闪现）
│   └── web-ui/           # React + TypeScript + Vite + Tailwind + i18next
├── shims/                # 轻量纯 Python 路径与 QSettings 重定向垫片（零 DLL 注入）
├── recipes/              # 内置精选开源配方与空白捏造模板
└── docs/                 # 架构设计文档与实施计划
```

---

## 系统要求与安全边界

- **目标平台**：Windows 10 1903+ / Windows 11（x64，完整兼容家庭版，依赖系统内置或 Evergreen WebView2 Runtime）。
- **诚实的安全边界声明**：
  - v0.1 的 `WinUserlandSandbox` 定位为**「防宿主机污染 + 防 AI 越界误操作 + 防僵尸进程残留」**。它坚持**零内核驱动、零 DLL 注入**（避免杀毒误报与目标程序崩溃），运行中的应用仍使用当前普通用户权限令牌，因此**并非**用于对抗恶意零日攻击的强安全沙盒。
  - 架构层已抽象可插拔的 `SandboxDriver` Trait，后续将平滑支持 WSL2 MicroVM、云沙盒及跨平台强隔离后端。
- **v0.1 暂不支持的项目类型**：需要本地重编译工具链的项目（C/C++、Rust、Go、C#、MSVC/CMake/`node-gyp`、`nvcc`）、强依赖 Docker / Postgres / Redis / K8s 的后端栈，以及完整 Electron 源码二次构建。

---

## 文档与参考

- [系统架构与 MVP 设计文档](./docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md)

## 开源协议

本项目基于 [Apache-2.0](./LICENSE) 协议开源。
