# Fictil（软陶）v0.4+ 架构演进设计文档：安全沙盒底座 × 内部工具链池 × 通用可塑生态

- **日期**：2027-01-02
- **状态**：已批准（Approved — 9/9 关键架构决策已通过 `/grill-me` 访谈拍板，进入 `M8-A` 实施）
- **前置基线**：Fictil `v0.3.0-beta.1`（`main @ 9f973bd`，已完成全面更名 Fictil、M0–M7 全链路、CLI 桥接与 M6 共享桌面小组件）
- **目标版本范围**：`v0.4 – v0.6`（里程碑 `M8-A`、`M8-B`、`M9`、`M10`、`M11`）
- **目标平台**：Windows 10 1903+ / Windows 11 x64 主线打穿（同步在核心库预留 macOS / Linux / Win-ARM64 零成本平台边界）
- **开源协议**：Apache-2.0（100% 洁净室原创代码；专有工具链如 MSVC / Windows SDK 绝不随仓库分发，仅在用户确认微软官方协议后直连微软官方源按需解包）
- **界面语言**：中英双语 i18n（`apps/web-ui/src/i18n/locales/{zh-CN,en}.json` 保持严格键对齐）

---

## 1. 战略意图与产品定位（A 为底座打磨 → B 为终局破圈）

Fictil 确立清晰的**双引擎演进战略**：
- **当前个人刚需与种子用户底座（A）**：为极客、AI 玩家与 Windows “系统洁癖者”提供一套**零系统污染、真安全隔离、随时可塑**的桌面运行仓——既能用 AI 随手捏造/改造个人工具与桌面小组件，也能把 GitHub 上任意开源软件（Node / Python / Go / Rust / C++ / C#）和绿色便携 `.exe` 安全跑起来，所有运行环境 100% 收拢在 `<FictilRoot>` 内部，卸载一键零残留。
- **长期产品目标与破圈方向（B）**：演进为面向更广泛人群的**可塑桌面软件与安全应用工坊**——默认首屏零技术黑话（“一句话捏个桌面工具/小组件”、“一键安全试玩社区可塑配方”），靠内核级默认安全隔离与防采集护盾建立口碑信任，实现社区 `.fictil` 配方安全流转。

### 核心设计原则：渐进式暴露（Progressive Disclosure）
- **对大众用户（B）**：只展示人话「应用权限卡」（文件视野 × 网络策略）、一句话创建向导与实时外联拦截轻提醒，绝不在默认首屏暴露 `AppContainer`、`WFP`、`MSVC`、`LLVM-MinGW`、`Cargo`、`PAC` 等底层术语。
- **对进阶用户（A）**：在设置中心与「高级导入/开发者选项」中完整开放多语言内部工具链管理、便携 `.exe` 托管、外联审计明细、单目录白名单授权与高风险宿主机工具模式。

### 反目标红线（Anti-Goals — 防止架构失控变成“四不像”）
1. **严禁自研 Windows 内核驱动或 DLL 注入**：所有强隔离边界一律采用 Windows 官方用户态安全 API（AppContainer + 纯用户态 WFP + Job Object），杜绝 EV 驱动签名维护地狱与杀毒软件误报。
2. **严禁把管理员系统工具（如 `Pavise.exe` / 系统级深度清理器）做成主卖点**：拿了 UAC 管理员权限的进程在操作系统层面无法被本机沙盒防作恶；此类工具仅折叠在高级模式中并弹出明确红字风险告知，绝不牺牲主线安全心智。
3. **严禁向宿主机散落任何语言环境或全局配置**：即便用户开启可选护盾服务，所有语言运行时、编译器与构建缓存仍 100% 落在 `<FictilRoot>/runtimes/` 与 `<FictilRoot>/store/`，绝不写入 `C:\Program Files`、`%USERPROFILE%\.cargo`、`%USERPROFILE%\.rustup`、系统 `PATH` 或运行膨胀的 Visual Studio Installer。
4. **严禁将可移植蓝图与本机私有态混存**：确保未来社区 `.fictil` 配方分享与跨机同步天然零隐私/零密钥泄露。
5. **严禁背离 Local-First（本地优先）原则**：Fictil 未来即使引入官方用户账号与多端云同步，也必须保持**100% 可选、不登录即可完整离线使用**；同步通道抽象为可插拔 `SyncProvider`（同时兼容官方云同步与极客自建 WebDAV / Git / S3），严禁把本地核心功能锁进强制登录或封闭付费墙。

