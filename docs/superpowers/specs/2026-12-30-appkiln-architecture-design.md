# AppKiln（软陶）系统架构与 MVP 设计文档

- **日期**：2026-12-30
- **状态**：最终设计稿 — 待审阅批准（Ready for User Approval）
- **目标版本**：MVP v0.1（Windows 10 1903+ / Windows 11，完整兼容家庭版）
- **开源协议**：Apache-2.0
- **界面语言**：中英双语 i18n（默认随系统语言切换，简体中文与英文同步建设）

---

## 1. 项目意图与核心价值（Intent & Why）

### 1.1 解决的问题
GitHub 与开源社区拥有海量高质量个人工具、效率软件与 AI 应用，但普通非程序员用户面临三道高墙：
1. **运行门槛高**：依赖冲突、Node/Python 版本打架、脚本路径踩坑（尤其是 Windows 中文用户名路径与环境变量污染），导致“下载源码 -> 跑起来”这一步就劝退 95% 的人。
2. **软件不可塑**：普通用户对开源软件的界面、字段、交互有大量个性化需求，但缺乏改代码与防改崩的安全手段。
3. **运维体验差**：即使勉强跑起来，也只是黑框命令行 + 浏览器标签页，没有独立任务栏图标、没有快捷方式、关掉后留下僵尸后台进程，卸载更是残留遍地。

### 1.2 核心产品闭环
**AppKiln（软陶）** 定位为面向普通用户的**桌面端「可塑软件（Malleable Software）」沙盒与定制平台**，核心围绕四步闭环运转：
1. **源码进沙盒**：粘贴 GitHub 链接、拖入本地源码/ZIP，或从内置精选配方/空白模板启动；AI 自动识别技术栈、在隔离沙盒中拉起便携运行时与依赖并自动排错跑通。
2. **像普通窗口一样运行**：第三方应用直接以独立桌面窗口运行（Web/本地服务类经原生 WebView2 独立进程托管，原生桌面 GUI 直接启动），不强行塞进主程序大画布；主控外围仅保留极轻量沙盒微框与边缘「软陶耳标」。
3. **看着界面用嘴改**：点击耳标或快捷键，在目标窗口紧邻侧边滑出磁吸伴生 AI 窗；自动携带精准窗口截屏、前后端/Console 日志，支持 WebView2「指哪改哪」元素点选与原生窗截屏画框标注；每次改造前自动留档快照，改崩一键秒回滚且保护用户数据。
4. **宿主托管式安装与零残留卸载**：固化当前稳定版本，自动生成带独立图标的桌面/开始菜单快捷方式；双击快捷方式跳过主控台直接秒启独立应用窗，且保留随时二次 AI 改造、版本回滚与一键彻底卸载零残留能力。

---

## 2. 目标、非目标与反目标（Goals, Non-Goals, Anti-Goals）

### 2.1 v0.1 核心目标（Goals）
- **Windows 家庭版免管理员开箱即用**：不依赖 Hyper-V、Windows Sandbox 或管理员提权（含无管理员权限的 NTFS 同盘硬链接去重）。
- **双轨源码与窗口闭环**：
  - **Tier 1（主打 Web/本地全栈）**：HTML/CSS/JS、Vite、React、Vue、Svelte、Next.js（本地运行）、Node/TS 后端（Express/Hono + SQLite）、Python Web UI（Streamlit/Gradio/NiceGUI/FastAPI+前端） -> 原生 WebView2 独立窗（永久稳定虚拟域名 `http://<app-id>.kiln.local`）。
  - **Tier 1.5（轻量原生桌面 GUI）**：基于预编译 Wheel 的 Python 桌面应用（Tkinter、CustomTkinter、PySide6/PyQt6、Flet） -> 原生 Win32 窗口 + 伴生微框/WGC 截屏联动。
- **确定性沙盒与安全边界**：AI 工具调用 100% 经过 Rust 侧 Tool Policy Gate（写路径硬边界 + 三级分层人话审批 + 密钥脱敏），应用进程树 100% 受 Windows Job Object 强回收。
- **导入 AI 应用开箱即用**：每应用独立 DPAPI 密钥存储 + 原生安全输入弹窗 + 可选经 `appkilnd` 本地临时 Token 代理复用用户已配置的 BYOK 模型（不暴露真实 Key）。
- **代码与数据双轨安全回滚**：源码用 Shadow Git 秒级回滚，默认绝不删除用户数据；AI 改造前对中小型运行数据（含 `userdata/`、`workspace/<userdataPaths>` 与 WebView2 `Local Storage`/`IndexedDB`）自动冷备，回滚时按需恢复。
- **国内与国际双环境开箱流畅**：内置中英双语 i18n 与一键网络镜像预设（Global / China Mirrors / 系统代理自动继承）。

### 2.2 非目标（Non-Goals — 明确留给 Phase 2+）
- **不支持本地重编译型技术栈**：C/C++、Rust/Cargo、C#/.NET、Go、需要 MSVC Build Tools / CMake / 本地 `node-gyp` 或 `nvcc` 编译的仓库（导入时自动识别并给出清晰提示，未来由云端构建或可选工具链支持）。
- **不支持强依赖 Docker / Postgres / Redis / K8s 的服务端仓库**（留给 Phase 2 `Wsl2MicroVmSandbox` 驱动）。
- **不支持完整 Electron 源码二次开发兜底**（体积过大且原生模块易失败）。
- **不做二级“导出独立安装包 / 绿色便携包”功能**（v0.1 只做一级宿主托管安装，但目录结构保持自包含以便 Phase 2 无痛演进）。
- **不做外部 Coding Agent CLI（Claude Code / Codex 等）桥接实现**（v0.1 仅预留 `AgentBackend` Trait）。
- **不写 Windows 内核驱动，也不做主动对抗恶意零日攻击的强安全隔离**（详见第 3 节安全边界声明）。

