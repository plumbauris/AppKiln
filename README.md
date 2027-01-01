<div align="center">

# Fictil（软陶）

**把 GitHub 开源项目一键变成可塑的独立 Windows 桌面软件**

[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11-0078D6.svg)](#系统要求与安全边界)
[![Version](https://img.shields.io/badge/Stable-v0.2.2-green.svg)](https://github.com/plumbauris/Fictil/releases/tag/v0.2.2)
[![Preview](https://img.shields.io/badge/Preview-v0.3.0--beta.1-orange.svg)](https://github.com/plumbauris/Fictil/releases/tag/v0.3.0-beta.1)

**简体中文** | [English](./README.en.md)

</div>

---

> [!NOTE]
> **当前正式版 `v0.2.2`（M7 智能双窗并排 + 13 个真机验收精选配方 + 自动化 CI/发版），最新预览版 `v0.3.0-beta.1`（新增 M6 AI 可塑桌面小组件 Widget Mode、2 个透明玻璃小组件模板与工作室/胶囊一键贴桌面控制）。** 可直接从 [GitHub Releases](https://github.com/plumbauris/Fictil/releases) 下载当前用户版 NSIS 安装包，或在应用内「设置 → 关于」切换正式版 / 预览版渠道自动更新。完整演进见 [更新日志](./CHANGELOG.md)。

## 什么是 Fictil（软陶）？

**Fictil（软陶）** 是一款面向普通用户的桌面端 **「可塑软件（Malleable Software）」沙盒与 AI 定制平台**。

今天的大多数软件都像已经烧制定型的瓷器：作者做成什么样，用户就只能将就着用；而 GitHub 上虽然有海量高质量开源工具、效率软件与 AI 应用，普通用户却往往被挡在环境配置、代码修改和软件清理三道高墙之外。

**Fictil 想让软件重新变回“软陶”**——你可以直接拿来一个开源项目或空白坯子，免折腾放进独立沙盒跑起来；一边像普通桌面软件一样使用它，一边随时用自然语言让 AI 帮你捏改界面与功能；满意后一键定型安装到桌面，未来任何时候都可以继续二次改造、秒级回滚或彻底零残留卸载。

---

## 快速开始（NSIS 安装包）

Fictil v0.2 使用 Tauri v2 NSIS 安装包分发（可通过源码执行 `pnpm run bundle:nsis` 生成 `target/release/bundle/nsis/*-setup.exe` 与 `SHA256SUMS.txt`）：

1. **免管理员安装**：采用 `currentUser` 模式安装到当前用户目录，无需 UAC 提权。
2. **双语向导**：安装器内置 **简体中文 / English** 语言选择对话框（`displayLanguageSelector`）。
3. **WebView2 按需引导**：使用 `downloadBootstrapper` 模式，缺失运行时时自动下载 Evergreen WebView2。
4. **覆盖升级与卸载自动停服**：NSIS 生命周期钩子（`NSIS_HOOK_PREINSTALL` / `NSIS_HOOK_PREUNINSTALL`）会自动调用 `fictil-launcher.exe --shutdown-daemon --no-ui`，安全释放运行中的 `fictild.exe`，避免文件占用报错。
5. **首次启动**：按引导选择一个纯 ASCII 短路径作为 `FictilRoot`（避开中文用户名与 `MAX_PATH` 限制），随后即可从精选配方、空白模板或本地/GitHub 源码导入应用。

---

## 精选开源配方与空白模板

数据源自 [recipes/curated/catalog.json](./recipes/curated/catalog.json) 与 `recipes/templates/`。第三方开源项目源码不会随本仓库分发，仅在用户主动导入时从上游仓库拉取，并保留各自原始开源协议。

### 13 个内置精选开源配方

| ID | 名称 | 分类 | 类型 | 技术栈 | 协议 | 密钥 / BYOK | 静态构建 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :---: |
| `omni-tools` | Omni-Tools 万能工具箱 | `frontend_tool` | `web` | react, vite, typescript | MIT | 无需密钥 | 是 |
| `mermaid-live-editor` | Mermaid 图表编辑器 | `frontend_tool` | `web` | sveltekit, vite, typescript | MIT | 无需密钥 | 是 |
| `excalidraw` | Excalidraw 手绘白板 | `frontend_tool` | `web` | react, vite, typescript | MIT | 无需密钥 | 否 |
| `regex-vis` | Regex-Vis 正则可视化编辑器 | `frontend_tool` | `web` | react, vite, typescript | MIT | 无需密钥 | 是 |
| `svgomg` | SVGOMG 矢量图压缩工坊 | `frontend_tool` | `web` | svgo, rollup, web | MIT | 无需密钥 | 是 |
| `icones` | Icônes 离线百套图标检索台 | `frontend_tool` | `web` | vue, vite, typescript | MIT | 无需密钥 | 是 |
| `flatnotes` | Flatnotes 极简本地笔记 | `local_fullstack` | `web` | python, fastapi, vue, node | MIT | 无需密钥 | 否 |
| `datasette` | Datasette SQLite 数据探索台 | `local_fullstack` | `web` | python, sqlite, datasette | Apache-2.0 | 无需密钥 | 否 |
| `sqlite-web` | sqlite-web 数据库管理器 | `local_fullstack` | `web` | python, flask, sqlite | MIT | 无需密钥 | 否 |
| `nextchat` | NextChat AI 对话客户端 | `ai_web` | `web` | nextjs, react, typescript | MIT | 需密钥 / 支持 BYOK 代理 | 否 |
| `streamlit-llm-examples` | Streamlit LLM 示例集 | `ai_web` | `web` | python, streamlit | Apache-2.0 | 需密钥 / 支持 BYOK 代理 | 否 |
| `customtkinter-showcase` | CustomTkinter 桌面组件演示 | `python_gui` | `native_gui` | python, customtkinter, tkinter | MIT | 无需密钥 | 否 |
| `ttkbootstrap-showcase` | ttkbootstrap 现代主题组件集 | `python_gui` | `native_gui` | python, ttkbootstrap, tkinter | MIT | 无需密钥 | 否 |

### 4 个内置空白模板

| 模板 ID | 类型 | 运行时 | 说明 |
| :--- | :--- | :--- | :--- |
| `blank-web-vite` | `web` | Node 22（pnpm） | Vite + React + TypeScript 空白起点，支持静态构建冷启 |
| `blank-python-gui` | `native_gui` | Python 3.12 | 原生 Python 桌面 GUI 空白起点，无 Web 端口依赖 |
| `blank-widget-notes` | `web`（小组件） | Node 22（pnpm） | 透明磨砂玻璃桌面便签小组件起点，接入 `--fictil-*` 动态主题色 |
| `blank-widget-pomodoro` | `web`（小组件） | Node 22（pnpm） | 透明磨砂玻璃桌面番茄钟小组件起点，含圆环计时与提示音 |

---

## 快捷键

| 场景 | 快捷键 | 作用 |
| :--- | :--- | :--- |
| 全局桌面（可在设置中自定义录制） | `Alt+Shift+K`（默认） | 呼出或切换到软陶主页 |
| 软陶主页（Studio） | `Ctrl+J`（或 `Cmd+J`） | 展开 / 收起全局「软陶主页助手」侧栏 |
| 设置页 / 各类浮层 | `Esc` | 返回主页或关闭顶层弹窗 |
| AI 模型目录拖拽手柄（`≡`） | `↑` / `↓`（拖拽中 `Esc` 撤销） | 调整模型排序 |
| Web 应用窗口（`bridge_script.js`） | `Alt+K` | 唤起 / 切换磁吸伴生窗 `Fictil Companion` |
| Web 元素点选模式 | `Esc` | 退出元素点选模式 |
| 截屏标注画板（`ScreenshotAnnotator`） | `R` / `B` | 切换矩形框选（Box） / 自由画笔（Brush）工具 |
| 截屏标注画板 | `Ctrl+Z`（或 `Cmd+Z`） | 撤销上一笔标注 |
| 主页助手 / Companion 输入框 | `Enter`（`Shift+Enter` 换行） | 发送消息 |
| 导入弹窗 / Companion 页签 | `←` / `→` / `Home` / `End` | 键盘切换页签 |

---

## 它解决什么痛点？

| 传统使用开源软件的痛点 | 使用 Fictil（软陶）的体验 |
| :--- | :--- |
| **环境配不起来**：Node/Python 版本打架、依赖报错、Windows 中文用户名与长路径踩坑 | **源码进沙盒自动跑通**：隔离拉起便携运行时，AI 自动识别技术栈、装依赖并自愈排错 |
| **软件改不动、怕改崩**：想改个布局、加个导出按钮或汉化界面，但看不懂代码也不敢动 | **看着界面用嘴改**：磁吸伴生 AI 窗支持元素点选与截屏画框，改前自动留档快照、一键回滚且不伤用户数据 |
| **体验割裂、卸不干净**：黑框命令行 + 浏览器标签页、关掉留僵尸进程、注册表与缓存残留遍地 | **独立桌面软件体验**：独立窗口与任务栏图标、桌面快捷方式双击秒启、一键彻底卸载零残留 |
| **开源 AI 工具密钥难管**：到处手改 `.env` 填 API Key，担心被第三方代码或日志泄露 | **安全密钥隔离与复用**：每应用独立 DPAPI 加密库，支持本地可吊销 BYOK 代理，日志实时脱敏 |

---

## 核心特性与工程亮点

| 能力模块 | 设计亮点 |
| :--- | :--- |
| **Windows 家庭版免管理员可用** | 无需 Hyper-V、WSL2 或管理员提权；引导选择纯 ASCII 短路径 `FictilRoot`（规避中文路径与 260 字符 `MAX_PATH` 限制），同盘 NTFS 硬链接共享依赖缓存（Disk Saver）。 |
| **Web + Python 原生 GUI 双轨支持** | **Tier 1（Web / 全栈）**：HTML/CSS/JS、Vite、React、Vue、Svelte、Next.js、Node/TS、Streamlit、Gradio、NiceGUI、FastAPI 等，独立 WebView2 进程托管。<br>**Tier 1.5（Python 桌面 GUI）**：Tkinter、CustomTkinter、PySide6/PyQt6、Flet 等预编译 Wheel 应用，原生 Win32 窗口运行并支持无注入分层微框与截屏联动。 |
| **永久稳定 Origin，本地数据不丢失** | 内置本地网关与动态 PAC，为每个 Web 应用分配永久免端口虚拟域名 `http://<app-id>.fictil.local/`，根治动态端口变化导致 `localStorage` / `IndexedDB` 重启清空的问题。 |
| **代码与数据双轨安全回滚** | 源码由独立的 Shadow Git（`.fictil/history.git`）管理，回滚严格按变更差量清理；改造前自动对用户运行数据与 WebView2 本地存储做轻量冷备。 |
| **确定性风控与密钥零泄露** | AI 工具调用 100% 经过 Rust 侧 **Tool Policy Gate**（写路径硬边界 + 绿/黄/红三级人话风险审批）；进程树受 **Windows Job Object** 强回收；每应用独立 **DPAPI** 密钥库 + 可选本地临时 Token BYOK 代理，日志流实时脱敏。 |
| **灵动顶栏胶囊、托盘与动态玻璃** | 顶部无边框悬浮灵动胶囊（贴边收缩、鼠标悬停动态展开应用图标、全屏自动隐藏）、系统托盘托管与壁纸动态取色玻璃主题；支持自定义快捷键录制、1–8 px 沙盒微框及独立应用下载目录配置。 |
| **主页 AI 助手与双渠道自动更新** | 主界面常驻「软陶主页助手」协助巡检环境、诊断失败装配并安全审批修复；设置「关于」页内置 GitHub Releases 正式版 / 预览版双渠道自动更新（含 SHA-256 校验与一键复制脱敏诊断摘要）。 |
| **零预设多服务商动态模型目录** | 默认零服务商零模型空态，按需添加 OpenAI / Anthropic / Gemini / DeepSeek / OpenRouter / SiliconFlow / Ollama 或自定义端点；填密后自动实时拉取可用模型并即勾即用，支持推理档位与拖拽排序。 |

---

## 架构概览

```text
Fictil/
├── crates/
│   ├── fictil-core/        # 领域模型、fictil.manifest.json 规范、SQLite 注册表、DPAPI 加密
│   ├── fictil-ipc/         # Named Pipe 本地 JSON-RPC 协议（用户 SID DACL 保护）
│   ├── fictil-sandbox/     # SandboxDriver Trait、WinUserlandSandbox、便携运行时、Job Object
│   ├── fictil-gateway/     # 本地反向代理、动态 PAC、固化静态托管、BYOK 临时 Token 代理
│   ├── fictil-snapshot/    # Shadow Git 安全差量回滚 & 三桶运行数据冷备
│   ├── fictil-agent/       # 三协议流式 LLM、Onboarding/Customizer/Studio 主页助手、依赖实时进度与 Tool Policy Gate
│   ├── fictil-window/      # WebView2 宿主集成、原生窗追踪（无 DLL 注入）、WGC 截屏、灵动胶囊几何与壁纸取色
│   └── fictil-host/        # 固化安装、AppUserModelID 快捷方式、开机自启、GitHub Releases 双渠道更新与缓存回收
├── apps/
│   ├── fictild/         # 按需启动、闲时自退的轻量守护进程（单写协调者、主页助手与更新协调器）
│   ├── fictil-studio/   # Tauri v2 桌面端（主页 Studio、灵动胶囊 Pill、系统托盘与伴生窗 Companion）及 NSIS 打包配置
│   ├── fictil-runner/   # 独立应用窗口壳（WebView2 进程 / 原生窗微框覆盖层）
│   ├── fictil-launcher/ # 极小 Win32 GUI 启动器（快捷方式直启、单实例聚焦、--shutdown-daemon 静默停服）
│   └── web-ui/           # React + TypeScript + Vite + Tailwind + i18next
├── shims/                # 轻量纯 Python 路径与 QSettings 重定向垫片（零 DLL 注入）
├── recipes/              # 7 个内置精选开源配方目录（curated/）与 2 个空白模板（templates/）
├── scripts/              # build-nsis.ps1 等 PowerShell 5.1 构建脚本
└── docs/                 # manifest-schema.md、架构设计文档与实施计划
```

---

## 从源码构建与打包 NSIS 安装包

环境要求：Windows 10 1903+ / 11 x64、Rust stable（MSVC）、Node.js 与 pnpm。以下命令在 **Windows PowerShell 5.1** 下运行：

```powershell
# 1. 安装前端依赖并运行测试与构建
pnpm --dir apps/web-ui install
pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build

# 2. 检查并测试 Rust 工作区（无需预先暂存 apps/fictil-studio/bin/）
cargo check --workspace; cargo test --workspace

# 3. 开发模式启动 Studio
pnpm run dev:studio

# 4. 一键打包 Tauri v2 NSIS 安装包（自动构建前端、sidecar 并生成 SHA256SUMS.txt）
pnpm run bundle:nsis

# 可选：保留 apps/fictil-studio/bin/ 中的临时 sidecar 拷贝以便排查
powershell -ExecutionPolicy Bypass -File scripts/build-nsis.ps1 -KeepStaged
```

打包产物位于 `target/release/bundle/nsis/`，包含：
- `*-setup.exe`（`lzma` 压缩、当前用户免管理员安装、双语界面）
- `SHA256SUMS.txt`（安装包的 SHA-256 校验值）

---

## 系统要求与安全边界

- **目标平台**：Windows 10 1903+ / Windows 11（x64，完整兼容家庭版，依赖系统内置或 Evergreen WebView2 Runtime）。
- **诚实的安全边界声明**：
  - 当前版本的 `WinUserlandSandbox` 定位为**「防宿主机污染 + 防 AI 越界误操作 + 防僵尸进程残留」**。它坚持**零内核驱动、零 DLL 注入**（避免杀毒误报与目标程序崩溃），运行中的应用仍使用当前普通用户权限令牌，因此**并非**用于对抗恶意零日攻击的强安全沙盒。
  - 架构层已抽象可插拔的 `SandboxDriver` Trait，后续将平滑支持 WSL2 MicroVM、云沙盒及跨平台强隔离后端。
- **当前暂不支持的项目类型**：需要本地重编译工具链的项目（C/C++、Rust、Go、C#、MSVC/CMake/`node-gyp`、`nvcc`）、强依赖 Docker / Postgres / Redis / K8s 的后端栈，以及完整 Electron 源码二次构建。

---

## 文档与参考

- [fictil.manifest.json v1 字段规范与配方投稿指南](./docs/manifest-schema.md)
- [贡献指南（CONTRIBUTING）](./CONTRIBUTING.md)
- [更新日志（CHANGELOG）](./CHANGELOG.md)
- [系统架构与 MVP 设计文档](./docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md)
- [第三方与版权声明（NOTICE）](./NOTICE)

## 开源协议

本项目基于 [Apache-2.0](./LICENSE) 协议开源。