---

## 2. 已拍板核心架构决策汇总（9/9 通过 `/grill-me` 对齐）

| # | 架构分支 | 最终拍板决策 |
| :---: | :--- | :--- |
| **1** | **安全与权限形态** | **双态设计**：默认 NSIS 安装包继续免管理员秒装（纯静态前端与离线原生应用零管理员直接进入真 AppContainer）；当需要 Web 后端级强隔离、内核断网或域名白名单时，按需点一次 UAC 安装极轻量用户态 WFP 护盾服务 **`FictilGuard`**（`FWPM_SESSION_DYNAMIC` 崩溃自清，卸载自动零残留清除）。 |
| **2** | **默认网络与防采集策略** | **智能最紧默认 + 实时拦截提醒**：导入前安全体检自动推荐默认网络策略（纯本地工具默认 `offline`，带登录/API/云同步默认 `allowlist` 并预填识别出的主域名）；运行中拦下陌生外联域名时在胶囊/侧栏非打扰提示，支持**无需重启应用**一键临时放行、加入白名单或永久拉黑。 |
| **3** | **现成 `.exe` 与系统工具边界** | **分级收敛**：常规入口只开放免提权绿色单文件 `.exe` / 便携 ZIP（默认进 L2 AppContainer 强隔离 + PE 图标提取 + 支持 **CLI `.exe` 一键套可塑 Web GUI 壳**）；`host_user` / `host_admin`（磁盘清理工具、`Pavise.exe` 等）默认隐藏在「高级开发者选项」，启用需红字风险确认、停止时先发 `WM_CLOSE` 优雅关闭，开源系统工具优先引导拉源码审计后内部自编译。 |
| **4** | **内部工具链池范围与 MSVC 策略** | **全内置分波次按需装卸（100% 落在 `<FictilRoot>` 内部）**：波次 1 先落 **Go**；波次 2 落 **CMake + Ninja + LLVM-MinGW + 便携 MSVC/WinSDK（用户同意微软协议后直连微软官方源纯用户态解包，零注册表零 VS Installer）+ Rust（`rustup/cargo`）+ `sccache`**；波次 3 按需补便携 **`.NET SDK`**。全部支持可视化查看占用与一键独立卸载。 |
| **5** | **编译期防投毒与缓存隔离** | **两阶段构建强隔离**：① 依赖下载阶段仅放行官方包仓库/镜像域名；② 真正源码编译阶段（`cargo build`/`cmake --build`/`go build`）全程在目标应用的 AppContainer 内默认断网执行；共享 `<FictilRoot>/store/` 对未验证仓库以**只读**挂载，编译缓存按信任域隔离，防范恶意 `build.rs` / `CMakeLists.txt` 窃密与跨应用缓存投毒。 |
| **6** | **多进程、CLI 与无窗后台服务** | **M8-A 先建三层解耦底座，功能渐进点亮**：在模型与状态机层先彻底解耦「后端进程图 `services[]` × 网关多前缀/非回环路由 × UI 表面 `SurfaceKind`（`WebWindow` / `DesktopWidget` / `NativeOverlay` / `TerminalWindow` / `Headless`）」；M9 率先启用多进程前后端与 CLI 套 Web 壳，后续无缝点亮 ConPTY 终端与无窗本地常驻服务（如本地 OCR / Whisper / MCP Server）。 |
| **7** | **WSL2、硬件能力与跨平台节奏** | **Windows 主线打穿 + 零成本接缝全预留**：M8–M11 专注把 Windows x64 做到极致；在 M8-A 提前留好 `SandboxDriverRegistry`、非回环 `UpstreamTarget`、`SecretVaultBackend`/`IpcTransport` 平台 Trait、`TargetTriple` 工具链目录与 `CapabilitySet`（`gpu`/`audio`/`camera`/`microphone`/`fileAssociations`/`interAppScopes`）接缝，WSL2/Docker 与 macOS/Linux 作为后续独立驱动插件式接入。 |
| **8** | **面向 B 端的破圈形态与生态分发** | **蓝图与本机态分离 + 上游基线轨道**：M8-A 就将可移植蓝图（`fictil.manifest.json`）与本机运行态/权限覆写（`.fictil/local-state.json` + `registry.db`）拆干净，并在 Shadow Git 记下 `refs/fictil/upstream`；M11 交付「一句话从零造软件/小组件」、安全可分享的 `.fictil` 配方包（零个人数据与密钥）及「同步上游更新 + AI 自动解魔改冲突」。 |
| **9** | **里程碑落地顺序** | 严格按 **`M8-A`（防重构接缝加固）→ `M8-B`（L2 安全底座与网络护盾）→ `M9`（Go + 多进程 + 免提权 `.exe`/CLI 套壳）→ `M10`（重编译全栈）→ `M11`（B 端破圈生态）** 推进。 |