### 2.3 反目标（Anti-Goals — 技术上可行但会毁掉产品的红线）
- **严禁 DLL 注入 / 全局 API Hook**：极易触发 Windows Defender 误报与目标软件崩溃；原生窗追踪一律走官方 `SetWinEventHook` + `DWMWA_EXTENDED_FRAME_BOUNDS` + `Windows.Graphics.Capture`。
- **严禁污染宿主机环境**：不修改用户系统 `PATH`、不向真实 `%APPDATA%` 写常规配置垃圾、不留僵尸 `node.exe`/`python.exe` 进程。
- **严禁出现 Windows 任务栏“双图标”缺陷**：快捷方式（`.lnk`）与运行中 `appkiln-runner.exe` 必须绑定一致的 `AppUserModelID`，确保固定到任务栏与窗口聚合体验和原生软件完全一致。
- **严禁跨重启丢失前端本地数据**：禁止用随机变化的 `http://127.0.0.1:<随机端口>` 直接作为 WebView2 顶层 Origin，避免重启后端口漂移导致 `localStorage`/`IndexedDB` 看似清零。
- **严禁回滚代码时静默抹掉用户个人数据**：绝不对 `workspace/` 执行盲目 `git clean -fd`，防止误删未列入清单的用户数据文件。
- **严禁向第三方源码或 AI 对话泄露用户真实 API Key**：所有应用密钥均不经由 AI 聊天框输入，日志流强制脱敏，BYOK 复用一律通过可吊销临时 Token 代理。
- **严禁在第三方网页里因注入脚本触发 CSP 报错或破坏页面 CSS**：WebView2 拾取脚本必须通过宿主级 `AddScriptToExecuteOnDocumentCreated` 注入且 UI 全部隔离在独立 Shadow DOM 中。

---

## 3. 硬性约束与诚实的安全边界

1. **运行环境**：Windows 10 1903+ / Windows 11（x64，兼容 Home 版；arm64 后续跟进），依赖系统内置或自动引导安装的 Evergreen WebView2 Runtime。
2. **路径与文件系统约束**：
   - NTFS 硬链接（`CreateHardLinkW`）在 Windows 家庭版无需管理员权限，但**要求源缓存池与目标沙盒位于同一 NTFS 盘符**。
   - Windows 中文/含空格用户名路径与 260 字符 `MAX_PATH` 会破坏大量开源 Python/Node 脚本；因此统一使用纯 ASCII 短路径 `KilnRoot`（并在应用清单中声明 `<longPathAware>true</longPathAware>`）。
3. **MVP 安全与隔离边界声明（诚实区分两层隔离）**：
   - **MVP (`WinUserlandSandbox`) 定位**：**「防宿主机污染 + 防 AI 误操作/越界修改 + 防僵尸进程残留」**。它对 99% 正常开源项目提供完整环境隔离，并对 AI Agent 的读写、密钥访问与命令实施确定性拦截，但运行中的第三方应用仍以当前普通用户令牌运行（未启用内核驱动或 AppContainer，因为 AppContainer 会默认阻断本地回环和常见 Python/Node GUI 行为）。
   - **Tier 1.5 Python/Qt 已知边界**：通过环境变量重定向 + 轻量非侵入式纯 Python `sitecustomize.py` 垫片，可覆盖绝大多数 `platformdirs` 与 Qt `QSettings` 路径重定向；但极少数底层 C++ 库直接调用 Win32 `SHGetKnownFolderPath`（如 Qt 内部 C++ `QStandardPaths`）在无 DLL Hook 下无法 100% 拦截，列为 v0.1 Userland 沙盒的明确已知边界，M4 验收用例中按此口径验证，待 Phase 2 强隔离引擎彻底闭合。
   - **Phase 2 强隔离路线**：通过可插拔的 `SandboxDriver` Trait，未来无缝接入 `Wsl2MicroVmSandbox`、`CloudSandboxDriver` 及跨平台 `MacOsSandboxDriver` / `HarmonyPcSandboxDriver`。

---

## 4. 已拍板的架构选型与决策汇总

以下 15 项核心产品与架构决策均已由项目负责人明确拍板：