---

## 3. 防重构压力测试：14 个未来场景 × 7 大核心架构接缝

为彻底消除“未来出现新场景被迫推倒重构”的风险，在基于 `v0.3.0-beta.1`（`9f973bd`）逐模块审计后，梳理出 14 个未来高概率场景，并定位出当前代码中必须先通过 **`M8-A`** 拆松的 7 条核心接缝：

### 3.1 未来场景压力测试矩阵

| # | 未来场景 | 当前 `v0.3.0-beta.1` 源码耦合点 | 通过哪条接缝提前免疫 |
| :---: | :--- | :--- | :--- |
| 1 | 同机混跑多级沙盒（AppContainer / Userland / WSL2 / Cloud / HostTool） | `apps/fictild/src/app_runner.rs` 硬编码单具体类型 `Option<Arc<WinUserlandSandbox>>` | **接缝 1**：`SandboxDriverRegistry` |
| 2 | 持续新增语言与工具（Go / Rust / C++ / .NET / Bun / Java / FFmpeg） | `crates/fictil-sandbox/src/runtime.rs` 的 `RuntimeKind` 是跨 6 个 crate 硬编码的枚举 | **接缝 2**：数据驱动 `ToolchainId` + `ToolchainCatalog` |
| 3 | 前后端双进程全栈 / 本地辅助数据库 / `/` 与 `/api` 分流 | `manifest.start` 单进程、`fictil-gateway/src/routes.rs` 仅支持单端口 `HttpBackend { port }` | **接缝 3**：执行图 `services[]` × 多路由 `RouteRule` |
| 4 | 纯 CLI/TUI 工具与无窗本地常驻服务（OCR / Whisper / MCP Server） | `AppKind` 仅 `Web`/`NativeGui`，生命周期与窗口强耦合 | **接缝 3**：后端状态机与 `SurfaceKind` 彻底解耦 |
| 5 | 本地 GPU / AI 推理（ComfyUI / Whisper / DirectML） | 缺少设备能力声明槽位 | **接缝 4**：统一 `CapabilitySet` 模型 |
| 6 | 摄像头 / 麦克风 / 剪贴板 / 文件双击关联 / 自定义协议 | 缺少系统集成声明与本机批准分离 | **接缝 4**：蓝图 `declaredPermissions` × 本机 `local-state.json` |
| 7 | 应用间安全协作（笔记应用调本地 OCR 或共享 MCP） | 网关无内部服务间授权通道 | **接缝 3 + 4**：`interAppScopes` + 网关内网路由 |
| 8 | 上游开源发新版，用户既想更新又想保留 AI 魔改 | Shadow Git 只有线性单分支，丢失共同祖先基线 | **接缝 7**：Shadow Git 记录 `refs/fictil/upstream` |
| 9 | 未来 B 端跨平台（macOS / Linux）与 Windows ARM64 | `fictil-core/secrets.rs`、`root.rs`、`fictil-ipc` 直接暴露 Win32 细节 | **接缝 6**：`SecretVaultBackend` / `IpcTransport` / `TargetTriple` |
| 10 | 社区 `.fictil` 配方市场分发与跨机同步 | `manifest.json` 混杂可移植定义与本机私有实例数据 | **接缝 4**：蓝图与本机运行态严格分离 |
| 11 | 防止代码库巨石化拖垮长期迭代 | `daemon.rs`（6,644 行）与 `app_runner.rs`（3,582 行）已高度膨胀 | **接缝 5**：按领域拆解 `rpc/` 与 `supervisor/` |
| 12 | 远程/云端沙盒或局域网/移动端访问 | 网关 `UpstreamTarget` 假定后端必在本机 `127.0.0.1` | **接缝 1 + 3**：`UpstreamTarget::HttpEndpoint { host, port, tls }` |
| 13 | **Fictil 自身用户账号与多端云同步**（多台电脑同步应用列表、AI 魔改、偏好与轻量数据） | `apps` 表无跨设备全局 `sync_id`，`sandbox_path`/`.lnk` 绑死单机路径；`Settings` 混杂可同步偏好与本机路径；DPAPI 密文无法跨机解密 | **接缝 4 + 6 + 7**：`sync_id` UUID + `Settings` 可同步/本机拆分 + `SecretVaultBackend`（隔离同步 E2EE）+ `refs/fictil/upstream` 差量补丁同步 |
| 14 | **uTools 式上下文感知唤起 / 胶囊拖入直达**（选中文字/图片或把 `.sqlite`/`.svg`/`.pdf` 拖进灵动胶囊自动匹配对应沙盒应用） | `fictil.manifest.json` 缺少声明可处理输入类型的槽位 | **接缝 4**：蓝图预留可选 `triggers`（文件后缀 / 剪贴板文本 / 图片 / 正则），唤起时按单文件临时 ACL 授权入沙盒 |

### 3.2 7 条架构接缝（全部在 `M8-A` 零回退落地）
1. **接缝 1（`SandboxDriverRegistry`）**：`ManagedAppSupervisor` 改持 `Arc<SandboxDriverRegistry>`，按每应用解析出的 `driver_id` 调度；`SandboxDriver` Trait 增补带默认实现的生命周期钩子（`prepare_sandbox`、`destroy_sandbox`、`graceful_stop`、`apply_folder_grants`）。
2. **接缝 2（数据驱动工具链注册表）**：以 `ToolchainId(String)` + `TargetTriple` + `ToolchainCatalog` 替代写死枚举；保留 `RuntimeKind` 与 `runtimes.{node,python}` 兼容桥接，避免一次性破坏全部存量测试。
3. **接缝 3（执行层 × 路由层 × 表现层正交解耦）**：支持可选 `services: Vec<ServiceSpec>`、`routes: Vec<RouteRule>`、`UpstreamTarget::{HttpBackend, HttpEndpoint, StaticDir, MultiRoute}`，并新增 `AppKind::{Web, NativeGui, Cli, Service}` 与 `SurfaceKind::{WebWindow, DesktopWidget, NativeOverlay, TerminalWindow, Headless}`。
4. **接缝 4（统一能力权限模型 + 蓝图/本机态分离 + 上下文触发与同步标识）**：
   - `fictil.manifest.json` 仅存可移植蓝图、`declaredPermissions` 及可选 **`triggers`**（文件扩展名 / 剪贴板文本 / 图片 / 正则匹配，为未来灵动胶囊上下文直达留槽）；
   - 所有用户实际批准的权限覆写、授权宿主机目录、单文件临时授权、AppContainer SID、设备授权、策略审计全部写入 `<sandbox>/.fictil/local-state.json` 与 `registry.db`（`app_permissions`、`network_audit_events`）；
   - `apps` 表与 `AppRecord` 幂等增补跨设备全局 **`sync_id`（UUID）**，并在 `Settings` 明确区分**可同步偏好（portable）**与**本机私有字段（machine-local，如 `download_dir`/`cli_path`/`autostart_enabled`）**，未来接入 `SyncProvider` 时只需新增独立墓碑/同步游标表，零业务表重构。
5. **接缝 5（`fictild` 领域化拆解）**：将 `daemon.rs` 拆为 `rpc/{mod,system,apps,widgets,companion,assistant,ai,updater}.rs`，将 `app_runner.rs` 拆为 `supervisor/{mod,state,launch,build,byok,logs}.rs`，保持 100% 既有 RPC 行为与测试不变。
6. **接缝 6（平台边界 Trait）**：在 `fictil-core/secrets.rs` 定义 `SecretVaultBackend`（当前实现 `WinDpapiVault`，使本机 DPAPI 存储与未来跨设备同步 E2EE 信封加密彻底解耦），在 `fictil-ipc` 定义 `IpcTransport` 抽象边界（当前实现 `NamedPipeTransport`），在 `fictil-core/root.rs` 将 Windows 盘符校验与通用路径安全校验解耦。
7. **接缝 7（Shadow Git `refs/fictil/upstream` 基线轨道）**：在 `fictil-snapshot` 增加 `pin_upstream_ref` 与 `upstream_rev`，并在首次导入提交时同步锚定 `refs/fictil/upstream`——既支撑未来“上游发新版三方合并”，也支撑跨设备云同步时仅传输几 KB 的 `refs/fictil/upstream..HEAD` 魔改补丁包（无需上传百 MB 源码与依赖）。

---