| 维度 | 备选方案与权衡 | 最终拍板决策 |
| :--- | :--- | :--- |
| **1. 桌面端与 Agent 架构** | ① Tauri v2 纯 Rust 内核 vs ② Tauri + TS Sidecar vs ③ Electron + napi-rs | **Tauri v2 纯 Rust 一体化内核**（12–15MB 极小安装包、无需先装 Node 即可启动 AI、安全网关与沙盒原语同进程零摩擦、跨平台友好） |
| **2. v0.1 源码与窗口范围** | ① Web + Python 原生 GUI 双轨 vs ② 仅 Web 单轨 | **双轨同步闭环**（Tier 1 WebView2 独立窗 + Tier 1.5 Python 原生窗基础联动同步验证） |
| **3. AI 模型接入策略** | ① 三协议 BYOK + 本地模型 vs ② 同步桥接外部 CLI vs ③ 仅 OpenAI 兼容 | **内置三协议 BYOK + 本地模型**（OpenAI 兼容 + Anthropic 原生 + Gemini 原生，全支持多模态截屏与流式 Tool Calling；预留 `AgentBackend` Trait） |
| **4. 沙盒存储布局** | ① 纯 ASCII 短路径统一 `KilnRoot` + 首启选盘 vs ② 固定 `%LOCALAPPDATA%` vs ③ 纯绿色同目录 | **纯 ASCII 短路径 + 首次引导选盘**（默认自动推荐非系统盘短目录如 `D:\AppKiln` 或 `C:\AppKiln`，无写权限回退 `%LOCALAPPDATA%\AppKiln`；运行时/缓存/沙盒同盘统一） |
| **5. AI 安全网关策略** | ① 三级分层人话审批 vs ② 每条命令确认 vs ③ 仅拦红线 | **三级分层 + 人话审批卡**（绿灯自动放行 / 黄灯人话风险弹窗确认 / 红灯硬拒绝） |
| **6. 快照与数据回滚边界** | ① 代码/数据分离双轨保护 vs ② 纯代码快照 vs ③ 整仓快照 | **代码与数据分离 + 双轨保护**（Shadow Git 只滚源码不伤数据；AI 改造前自动冷备中小型数据，回滚时可勾选恢复） |
| **7. 窗口联动形态** | ① 微框 + 边缘耳标 + 磁吸伴生 AI 窗 vs ② 标题栏+悬浮球 vs ③ 纯主控台 | **1–2px 可选微框 + 边缘折叠「软陶耳标」+ 紧邻侧边磁吸伴生 AI 窗**（不挤压目标应用排版，双端视觉统一） |
| **8. 视觉与上下文拾取** | ① 截屏+日志+WebView2 点选+原生画框标注 vs ② 仅截屏+日志 | **精准整窗截屏 + 前后端/Console 日志 + WebView2「指哪改哪」元素点选 + 原生窗截屏画框标注** |
| **9. 托管启动生命周期** | ① 按需拉起轻量守护进程（闲时自退）vs ② 全无守护进程 vs ③ 开机常驻 | **按需拉起轻量 `appkilnd`（约 5–10MB），闲时自动退出**（双击快捷方式跳过主控台直启应用窗；设置可选托盘常驻） |
| **10. 首屏与导入入口** | ① 自由导入 + 精选配方 + 空白模板 vs ② 不做空白模板 vs ③ 纯导入 | **自由导入（Git URL/本地目录/ZIP）+ 6–8 个精选开源配方 + 2 个空白捏造模板（Web / Python GUI）** |
| **11. 开源协议** | Apache-2.0 vs MIT vs AGPL-3.0 | **Apache-2.0** |
| **12. 语言与网络适配** | 中英双语 + 国内镜像预设 vs 英文优先 vs 纯中文 | **中英双语 i18n（随系统切换）+ 一键国内镜像预设与系统代理继承** |
| **13. 导入 AI 应用密钥管理** | ① 每应用加密库+本地 BYOK 代理复用 vs ② 仅独立密钥库 vs ③ 仅忽略 `.env` | **每应用独立 DPAPI 密钥库 + 可选本地 BYOK 代理复用**（原生安全框输入、自动脱敏、可吊销临时 Token 代理不暴露真实 Key） |
| **14. 固化启动与二次改造语义** | ① 混合智能启动+改完即生效 vs ② 统一开发态启动 vs ③ 严格发布隔离 | **混合智能启动 + 改完即生效**（静态/Vite 固化优先走内置静态服务秒启，唤起 AI 自动切回开发热更新态并在退出/保存后刷新构建；含后端走统一启动；下次启动跑最新 `HEAD`，原 `v1` 为安全回滚锚点） |
| **15. Python 原生窗防污染** | ① 环境变量重定向 + 轻量 `sitecustomize.py` 垫片 vs ② 纯环境变量 | **环境变量重定向 + 轻量纯 Python `sitecustomize.py` 垫片（零 DLL 注入）**，拦截 `platformdirs` 与默认 `QSettings` 写入 `userdata/`，并诚实记录极少数 C++ `QStandardPaths` 已知边界 |

---

## 5. 系统架构与核心模块设计

### 5.1 进程与二进制拓扑（Cargo Workspace + React UI）

为兼顾极小安装包体积、任务栏独立进程隔离与零重复代码，工程采用 **Rust Workspace + 单一 React/TS 前端多入口** 结构：

```text
AppKiln/
├── crates/
│   ├── kiln-core/       # 领域模型、kiln.manifest.json 规范、SQLite 注册表、设置与 DPAPI 凭据加密、错误码
│   ├── kiln-ipc/        # Named Pipe 本地 JSON-RPC 协议与事件流（Client/Server）
│   ├── kiln-sandbox/    # SandboxDriver Trait、WinUserlandSandbox、RuntimeManager、EnvRedirect、JobObject、PortBroker
│   ├── kiln-gateway/    # 本地 HTTP/WebSocket 反向代理、PAC 生成器、固化静态文件服务、本地 BYOK 临时 Token 转发代理
│   ├── kiln-snapshot/   # Shadow Git 引擎（含安全差量回滚）与三桶轻量数据冷备管理器
│   ├── kiln-agent/      # AgentBackend Trait、LlmProvider(OpenAI/Anthropic/Gemini)、Tool Policy Gate、密钥脱敏、Agent Loop
│   ├── kiln-window/     # WindowBridge Trait、WebView2 宿主集成、NativeWindowTracker(SetWinEventHook/DWM)、WGC 截屏
│   └── kiln-host/       # 宿主托管安装、.ico 提取/生成、IShellLinkW 快捷方式、Disk Saver 清理
├── apps/
│   ├── appkilnd/        # 无 UI 轻量守护进程（唯一写 registry.db，托管 Gateway、沙盒、Agent、快照、窗口协调）
│   ├── appkiln-studio/  # Tauri v2 桌面端（承载「主控台 Studio」与「磁吸伴生 AI 窗 Companion」两种窗口模式）
│   ├── appkiln-runner/  # 极轻量独立应用窗口壳（Web 模式为独立 WebView2 进程；原生模式为伴生微框/耳标宿主）
│   ├── appkiln-launcher/# 极小 Win32 GUI 子系统启动器（桌面 .lnk 的目标，无黑框闪现，唤起/连接 appkilnd）
│   └── web-ui/          # React + TypeScript + Vite + Tailwind + i18next（同时编译 Studio 与 Companion 视图）
├── shims/
│   └── python/sitecustomize.py  # 轻量纯 Python 路径/QSettings 重定向垫片
├── recipes/             # 内置精选开源配方清单与 2 个空白模板（blank-web-vite / blank-python-gui）
└── docs/                # 架构设计、协议文档与贡献指南
```

**架构分层要点（设计师工程拟定，供审阅核对）**：
- **独立 `appkiln-runner.exe` 进程**：每个托管应用通过 `SetCurrentProcessExplicitAppUserModelID("AppKiln.App.<appId>")` 独立标识，配合 `.lnk` 上相同的 `PKEY_AppUserModel_ID`，杜绝任务栏双图标；每个 WebView2 绑定专属 `UserDataFolder`，关主控台或单页崩溃互不影响。
- **`appkilnd` 单写协调者**：独占 `registry.db` 写权限、统一运行 `kiln-gateway` 本地网关与 `PortBroker`，通过仅当前用户 SID 可访问（Windows DACL）的命名管道 `\\.\pipe\appkilnd-<user-sid>` 提供服务。

### 5.2 统一磁盘目录结构（`KilnRoot`）

首次启动向导引导用户确认 `KilnRoot`（自动推荐空间充足的非系统盘纯 ASCII 短路径如 `D:\AppKiln` 或 `C:\AppKiln`，无写权限时回退 `%LOCALAPPDATA%\AppKiln`）。引导路径记录在 `%LOCALAPPDATA%\AppKiln\bootstrap.json` 中。

```text
<KilnRoot>/                              # 例如 D:\AppKiln（同盘保证 NTFS 硬链接去重）
├── config/
│   ├── settings.json                    # UI 语言、镜像预设、默认模型、微框外观、闲时退出策略
│   └── secrets.dpapi                    # Windows DPAPI (CryptProtectData) 加密存储的全局 BYOK 密钥
├── registry.db                          # SQLite (WAL 模式)：应用元数据、状态、快捷方式清单、会话索引
├── shims/
│   └── python/sitecustomize.py          # 非侵入式纯 Python 垫片（通过 PYTHONPATH 注入）
├── runtimes/                            # 便携运行时（按需自动下载并校验 SHA256）
│   ├── uv/uv.exe                        # Astral uv 单文件，管理隔离 Python 解释器与 venv
│   ├── node/v22.x/                      # 便携 Node.js LTS
│   ├── pnpm/pnpm.exe                    # 便携 pnpm 单文件
│   └── git/                             # MinGit 便携版（供拉取源码与 Shadow Git 使用）
├── store/                               # 全局同盘硬链接缓存池（Disk Saver 核心）
│   ├── uv-cache/                        # UV_CACHE_DIR（硬链接复用 wheel）
│   ├── uv-python/                       # UV_PYTHON_INSTALL_DIR（共享独立 Python 解释器）
│   └── pnpm-store/                      # PNPM_STORE_DIR（内容寻址硬链接仓库）
└── sandboxes/
    └── <short-app-id>/                  # 例如 a1b2c3d4（8位短 ID，压缩路径长度）
        ├── kiln.manifest.json           # 声明式应用清单（开放格式，可导入导出）
        ├── workspace/                   # 应用源码目录（Shadow Git 的 work-tree）
        ├── userdata/                    # 重定向后的持久化运行数据（HOME/APPDATA/qt-settings/APPKILN_DATA_DIR）
        ├── webview2/                    # WebView2 专属 UserDataFolder
        ├── temp/                        # 重定向的 TEMP/TMP（可随时安全清空）
        └── .kiln/
            ├── history.git/             # Shadow Git 裸仓库元数据（绝不污染原仓库 .git）
            ├── secrets.dpapi            # 该应用专属加密密钥库（随卸载原子销毁，零残留）
            ├── data-backups/<rev>/      # AI 改造前对三桶运行数据的轻量冷备
            ├── logs/                    # 环形落盘的 stdout/stderr 与 WebView2 Console 日志（已脱敏）
            └── icon.ico                 # 应用图标（用于任务栏与桌面快捷方式）
```

### 5.3 本地网关与稳定 Origin（`kiln-gateway` — 设计师工程拟定）

`appkilnd` 启动时在 `127.0.0.1:<gateway_port>` 监听极轻量的内部网关（Axum/Hyper），一并解决三个核心问题：
1. **永久免端口 WebView2 Origin（根治 `localStorage`/`IndexedDB` 丢失）**：
   - 网关暴露动态 PAC 文件 `http://127.0.0.1:<gateway_port>/pac.js`：仅将 `*.kiln.local` 指向 `PROXY 127.0.0.1:<gateway_port>`，其余一切公网域名返回 `DIRECT`（不干扰外部 HTTPS 与系统代理）。
   - `appkiln-runner.exe --mode web` 启动 WebView2 时传入 `--proxy-pac-url=http://127.0.0.1:<gateway_port>/pac.js`，并始终导航到 **`http://<short-app-id>.kiln.local/`**。
   - 无论后端动态端口或网关端口在重启后如何变化，应用看到的浏览器 Origin 永远恒定，前端本地数据永不丢失；网关转发时自动将 `Host` 头改写为 `127.0.0.1:<backend_port>`（兼容 Vite 6 `allowedHosts` 与常见后端校验），并全双工透传 WebSocket（支持 Vite HMR、Streamlit、Gradio）。
2. **混合智能启动静态托管**：
   - 对已固化（`Installed`）且拥有最新有效构建产物（`build` + `staticDist`）的前端/Vite 应用，网关直接将 `http://<short-app-id>.kiln.local/` 路由至内置高性能静态文件服务（毫秒级冷启、零 Node 开发服内存）；
   - 当用户通过耳标/快捷键唤起 `Kiln Companion` 准备 AI 改造时，`appkilnd` 按需拉起该应用的开发态 `start` 命令，就绪后无缝将网关上游切换至开发服务（即刻获得 HMR 热更新），待改造保存或关闭伴生窗后自动触发增量重编译切回静态产物（若构建失败则温和降级继续运行开发态并提示 AI 修复）。