## 4. 总体系统拓扑与核心支柱设计

```mermaid
flowchart TB
    subgraph UI["表现层（渐进式暴露：B 端零黑话 / A 端可钻高级）"]
        Studio["fictil-studio（主页 / 灵动胶囊 / 伴生窗 / 权限卡）"]
    end

    subgraph Control["核心控制面（普通权限，单写协调）"]
        Daemon["fictild（rpc/* + supervisor/* + 安全体检 + 工具链管理）"]
        Gateway["fictil-gateway（*.fictil.local 反代 + 按应用 Egress 域名白名单代理 + OAuth 回调中转）"]
    end

    subgraph Guard["可选轻量护盾（一次性 UAC，纯用户态零内核驱动）"]
        Wfp["FictilGuard（FWPM_SESSION_DYNAMIC + FWPM_CONDITION_ALE_PACKAGE_ID + 回环豁免）"]
    end

    subgraph Drivers["SandboxDriverRegistry（多驱动同机并存）"]
        L2["win-appcontainer（默认 L2：低权 SID + 精确目录 ACL + 隔离注册表/凭据）"]
        L1["win-userland（L1 兼容舱：环境变量重定向 + Job Object）"]
        L0["host-tool（高级舱：host_user / host_admin + WM_CLOSE 优雅退出）"]
        Future["未来插槽：wsl2-microvm / cloud-sandbox / macos-seatbelt"]
    end

    subgraph Surfaces["多表现表面（SurfaceKind）"]
        WebRunner["fictil-runner --mode web（专属 /pac/<app-id>.js）"]
        WidgetHost["fictil-runner --mode widget-host（共享 WebContext + 单 WebView 拦截）"]
        Overlay["fictil-runner --mode overlay（无注入微框 + WGC 截屏）"]
        Headless["Headless / Terminal（M9+ 按需点亮）"]
    end

    Studio --> Daemon
    Daemon --> Gateway
    Daemon -->|"声明式 SID/端口规则 IPC"| Wfp
    Daemon --> L2
    Daemon --> L1
    Daemon --> L0
    Daemon -.-> Future
    L2 -->|"仅允许 127.0.0.1 网关端口"| Gateway
    Wfp -.->|"内核级按 SID 拦直连外网与旁路本地端口"| L2
    Gateway --> WebRunner
    Gateway --> WidgetHost
    L2 --> Overlay
    L1 --> Overlay
    L2 -.-> Headless
```

### 4.1 支柱一：L2 内核级安全沙盒与二维应用权限模型（`M8-B`）

#### 二维正交权限卡
- **隔离与文件视野（`IsolationLevel` + `grantedFolders`）**：
  - `appcontainer`（默认安全隔离）：独立低权 AppContainer SID；仅授 `<sandbox>/` 读写 ACL 与 `<FictilRoot>/runtimes/` 只读 ACL；内核强制拦截访问 `C:\Users`、浏览器 Cookie/密码、`.ssh`、`<FictilRoot>/config/secrets.dpapi`、`\\.\pipe\fictild-<sid>` 及 `HKCU\...\Run`；支持**单目录白名单授权**（只把用户选定的某一个目录如 `D:\MyNotes` 按只读/读写 ACL 授给该应用 SID）；卸载时调用 `DeleteAppContainerProfile` 连同虚拟注册表与隔离凭据库彻底零残留销毁。
  - `userland_compat`（兼容模式）：现有 `WinUserlandSandbox`，用于少数与 AppContainer 不兼容的受信任软件，UI 明确标橙提示。
  - `host_user` / `host_admin`（宿主机工具，折叠于高级选项）：透传真实 `USERPROFILE`/`APPDATA`/`LOCALAPPDATA`/`TEMP`；`host_admin` 经 `ShellExecuteExW("runas")` 提权并弹红字确认声明无沙盒防作恶保护。
- **网络策略（`NetworkPolicy`）**：
  - `offline`（纯离线）：纯静态/无回环原生应用在零管理员 AppContainer 下直接不授予任何网络能力；含本地 Web 后端应用通过 `FictilGuard` WFP 仅放行自身回环与网关端口、阻断一切非回环连接；`host_user` 可通过 WFP `FWPM_CONDITION_ALE_APP_ID` 按路径断网（如清理工具可清盘但无法外传数据）。
  - `allowlist`（域名白名单，防采集核心）：AppContainer 下 WFP 阻断一切直连公网/局域网，强制所有外联经过 `fictil-gateway` 按应用出口代理（校验 HTTP `Host` 与 HTTPS `CONNECT` 目标域名，支持 `*.example.com` 通配符），拦下一切未授权遥测/统计域名并实时推送拦截事件至胶囊/侧栏，支持**不重启应用**一键临时放行、加入白名单或永禁。
  - `full`（自由联网）：允许正常联网，但 WFP 仍禁止沙盒进程横向探测宿主机其他本地端口（本机数据库、SMB、其他沙盒端口）。