3. **可选本地 BYOK 转发代理（服务导入的开源 AI 应用）**：
   - 当用户在安全弹窗中勾选“授权此应用复用我在 AppKiln 已配置的模型”时，`appkilnd` 为该应用签发一个内存/DPAPI 绑定的可吊销临时令牌（`kiln-tok-<random>`），向沙盒进程注入 `OPENAI_API_KEY=<临时令牌>` 与 `OPENAI_BASE_URL=http://127.0.0.1:<gateway_port>/v1/byok/<short-app-id>/`；
   - 网关校验令牌后用用户全局 BYOK 凭据转发请求（支持 OpenAI 兼容协议与常见流式 SSE，也可做轻量模型名映射），**真实 API Key 永远不会落盘到第三方沙盒或暴露给第三方源码**；卸载或关闭授权开关立即吊销。

### 5.4 可插拔沙盒执行层（`kiln-sandbox`）

#### 核心抽象契约（`SandboxDriver` Trait）
```rust
#[async_trait]
pub trait SandboxDriver: Send + Sync {
    fn id(&self) -> &'static str;
    fn capabilities(&self) -> SandboxCapabilities;

    /// 确保目标清单所需的便携运行时已就绪（支持进度事件回调）
    async fn ensure_runtimes(&self, spec: &RuntimeSpec, progress: ProgressSink) -> Result<()>;

    /// 在沙盒内执行单次工具命令（安装依赖、构建、探查），严格受限于超时、cwd 与重定向环境
    async fn exec_command(&self, ctx: &SandboxContext, cmd: CommandSpec) -> Result<CommandOutput>;

    /// 拉起受控常驻应用进程树，纳入 Job Object 管控并返回进程句柄与实时日志流
    async fn launch_app(&self, ctx: &SandboxContext, launch_spec: &LaunchSpec) -> Result<RunningSandboxHandle>;

    /// 查询当前沙盒进程树全部活跃 PID（供 NativeWindowTracker 发现目标 HWND）
    async fn list_pids(&self, handle_id: &SandboxHandleId) -> Result<Vec<u32>>;

    /// 彻底连根终止沙盒进程树并释放端口
    async fn terminate_tree(&self, handle_id: &SandboxHandleId) -> Result<()>;
}
```

#### MVP 实现：`WinUserlandSandbox` 关键机制
1. **环境变量全重定向 + Python 轻量垫片**：
   - 覆写 `HOME`、`USERPROFILE` -> `<sandbox>/userdata/home`
   - 覆写 `APPDATA` -> `<sandbox>/userdata/appdata/roaming`
   - 覆写 `LOCALAPPDATA` -> `<sandbox>/userdata/appdata/local`
   - 覆写 `TEMP`、`TMP` -> `<sandbox>/temp`
   - 覆写 `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_CACHE_HOME` -> `<sandbox>/userdata/xdg/*`
   - 注入 `APPKILN_DATA_DIR` -> `<sandbox>/userdata/app`（空白模板与可配置应用首选此目录）
   - 覆写 `UV_CACHE_DIR`、`UV_PYTHON_INSTALL_DIR`、`PNPM_STORE_DIR`、`NPM_CONFIG_CACHE`、`PIP_CACHE_DIR` 指向 `<KilnRoot>/store/`
   - 覆写 `PATH`：**置顶内置便携 `runtimes/` 路径**，仅保留最基本的 Windows 系统目录，隔离宿主机全局 Python/Node 污染。
   - **Python 轻量垫片**：启动 Python 沙盒时向 `PYTHONPATH` 前置 `<KilnRoot>/shims/python`；其内的 `sitecustomize.py`（~50 行纯 Python，零 DLL 注入）温和拦截 `platformdirs`（若安装）使其优先遵循重定向目录，并在检测到导入 `PySide6`/`PyQt6` 时自动调用 `QSettings.setDefaultFormat(IniFormat)` 与 `QSettings.setPath(IniFormat, UserScope, <sandbox>/userdata/qt-settings)` 避免写入宿主机注册表 `HKCU\Software`。
   - **网络镜像与代理注入**：启用「国内镜像预设」时自动注入 `UV_INDEX_URL`、`UV_PYTHON_INSTALL_MIRROR`、`PIP_INDEX_URL`、`NPM_CONFIG_REGISTRY`；开启系统代理继承时读取 Windows WinHTTP/WinINET 系统代理注入 `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY=127.0.0.1,localhost,.kiln.local`。
2. **Windows Job Object 进程树强回收**：
   - 每个运行中的应用分配独立 Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）。
   - 后台服务与工具命令附带 `CREATE_NO_WINDOW` 避免黑框闪烁（Python 原生 GUI 保留正常窗口）。
   - 关闭应用、卸载应用或 `appkilnd` 异常退出时，内核自动连根回收所有派生子进程。
3. **动态端口分配与探活（`PortBroker`）**：
   - 从 `127.0.0.1` 分配空闲端口并注入 `PORT` 环境变量及清单中的 `{{PORT}}` 占位符；默认强制绑定 `127.0.0.1`；探活就绪后注册到 `kiln-gateway` 上游路由表。

### 5.5 AI Agent 编排层、密钥保护与安全网关（`kiln-agent`）

#### 三协议原生流式提供者（`LlmProvider` Trait）
在 Rust 内核原生实现三套流式适配，统一抽象文本、多模态截屏（Base64 PNG）、流式 Delta、Tool Call、Token 统计与中途取消：
1. **OpenAI Compatible Provider**（OpenAI、DeepSeek、OpenRouter、SiliconFlow、阿里云百炼、本地 Ollama / LM Studio 等，支持自定义 `base_url`）
2. **Anthropic Messages Provider**（支持原生 System Prompt Caching + Vision）
3. **Google Gemini Provider**（支持原生多模态与函数调用）

#### 两阶段 Agent 工作流
1. **Onboarding Mode（源码进沙盒自动跑通）**：
   - 扫描仓库结构与特征文件 -> 前置兼容性体检（遇 Tier 2+ 编译型/Docker 项目直接友好告知原因，避免盲烧 Token）。
   - 识别是否声明或需要外部密钥（如 `.env.example` 中的 `OPENAI_API_KEY`），自动写入 `manifest.requiredSecrets` 并唤起原生安全密钥配置弹窗（支持手填或一键勾选本地 BYOK 代理复用），**绝不引导用户在聊天框贴密钥**。
   - 生成 `kiln.manifest.json`（含适用的 `build`/`staticDist`） -> 装依赖 -> 启动并探活 -> 失败则自动抓取脱敏后的最近 120 行日志进入自愈循环（单次自动修复上限默认 5 轮）。
2. **Customizer Mode（看着界面用嘴改）**：
   - 自动拼装上下文：目标窗口精准截屏（含红框标注图层）+ WebView2 点选元素元数据 + 脱敏后的前后端与 Console 报错日志。
   - 若目标应用处于静态固化运行态，先由 `appkilnd` 自动切至开发热更新态。
   - **事务性快照钩子**：本轮首次写入文件前，自动触发 `kiln-snapshot` 对代码基线与三桶中小型运行数据（`< 50 MB`）留档冷备。
   - 执行改码 / 增量依赖 / 热更新或重启验证 -> 自动提交带自然语言摘要的 Shadow Git 快照；伴生窗关闭或用户点击完成时，如属静态构建类应用则异步刷新生产构建产物。

#### Tool Policy Gate（确定性三级风控 + 脱敏）
- **路径写边界强校验**：规范化检查路径与各级祖先，禁止符号链接/联接点逃逸出 `<sandbox>/workspace/`；禁止写入 `.kiln/`；**禁止 AI 读取任何 `.env*` 或 `secrets.dpapi` 文件**（仅允许读取 `.env.example`/`.env.template`）。
- **日志实时脱敏器**：所有进入 UI 日志流与 AI 上下文的 stdout/stderr/Console 输出均经过内存中已加载密钥值（全局与本应用）的精确匹配替换（替换为 `[REDACTED_SECRET]`）。
- **命令三级分类器**：
  - **绿灯（自动放行）**：沙盒内代码读写与搜索、调用内置便携 `uv`/`pnpm`/`npm`/`node`/`python` 执行常规依赖安装/构建/启动。
  - **黄灯（暂停并弹人话确认卡）**：批量删除文件/目录、执行未知 PowerShell/CMD/Bat 脚本、从非预设源下载可执行文件、请求读取沙盒外文件、试图监听 `0.0.0.0` 对外暴露端口。弹窗提供人话风险说明与「仅允许本次」「本次会话信任」「拒绝」选项。
  - **红灯（硬拒绝）**：提权（`runas`/UAC）、修改注册表/计划任务/防火墙/系统目录、读取宿主机敏感目录（真实 `%USERPROFILE%\.ssh`、浏览器凭证目录等）。

### 5.6 双轨快照与安全差量回滚（`kiln-snapshot` — 含设计师补全契约）

- **三桶运行数据统一归口与保护**：
  1. `<sandbox>/userdata/`（环境变量与 `sitecustomize.py` 重定向数据 + `APPKILN_DATA_DIR`）
  2. `<sandbox>/workspace/<userdataPaths>`（上游开源软件坚持写在项目目录内的数据，如 `./data`、`*.sqlite`、`*.db`）
  3. `<sandbox>/webview2/EBWebView/Default/{Local Storage,IndexedDB}`（WebView2 浏览器持久化数据，严格排除 `Cache/`、`Code Cache/`、`GPUCache/` 等大缓存目录）
- **Shadow Git 排除与种子文件保护**：
  - 自动将 `manifest.userdataPaths` 同步写入 `.kiln/history.git/info/exclude`，并自动忽略 `node_modules/`、`.venv/`、`__pycache__/`、`dist/`、`.next/`、`.env*` 与嵌套 `.git/`。
  - 若上游源码仓库自带匹配 `userdataPaths` 的种子文件（如 `data/sample.db`），仅在首次导入快照记录一次，随后对其标记 `git update-index --skip-worktree`，确保后续任何回滚都不会覆盖用户改写后的真实数据。
- **零误删安全回滚算法（绝不执行盲目 `git clean -fd`）**：
  1. 暂停当前沙盒应用（确保文件句柄与 SQLite/WebView2 锁释放）；
  2. 先将回滚前的当前工作区保存为一条隐藏恢复提交（支持“后悔回滚”）；
  3. 计算 `<target>..<head>` 的精确变更集，**仅删除在 `<target>` 之后由 AI 提交（或中断轮次 AI 工具日志）明确新增的源码文件**，再检出目标版本源码——任何未列入 `userdataPaths` 的用户运行期新文件依然 100% 完好；
  4. 若依赖清单有变化则自动触发增量依赖同步；
  5. 若该快照关联有数据冷备（改造前对三桶合并体积 `< 50 MB` 时自动触发，SQLite 文件连同 `-wal`/`-shm` 成组原子拷贝，保留最近 10 份滚动），回滚弹窗默认**不勾选**“同时恢复改造前的应用数据”，由用户按需勾选恢复；
  6. 自动重启应用（静态固化类按需刷新产物）。

### 5.7 窗口联动层与磁吸伴生 AI 窗（`kiln-window`）