#### 双态部署与共享 `widget-host` 精准适配
- **免管理员优雅降级**：未安装可选 `FictilGuard` 时，纯静态前端、桌面小组件与离线原生 GUI 仍可零管理员直接运行在无网络能力 AppContainer；需要回环端口的 Web 后端降级为 L1 + 按应用 PAC 软白名单，并引导用户一键开启内核护盾。
- **解决 Windows WFP 回环机制**：启用 `FictilGuard` 时，AppContainer 令牌授予网络能力以通过 WFP 初始门控，同时由 `FictilGuard` 注册 `NetworkIsolationSetAppContainerConfig` 回环豁免并在 `FWPM_SESSION_DYNAMIC` 会话中添加高权重 `FWPM_CONDITION_ALE_PACKAGE_ID` 过滤规则（服务崩溃或退出即自动清空所有规则，绝无残留）。
- **兼容 `v0.3.0-beta.1` 共享 `widget-host`**：独立 Web 窗口走专属 `/pac/<app-id>.js`；共享 `widget-host` 维持单一 `WebContext` 的低内存优势，在每个小组件独立的 `ICoreWebView2` 上注册 `WebResourceRequested` 过滤器按 `app_id` 实时执行 `offline` / `allowlist` 拦截并上报审计日志；若小组件含后台服务，后台进程独立运行在 AppContainer + WFP 下。

#### 登录、云同步与 OAuth 闭环
- 大厂 OAuth（如 Google/GitHub）支持拉起系统默认浏览器登录，回调由 `fictil-gateway` 的 `/oauth/<app-id>/callback` 中转回沙盒；声明的自定义协议（`oauthSchemes`）经确认后写当前用户 `HKCU\Software\Classes\<scheme>` 并在卸载时原子清理。
- AppContainer 独立凭据库 + WebView2 稳定 Origin 保证重启与 Shadow Git 回滚均不掉登录，且应用间凭证彻底隔离、`ToolPolicyGate` 禁止 AI 接触 `webview2/` 与 `userdata/` 凭据。

#### 导入前静态 + AI 安全体检 & 两阶段构建强隔离
- 导入源码或 `.exe` 后、执行任何命令前，自动扫描 `package.json scripts`、`build.rs`、`CMakeLists.txt`、`setup.py`、外联域名、遥测 SDK、混淆执行、敏感路径及 PE `requireAdministrator` 清单，输出红/黄/绿报告并自动推荐最紧默认权限卡。
- 构建分为两阶段：① 依赖拉取仅放行官方包仓库/镜像域名；② 源码编译全程在目标应用的 AppContainer 内默认断网执行，共享 `<FictilRoot>/store/` 对未验证仓库以只读挂载，编译缓存按信任域隔离，彻底堵死恶意构建脚本窃密与跨应用缓存投毒。

---

### 4.2 支柱二：100% 内部化的多语言工具链池（`M9 – M10`）

所有工具链与缓存统一收纳于 `<FictilRoot>` 内部（零系统散落、按需下载、SHA-256 校验、支持国内镜像预设、在设置页「工具链与存储」独立计量并一键卸载）：