#### 模式 A：托管 Web 应用（`appkiln-runner.exe --mode web`）
- 独立进程运行，绑定 `AppUserModelID = "AppKiln.App.<appId>"`、应用 `.ico`、`WEBVIEW2_USER_DATA_FOLDER = <sandbox>/webview2` 与 `--proxy-pac-url`，导航至 `http://<appId>.kiln.local/`。
- 通过宿主级 `AddScriptToExecuteOnDocumentCreated` 注入约 3–5 KB 的轻量 Bridge 脚本（绕过页面 CSP，UI 挂载在独立 **Shadow DOM**）：
  - 渲染可配置（1–2px）极细沙盒微框与可折叠边缘「软陶耳标」（快捷键 `Alt+K`）；
  - 捕获 `console.error`、`window.onerror`、`unhandledrejection` 及非 2xx `fetch`/`XHR` 错误摘要，经 `window.chrome.webview.postMessage` 实时回传 `appkilnd`；
  - 支持按需激活「指哪改哪」元素点选：悬停高亮描边、点击回传 CSS Selector、文本、尺寸位置、关键计算样式及框架组件线索（React/Vue 调试名）并立即退出拾取态。
- 截屏优先走 WebView2 原生 `CapturePreview(PNG)`，辅以 `Windows.Graphics.Capture` 兜底。

#### 模式 B：外部原生桌面程序（`NativeWindowBridge` + `appkiln-runner.exe --mode overlay`）
- 通过 `appkilnd` 获取 Job Object 下活跃 PID 集合，使用 `SetWinEventHook` 监听顶层可见 `HWND` 生命周期（启用 `PerMonitorV2` DPI 感知）。
- 通过 `DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS)` 精准读取实际可见外框，挂载无焦点透明叠加层（`WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`）渲染 1–2px 微框与边缘可点击「软陶耳标」（零 DLL 注入）。
- 截屏通过 WinRT `Windows.Graphics.Capture`（`IGraphicsCaptureItemInterop::CreateForWindow`）实现 GPU 窗口零黑屏单窗截取。

#### 磁吸伴生 AI 窗（`Kiln Companion`）
- 由 `appkiln-studio` 渲染的独立无边框工具窗，默认自动磁吸在目标窗口右侧（右侧空间不足时自动切左侧，极窄屏幕靠右悬浮），绝不挤压原应用布局；支持点击“图钉”脱离磁吸自由拖动。
- 内置：上下文预览条（实时缩略图 + 内置 Canvas 红框画笔标注工具 + 点选元素徽标 + 报错红点）+ 流式 AI 对话区 + 黄灯审批内联卡 + 一键快照回滚时间轴。

### 5.8 宿主托管安装与按需启动生命周期（`kiln-host`）