| 波次 | 工具链 | `<FictilRoot>` 内部路径 | 隔离环境变量与国内镜像 |
| :---: | :--- | :--- | :--- |
| 已有 | `uv` / `node` / `pnpm` / `git` | `runtimes/{uv,node,pnpm,git}` + `store/{uv-*,pnpm-store}` | 现有配置完全保留 |
| **波次 1（M9）** | **Go** | `runtimes/go` + `store/go` | `GOROOT`、`GOPATH`、`GOMODCACHE`、`GOCACHE`、`GOTOOLCHAIN=local`、`CGO_ENABLED=0`；国内 `GOPROXY=https://goproxy.cn,direct` |
| **波次 2（M10）** | **CMake + Ninja** | `runtimes/{cmake,ninja}` | 加入隔离 `PATH`，默认 `CMAKE_GENERATOR=Ninja` |
| **波次 2（M10）** | **LLVM-MinGW** | `runtimes/llvm-mingw` | UCRT Clang / LLD / MinGW-w64 便携 ZIP |
| **波次 2（M10）** | **便携 MSVC + Windows SDK** | `runtimes/msvc/{vc,sdk}` | **首次弹出微软 Build Tools 协议确认框** → 直连微软官方 VS Release Manifest 纯用户态解包（零注册表、零 VS Installer、绝不二次分发）；注入 `PATH`/`INCLUDE`/`LIB`/`VCINSTALLDIR`/`WindowsSdkDir` |
| **波次 2（M10）** | **Rust + `sccache`** | `runtimes/{rust,sccache}` + `store/{cargo,sccache}` | `RUSTUP_HOME`、`CARGO_HOME`（绝不写 `%USERPROFILE%`）、`RUSTC_WRAPPER=sccache`；国内 `rsproxy.cn` |
| **波次 3（M10 按需）** | **`.NET SDK`** | `runtimes/dotnet` + `store/nuget` | `DOTNET_ROOT`、`DOTNET_CLI_HOME`、`NUGET_PACKAGES`、`DOTNET_CLI_TELEMETRY_OPTOUT=1` |

#### 编译型应用与多进程生命周期
- `BuildSpec` 同时兼容前端 `staticDist` 与编译产物 `outputBinary`（相对路径强校验防 symlink/reparse 逃逸）；
- `Customizer Agent` 改完编译型源码后，自动在 AppContainer 内触发增量编译（配合 `sccache` 提速），编译错误自动喂回 AI 自愈，成功后先优雅停止旧进程再启动新二进制。

---

### 4.3 支柱三：克制的现成 `.exe` 托管与 CLI 壳化（`M9` & `M11`）

1. **常规支持（M9）**：免提权绿色单文件 `.exe` / 便携 ZIP → 复制入 `<sandbox>/workspace/`、提取 PE 高清 `.ico`（`RT_GROUP_ICON` / `RT_ICON`）、展示 SHA-256 与数字签名状态、默认进 **L2 AppContainer + 离线/白名单锁**、挂载 Overlay 微框/灵动胶囊/快捷方式；Companion 自动切为「配置/日志/主题/插件辅助模式」（改配置同样走快照回滚）。
2. **CLI `.exe` 一键套可塑 Web 壳（M9）**：针对 `yt-dlp.exe`、`ffmpeg.exe` 等命令行工具或开源 Go/Rust CLI，AI 一键基于 `blank-web-vite` 生成可视化可塑前端 + 受控本地参数桥接，将其变成人人会用的独立桌面软件。
3. **高级宿主机工具模式（M11，折叠隐藏）**：仅在设置中显式开启「高级开发者选项」后可见 `host_user` / `host_admin`（覆盖清理工具、`Pavise.exe` 等）；启用弹红字风险告知（提权程序无沙盒防作恶保护），开源仓库优先引导源码审计后内部自编译；停止进程严格执行 **先发 `WM_CLOSE` 等待优雅还原状态（默认 5 秒）→ 超时再确认兜底**；`host_admin` 明确降级为无侵入式普通微框的外部提权托管通道。

---

### 4.4 支柱四：面向大众（B）的破圈体验与安全配方生态（`M11` 及后续）

1. **「一句话从零捏软件 / 桌面小组件」向导**：用户无需懂 Git 或技术栈，自然语言描述需求 → 自动匹配最轻坯子与当前已配模型/本地 CLI 桥接 → 现场生成并直接以独立桌面窗口或透明玻璃小组件运行，可随时 `Alt+K` 看着界面继续改。
2. **灵动胶囊上下文直达（借鉴 uTools 高频交互，依托 `triggers` + 单文件临时 ACL）**：用户将文件（如 `.sqlite` / `.svg` / `.pdf` / 图片）拖入顶部灵动胶囊，或复制文本/图片后按 `Alt+Shift+K`，胶囊依据蓝图 `triggers` 自动匹配对应沙盒应用并仅授予该单文件临时 ACL 直达处理——把“应用启动器”升级为高频效率中枢，同时保持 AppContainer 不暴露整盘。
3. **`.fictil` 安全可塑配方包分享**：基于 M8-A 完成的蓝图/本机态分离，一键导出不含个人数据、密钥和本机路径的轻量 `.fictil` 配方包；接收方导入自动先过安全体检并以声明最小权限运行。
4. **上游更新同步 + AI 自动解决魔改冲突**：基于 M8-A 落地的 `refs/fictil/upstream` 基线轨道，一键拉取上游新版本执行三方合并，冲突交由 AI 结合用户历史改造摘要自动消化并可一键回滚。
5. **Local-First 可选账号与多端云同步（预留 `SyncProvider` 扩展层）**：
   - 坚持不登录 100% 离线可用；未来可选接入官方云账号或用户自建 WebDAV / Git / S3 同步后端；
   - **同步边界**：仅同步 `sync_id` + 可移植蓝图 `fictil.manifest.json` + 上游 commit + 几 KB 级 `refs/fictil/upstream..HEAD` 魔改补丁 + `Settings` 可同步偏好 + 可选的轻量 E2EE 用户数据（如便签/笔记）；绝不同步本机绝对路径、`node_modules`/`.venv`/`runtimes`/`store` 与裸 DPAPI 密文（跨机密钥若开启同步必须走独立用户口令/Passkey 派生的端到端加密信封）。