#### 应用状态机与二次改造语义
`Importing（导入与自愈中）` -> `Draft（调试中）` -> `Installed（已固化安装）` -> `Uninstalling（卸载中）`
- **固化安装**：对支持生产构建的纯前端/Vite 应用执行一次构建校验 -> 在 Shadow Git 打上 `v1` 稳定里程碑标签 -> 提取/生成 `.ico` -> 通过 `IShellLinkW` + `IPropertyStore`（写入一致的 `PKEY_AppUserModel_ID`）在桌面和/或开始菜单生成指向 `appkiln-launcher.exe --app <app-id>` 的 `.lnk` 快捷方式。
- **二次改造即改即用**：已安装应用在伴生窗完成 AI 改造并保存后，下次双击桌面快捷方式默认运行最新 `HEAD`（静态类用刷新后的最新产物，无繁琐发布门槛）；原始 `v1` 及每次手动里程碑均保留在回滚时间轴中随时一键退回。
- **按需启动与闲时自退**：双击 `.lnk` -> `appkiln-launcher.exe`（GUI 子系统零黑框）连接或静默秒启 `appkilnd`（绝不弹主控台）-> 单实例置顶聚焦或直启应用窗；当全部应用与界面窗口关闭且空闲 10 秒后（未开启托盘常驻时），`appkilnd` 自动干净退出。
- **一键彻底卸载（零残留）**：终止 Job Object 进程树 -> 删除桌面/开始菜单 `.lnk` -> 吊销该应用本地 BYOK 代理令牌 -> 递归清空 `<KilnRoot>\sandboxes\<app-id>\`（含 `.kiln/secrets.dpapi`、`userdata/`、`webview2/`）-> 删除 `registry.db` 记录；另提供全局「Disk Saver 清理」执行 `pnpm store prune` / `uv cache prune`。

---

## 6. 声明式应用清单（`kiln.manifest.json`）与精选配方

开放、带版本号的 JSON 规范，供 AI 维护与社区配方共享：

```json
{
  "$schema": "https://appkiln.dev/schemas/manifest-v1.json",
  "schemaVersion": 1,
  "id": "a1b2c3d4",
  "name": "示例本地工具",
  "kind": "web",
  "runtimes": {
    "node": "22",
    "python": null
  },
  "requiredSecrets": [
    {
      "env": "OPENAI_API_KEY",
      "label": "OpenAI / 兼容大模型 API Key",
      "optional": true,
      "supportsByokProxy": true
    }
  ],
  "setup": [
    { "cmd": "pnpm", "args": ["install", "--frozen-lockfile"] }
  ],
  "start": {
    "cmd": "pnpm",
    "args": ["dev", "--host", "127.0.0.1", "--port", "{{PORT}}"],
    "cwd": ".",
    "env": {}
  },
  "build": {
    "cmd": "pnpm",
    "args": ["build"],
    "staticDist": "dist"
  },
  "readiness": {
    "type": "http",
    "url": "http://127.0.0.1:{{PORT}}/",
    "timeoutSec": 45
  },
  "window": {
    "width": 1180,
    "height": 780,
    "title": "示例本地工具"
  },
  "userdataPaths": ["data", "*.sqlite", "*.db"],
  "source": {
    "type": "git",
    "url": "https://github.com/example/repo",
    "importedAt": "2026-12-30T00:00:00Z"
  }
}
```

*(注：`build` 为可选项，仅纯前端/支持静态导出的 Web 应用填写；`kind: "native_gui"` 应用的 `readiness` 为 `{ "type": "window", "timeoutSec": 30 }`，通过检测 Job Object 下出现首个顶层可见 `HWND` 判定就绪。)*

**v0.1 内置配方池（兼作官方端到端回归测试集）**：
- **6–8 个验证过的开源样本**：覆盖纯前端工具（Vite/React）、本地持久化全栈（Node/Next + SQLite）、带密钥的开源 AI Web 工具（Streamlit / Gradio / FastAPI）、Python 原生桌面 GUI（CustomTkinter / PySide6）。
- **2 个内置空白捏造模板**：`blank-web-vite`（React + Vite + Tailwind + 本地持久化脚手架）与 `blank-python-gui`（CustomTkinter 极简桌面脚手架）。

---

## 7. MVP 最小闭环里程碑（M0 – M4）

- **M0｜工程底座与 Windows 核心原语验证（1–2 周）**
  - 初始化 Cargo Workspace + Tauri v2 + React/i18next 前端工程；
  - 跑通 `KilnRoot` 首次选盘、DPAPI 密钥加密、SQLite `registry.db`、Named Pipe IPC 与 `appkilnd` 按需拉起/闲时自退；
  - 跑通 `kiln-gateway`（PAC + `*.kiln.local` 稳定 Origin 反代/WebSocket + 静态托管）与 `appkiln-runner.exe`（独立 `AppUserModelID` + `UserDataFolder` + 跨重启 `localStorage` 保留验证）；
  - 跑通便携 `uv` / `Node` / `pnpm` / `MinGit` 按需下载（含国内镜像切换）、环境变量重定向 + `sitecustomize.py` 垫片、Job Object 强回收、Shadow Git 安全差量回滚。
- **M1｜源码进沙盒、密钥管理与 AI 零配置跑通（2–3 周）**
  - 实现三协议流式 `LlmProvider`（OpenAI 兼容 / Anthropic / Gemini）；
  - 实现每应用 DPAPI 密钥弹窗、日志/文件脱敏与 `kiln-gateway` 本地 BYOK 临时 Token 转发代理；
  - 实现 `Tool Policy Gate`（路径防逃逸 + 三级命令分类 + 人话确认卡）；
  - 打通 Git URL / 本地目录 / ZIP / 空白模板导入 -> `Onboarding Agent` 自动识别、装依赖、自愈跑通。
- **M2｜双轨窗口联动与“看着界面用嘴改”闭环（2–3 周）**
  - WebView2 侧：宿主注入 Shadow DOM 微框与折叠耳标、Console/Network 报错自动捕获、「指哪改哪」元素点选、`CapturePreview` 截屏；
  - 原生窗侧：`SetWinEventHook` + `DWMWA_EXTENDED_FRAME_BOUNDS` 伴生微框与耳标、`Windows.Graphics.Capture` 截屏；
  - 磁吸伴生 `Kiln Companion` 窗（含截屏画框标注）、`Customizer Agent`、静态/开发混合态切换、三桶数据双轨快照与一键回滚。
- **M3｜宿主托管式安装与零残留卸载（1–2 周）**
  - 固化版本（含静态构建校验）、图标提取/生成、`IShellLinkW` 桌面与开始菜单快捷方式创建、`appkiln-launcher.exe` 双击直启独立应用窗；
  - 应用库管理、一键彻底卸载零残留、Disk Saver 缓存回收。
- **M4｜标杆配方回归与 v0.1 公开发布（1–2 周）**
  - 用 6–8 个真实开源配方 + 2 个空白模板完成端到端回归（覆盖中文用户名 Windows 家庭版、高分屏 125%/150% DPI、跨重启前端数据持久化、导入 AI 应用 BYOK 代理复用、断网/国内镜像切换）；
  - 完善中英文档、Apache-2.0 声明与 NSIS 安装包构建。

---

## 8. 设计师拟定的工程决策与留给实现阶段的细节

### 8.1 设计师在复核阶段直接拟定的工程契约（请审阅确认）
1. **稳定 Origin 架构**：通过 `appkilnd` 内部 `kiln-gateway` + 动态 PAC 仅代理 `*.kiln.local`，给每个 Web 应用永久免端口域名 `http://<short-app-id>.kiln.local/`，并自动改写 `Host` 头与透传 WebSocket，根治动态端口变化导致 `localStorage`/`IndexedDB` 清空的问题。
2. **三桶运行数据与零误删安全回滚**：冷备自动覆盖 `userdata/`、`workspace/<userdataPaths>` 与 WebView2 `Local Storage`/`IndexedDB`（排除浏览器缓存）；对上游种子数据文件采用 `--skip-worktree` 保护；回滚绝不执行 `git clean -fd`，仅按精确 commit 差量移除 AI 新增源码文件。
3. **独立应用密钥落盘位置**：每应用独立密钥存入 `<sandbox>/.kiln/secrets.dpapi`（全局 BYOK 存 `<KilnRoot>/config/secrets.dpapi`），确保卸载删除沙盒目录时应用密钥原子零残留销毁。
4. **独立 Runner 进程与 `appkilnd` 单写模型**：采用 `appkilnd`（单写守护）+ `appkiln-studio`（主控/伴生 UI）+ `appkiln-runner`（独立任务栏进程壳）+ `appkiln-launcher`（GUI 零黑框启动器），以用户 SID DACL 保护的 Named Pipe 通信。

### 8.2 明确留给实现阶段自主决定的细节（Left to the Builder）
- 具体 Rust crate 与前端依赖版本号（如 `windows` / `wry` / `axum` / `rusqlite` / `tokio` / Tailwind / Zustand 等）；
- Studio 与 Companion 的视觉设计系统具体色板、字号、动效参数与图标素材；
- `Onboarding Agent` 与 `Customizer Agent` 的 System Prompt 措辞与上下文窗口裁剪算法；
- 6–8 个精选开源配方的具体上游 GitHub 仓库清单选择（须满足宽松开源协议、无编译门槛、覆盖全部 Tier 1/1.5 技术栈）；
- 便携运行时镜像源列表的具体 URL 配置与下载重试退避策略。