---

## 5. 分阶段演进路线图（`M8-A` → `M11`）

| 里程碑 | 核心目标 | 预计周期 | 关键出口验收门禁 |
| :--- | :--- | :---: | :--- |
| **`M8-A`｜架构接缝加固与模块解耦** | 拆解 `daemon.rs`/`app_runner.rs`；落地 `SandboxDriverRegistry`、数据驱动 `ToolchainCatalog`、三层解耦（`services[]`/`RouteRule`/`SurfaceKind`）、蓝图与本机态分离、`CapabilitySet`、`triggers`、`apps.sync_id`、`PortableSettings`、平台边界 Trait 与 Shadow Git `refs/fictil/upstream` | ~1 周 | 零功能回退；`cargo test --workspace` 与 `apps/web-ui` 全量测试 100% 通过；既有 v0.1–v0.3 沙盒与配置无缝加载 |
| **`M8-B`｜L2 内核安全底座与网络护盾** | `WinAppContainerSandbox`（静态/离线原生零管理员生效）+ 可选 `FictilGuard`（用户态 WFP 动态过滤与回环豁免）+ `fictil-gateway` 域名白名单出口代理 + `widget-host` 单 WebView 拦截 + 导入前安全体检 + 人话「应用权限卡」与实时拦截提醒 | 2–3 周 | 真机红队测试：沙盒内恶意脚本读桌面/读 `secrets.dpapi`/连 `fictild` 管道/写自启动/直连公网全部内核级拒止；`allowlist` 支持不重启热放行；NSIS 卸载零残留 |
| **`M9`｜Go 全链路 + 多进程 + 免提权 `.exe` 与 CLI 套壳** | 内部工具链可视化管理中心；便携 **Go** 全链路；多服务 `services[]` 与 `outputBinary` 增量重编重启；绿色 `.exe`/ZIP 导入 + PE 图标提取 + `WM_CLOSE` 优雅停止 + CLI `.exe` 一键套可塑 Web 壳 | 2 周 | 真机跑通 2 个 Go 开源样本（Web + GUI）与 2 个便携 `.exe`（含 1 个 CLI 套壳），全程 AppContainer 隔离且零宿主机残留 |
| **`M10`｜重编译全栈内部化（Rust / C++ / MSVC / `.NET`）** | 内部 `CMake`/`Ninja`/`LLVM-MinGW`/微软协议确认解包的便携 `MSVC+WinSDK`/内部 `rustup+cargo`/`sccache`/便携 `.NET SDK`；两阶段断网编译防投毒；解锁 `node-gyp` 与原生编译开源样本 | 2–3 周 | `%USERPROFILE%\.cargo`/`.rustup`、`C:\Program Files` 与系统 `PATH` 零新增；编译期断网防窃密通过实测；重型工具链可一键卸载回收空间 |
| **`M11`｜面向大众（B）的破圈体验与生态闭环** | 「一句话零门槛造软件/小组件」；OAuth 系统浏览器登录回调与自定义协议清理；`.fictil` 配方安全导出导入；上游同步三方合并 + AI 解冲突；高级模式下 `host_user`/`host_admin` 受控入口 | 2–3 周 | 非技术用户零 Git 一句话生成常驻小组件；带账号登录/本地目录同步的应用在 AppContainer + 白名单 + 单目录授权下全链路跑通；上游更新三方合并回归通过 |
