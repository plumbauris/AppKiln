# AppKiln（软陶）v0.2 架构与交互设计文档：可塑桌面层（Malleable Desktop Layer）

- **日期**：2026-12-31
- **状态**：已批准（Approved — Ready for M5–M7 Implementation Planning）
- **前置基线**：AppKiln v0.1 MVP（M0–M4 已全部合入 `main`）
- **目标平台**：Windows 10 1903+ / Windows 11 x64（完整兼容家庭版，零管理员权限、零内核驱动、零 DLL 注入）
- **开源协议**：Apache-2.0（所有代码 100% 洁净室原创，严禁复制外部 GPL 项目代码）
- **界面语言**：中英双语 i18n（`zh-CN` / `en` 严格键对齐）

---

## 1. 设计意图与背景（Intent & Why）

AppKiln v0.1 已经跑通了「源码进沙盒 → 独立应用窗运行 → 磁吸伴生 AI 改造与双轨回滚 → 宿主托管安装与零残留卸载 → 精选配方与 6.35 MB NSIS 安装包」的完整工程闭环。

但 v0.1 的日常交互形态仍偏传统“后台管理控制台”（一个 1120×760 的常规窗口）。借鉴现代 Windows 桌面交互标杆 **`fursonek/smooth`**（极简悬浮玻璃岛与交互胶囊）与 **`eythaann/Seelen-UI`**（壁纸动态取色磨砂玻璃、桌面 Web 小组件层、窗口平铺编排）的形态精华，**v0.2 将 AppKiln 进化为一套轻量、通透、无侵入的「可塑桌面层（Malleable Desktop Layer）」**：

1. **平时近乎隐形，唤起即刻丝滑**：顶部悬浮一颗极窄的「软陶灵动胶囊（Kiln Pill）」，点击或按 `Alt+Shift+K` 在同窗内无延迟展开为磨砂玻璃快捷面板（搜索/粘贴 GitHub 链接直导、应用秒启、运行状态与黄灯审批直达、精选配方）；完整 Studio 退居设置、日志与 Disk Saver 深度工作台。
2. **让普通用户用嘴捏自己的 Windows 桌面小组件**：把 AppKiln 的“源码沙盒 + AI 看着改”延伸到桌面贴纸小组件形态（待办、番茄钟、便签、状态卡片），通过单一共享 WebView2 宿主压低常驻内存，默认安静贴在桌面底层（`Win+D` 仍可见），悬停即可拖拽、置顶或一键唤起 AI 改造。
3. **改造时自动并排，改完自动还原**：在较宽或最大化的应用窗上唤起 `Kiln Companion` 时，自动温和并排双窗（约 66% / 34%）消除遮挡，退出改造后自动精准还原原尺寸与最大化状态。
4. **融入每一块用户的桌面**：事件驱动采样 Windows 壁纸主色并执行 WCAG AA 对比度钳制，让灵动胶囊、伴生窗与小组件呈现自然通透的动态磨砂玻璃质感（同时提供经典暖陶预设与 Win10 无黑边降级）。

---

## 2. 目标、非目标与反目标（Goals, Non-Goals, Anti-Goals）

### 2.1 v0.2 核心目标（Goals）
- **顶部悬浮灵动胶囊 + 展开玻璃岛（Kiln Pill）**：同窗无闪烁变形展开，支持全屏游戏/视频自动隐藏、可选顶边吸顶收缩、`Alt+Shift+K` 全局快捷键与系统托盘控制。
- **壁纸动态取色磨砂玻璃引擎**：基于系统壁纸变更事件零轮询取色，严格保障文本/描边 WCAG AA 对比度；Win11 启用原生 Acrylic/Mica，Win10 1903+ 优雅降级无黑边；支持一键切回「经典暖陶」主题。
- **AI 可塑桌面小组件（Widget Mode）与共享轻量宿主**：单一 `appkiln-runner --mode widget-host` 进程托管全部活跃小组件（共享 WebView2 浏览器/GPU/网络进程并保留 Chromium 默认按 Origin 独立渲染进程隔离；`widget-host` 进程树专用工作集预算：1–2 个静态小组件 `≤ 90 MB`、4–5 个静态小组件 `≤ 160 MB`，较独立多窗省 50%+）；支持全部 `kind: "web"` 应用（含纯前端/静态构建及 Node/Python 后端服务），同一 `app_id` 与独立窗口形态互斥运行；默认贴桌面底层且 `Win+D` 可见、支持点击直接键入文字、单组件一键置顶/锁定/悬停呼出 AI 改造，卸载按 Origin 精准零残留清理；新增 2 个空白小组件坯子模板（`blank-widget-notes`、`blank-widget-pomodoro`）。
- **智能双窗临时并排（Auto-Tile Pair）**：唤起伴生 AI 窗时若右侧放不下或目标窗已最大化，自动记录原 `WINDOWPLACEMENT` 并与伴生窗临时并排（约 66% / 34%），关闭时若用户未手动移走目标窗则精准还原。
- **智能双态后台生命周期**：有开启的灵动胶囊或桌面小组件时保持轻驻（可选用户级开机自启）；关闭胶囊与全部小组件后，自动恢复 v0.1 的 `idleExitSecs`（10 秒）闲时全退。
- **100% 向后兼容 v0.1 数据**：现有 `registry.db`、`settings.json` 与 `kiln.manifest.json`（`schemaVersion: 1`）零破坏平滑升级。

### 2.2 非目标（Non-Goals）
- **不替换 Windows 原生任务栏、开始菜单或全局 `Alt+Tab` 切换器**。
- **不做全局平铺窗口管理器（TWM）**（仅针对当前开启 AI 改造的目标应用窗 + `Kiln Companion` 做临时双窗配对）。
- **不做动态视频/HTML 互动壁纸引擎**（壁纸仍由 Windows 原生管理，AppKiln 只读壁纸图像取色）。
- **不引入 Phase 2 强隔离沙盒后端（WSL2 MicroVM / 云沙盒）或导出独立安装包**。

### 2.3 反目标（Anti-Goals — 绝不可触碰的红线）
- **严禁破坏或隐藏系统任务栏**：普通用户绝不能出现“装完软件我的 Windows 任务栏没了”的恐慌体验。
- **严禁复制外部 GPL 项目源码**：仅借鉴 `smooth`（GPL-3.0）与 `Seelen-UI` 的产品交互理念，所有代码 100% Apache-2.0 原创。
- **严禁依赖易碎的未公开 `WorkerW` 父窗口劫持或跨进程 `GWLP_HWNDPARENT` 导致 Win11 24H2+ 黑屏、无法点击或挂起 Explorer**：桌面底层小组件采用非托管标准 Win32 `WS_EX_TOOLWINDOW` + `HWND_BOTTOM` 约束、最小化拦截及桌面壳层前景重排机制，绝不注入或附挂到 `explorer.exe`。
- **严禁动态取色产生不可读文字**：无论用户壁纸是纯白、纯黑还是高饱和霓虹色，前景文字对比度必须经算法钳制至 `>= 4.5:1`。
- **严禁游戏/全屏播放时胶囊遮挡画面或抢焦点**：检测到全屏独占/全屏应用或演示模式时立即自动隐藏胶囊且绝不抢夺焦点。
- **严禁自动并排后遗留错位或屏外窗口**：目标窗被用户手动拖动过则不强行覆写；若目标窗在伴生期间崩溃/关闭或 Studio 异常退出，不执行错误还原，绝不把第三方窗口挪到屏幕外。

---

## 3. 硬性工程约束（Constraints）

1. **零管理员权限（Windows 家庭版全兼容）**：
   - 可选开机自启仅写当前用户注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AppKiln`（绝不写 `HKLM` 或管理员计划任务）；NSIS 卸载钩子 `NSIS_HOOK_PREUNINSTALL` 同步清理该 `HKCU` 键值。
2. **文件读取与国际化规范**：
   - 读取外部/用户 JSON 文件一律剥离可选前导 UTF-8 BOM（`\u{feff}`）。
   - `apps/web-ui/src/i18n/locales/{zh-CN,en}.json` 保持严格键对齐。
3. **异步线程与 Win32 隔离**：
   - 所有同步阻塞 Win32 API（壁纸读取/解码、`SHQueryUserNotificationState`、`SetWindowPos`、`GetWindowPlacement`、WebView2 清理）严禁阻塞 Tokio 异步工作线程。
4. **单写注册表原则不变**：
   - `appkilnd` 仍是 `registry.db` 的唯一写入者；`appkiln-studio` 与 `appkiln-runner` 均通过现有用户 SID DACL 保护的 Named Pipe IPC 与 `appkilnd` 通信。

---

## 4. 架构方案对比与最终选型（Approaches）

针对“如何承载常驻灵动胶囊与低内存桌面小组件”，我们评估了三条路线：

| 方案 | 架构做法 | 优势 | 权衡 / 代价 |
| :--- | :--- | :--- | :--- |
| **方案一（已选定）**：Tauri v2 同窗变形胶囊 + 共享 `appkiln-runner --mode widget-host` | 胶囊与展开玻璃岛共用 `appkiln-studio` 内单个透明无边框 Tauri 窗口（关闭主工作台时销毁主窗 WebView 仅留 `pill` 窗与托盘）；全部桌面小组件由单个 `appkiln-runner --mode widget-host` 进程共享 WebView2 浏览器/GPU 托管（保留按 Origin 渲染进程隔离）；壁纸取色与并排几何落在 `kiln-window` | 100% 复用现有 Tauri v2 + React + `kiln-gateway` 底座；胶囊→玻璃岛 **0ms 无闪帧弹簧变形**；设计系统与双语 UI 高度一致；安装包保持 ~7–8 MB；1–2 个静态小组件 `≤ 90 MB`、4–5 个 `≤ 160 MB`（较独立多窗省 50%+ 且保留进程隔离） | 常驻灵动胶囊静息内存约 55–75 MB（高于纯原生 Win32 自绘，但用户可一键关闭胶囊恢复 0 MB 闲时全退） |
| **方案二**：纯原生 Rust Direct2D/DComp 胶囊 + Tauri 展开面板 | 收起态胶囊用原生 Rust Direct2D/DComp 自绘（~15–25 MB），点击后唤起 Tauri WebView2 展示展开玻璃岛 | 收起态常驻内存极致轻量（最接近 `smooth`） | 需维护两套截然不同的 UI 渲染栈（D2D 与 React/Tailwind）；展开动效跨进程衔接易闪帧或冷启卡顿；中文排版、高 DPI 与动态玻璃同步复杂度翻倍 |
| **方案三**：拆出独立 `appkiln-shell.exe` + 每小组件独立 WebView2 进程 | 独立外壳二进制 + 沿用每小组件单独 `appkiln-runner` 进程 | 卸载小组件可直接删目录 | 每增加 1 个小组件多占 60–80 MB RAM，4–5 个组件即突破 350 MB，违背轻量化目标 |

**最终选定「方案一」**：在保持极小安装包体积、单技术栈高效迭代与严格进程级安全隔离的同时，获得零延迟同窗变形体验和远优于多窗方案的共享小组件内存表现。

---

## 5. 核心模块与交互详细设计

### 5.1 软陶灵动胶囊与展开玻璃岛（`appkiln-studio` `/pill` + 系统托盘）

#### 窗口拓扑与内存回收
`appkiln-studio.exe` 承载三个前端路由（同属一个 `apps/web-ui` 构建产物，共享一个 Tauri WebView2 浏览器实例）：
- `/pill`（窗口标签 `pill`）：常驻灵动胶囊与展开玻璃岛（无边框、透明、无阴影硬框、`WS_EX_TOOLWINDOW` 不占任务栏、顶部居中悬浮）。
- `/studio`（窗口标签 `main`）：完整工作台（首次引导、应用库详情、AI 模型设置、微框与主题设置、诊断与 Disk Saver）。**当 `pill_enabled == true` 时，用户点击 `main` 窗口关闭按钮将销毁 `main` WebView（而非退出进程）释放内存；再次点击展开面板的「工作台」或托盘菜单时按需重建。**
- `/companion`（窗口标签 `companion`）：磁吸/自动并排伴生 AI 改造窗（沿用 v0.1 协调器并升级并排能力）。

> **首次启动引导边界**：若启动 `appkiln-studio` 时 `KilnRoot` 尚未配置，直接打开 `/studio` 引导向导；配置完成后再按 `settings.pillEnabled` 切出灵动胶囊。

#### 同窗变形与命中区域安全
- **收起态（Collapsed）**：HWND 物理尺寸精确收缩为胶囊本体 + 阴影安全留白（逻辑尺寸约 `280 × 44 px`），位于主显示器顶边居中（距顶 `8 px`），绝不产生覆盖桌面的不可见拦截层。内容包含：
  - 动态强调色状态点（AI 改造中呈温和呼吸光效）+ `AppKiln` 品牌徽记；
  - 运行中应用计数徽标；
  - 若存在待处理的黄灯安全审批，高亮琥珀色审批脉冲点（点击直接展开审批区）；
  - 轻量快捷键提示 `Alt+Shift+K`。
- **展开态（Expanded Glass Island）**：点击胶囊或按下全局快捷键 `Alt+Shift+K` 时，HWND 平滑切换至展开尺寸（逻辑尺寸约 `580 × 460 px`，自动钳制在当前工作区宽/高内），内部以 200ms 弹性过渡展开四块高频能力：
  1. **Omni 输入条**：输入关键词实时过滤已装应用；粘贴 `https://github.com/...` URL 或本地路径回车直接触发导入；
  2. **已装应用秒启网格**：展示应用图标（`.kiln/icon.ico` 或首字母陶标）、运行中绿点与小组件标记（若含 Node/Python 后台服务附轻量“后台服务”徽标）；单击即启动或聚焦当前活跃形态（若该应用正作为小组件运行，则聚焦并轻闪烁提醒该小组件；右键/菜单可「切换为独立窗口打开」）；
  3. **活跃任务与黄灯审批条**：展示当前运行中应用（快捷「停止」「AI 改造」）、正在导入的进度条、以及待确认的黄灯风险审批卡（支持直接在岛内批准/拒绝）；
  4. **底部快捷栏**：「精选配方」「新建桌面小组件」「打开完整工作台」「收起/设置」。
- **失焦收起**：展开状态下点击岛外区域或按 `Esc`（且无正在输入的审批提交时）自动平滑折叠回胶囊态。

#### 全屏避让与智能吸顶收缩
- **全屏自动隐藏**：由 `appkiln-studio` 后台轻量检测（监听前景窗切换 `EVENT_SYSTEM_FOREGROUND` + `SHQueryUserNotificationState` 检查 `QUNS_BUSY` / `QUNS_RUNNING_D3D_FULL_SCREEN` / `QUNS_PRESENTATION_MODE`，辅以前景窗覆盖全屏显示器边界判定）：命中全屏游戏/视频/PPT 时立即隐藏 `pill` 窗口，退出全屏后自动恢复。
- **可选智能吸顶收缩（`pillAutoHide`）**：默认关闭（常规可见低干扰胶囊）；开启后在无待审批/无运行提醒时收缩为顶部居中 `120 × 6 px` 极细半透明光条，鼠标触碰顶边光条或按 `Alt+Shift+K` 即刻滑出。

#### 系统托盘、进程归属与双态生命周期
- 启用 Tauri v2 `tray-icon`：托盘菜单提供「显示/隐藏灵动胶囊」「打开完整工作台」「隐藏/显示全部桌面小组件」「彻底退出 AppKiln」。
- **与 `appkilnd` 闲时退出联动及无胶囊托盘态（Designer's Call）**：
  - 只要 `pill` 可见或存在活跃桌面小组件，`appkiln-studio` 保持 `register_client`（且 `appkilnd` 追踪运行中的 `widget-host` 及后端服务），守护进程保持活跃；
  - 若用户关闭了灵动胶囊（`pillEnabled == false`）但仍保留已启用的桌面小组件，此时关闭 Studio `main` 窗口将销毁 `main` WebView，仅留纯 Rust 轻量托盘驻留（0 个 Studio WebView2 进程，内存约 5–10 MB），确保用户始终能经由托盘管理小组件或彻底退出；
  - 当用户关闭/隐藏胶囊、关闭全部桌面小组件且关闭 Studio（或点击托盘「彻底退出 AppKiln」）时，`appkiln-studio` 注销客户端并退出，`appkilnd` 终止 `widget-host` 及相关托管进程并在 `idleExitSecs`（默认 10s）后干净全退。
- **`widget-host` 触发归属（Designer's Call）**：
  - `appkilnd` 统一拥有并监管 `widget-host` 子进程的生灭，但仅在 `appkiln-studio` 启动（含开机 `--minimized-to-pill`）同步已启用小组件或收到显式 widget RPC 时拉起 `widget-host`；
  - 当 Studio 未运行且用户仅双击某个独立应用的桌面快捷方式（`appkiln-launcher --app <id>`）时，`appkilnd` **不**顺带拉起桌面小组件，保持 v0.1 独立快捷方式的干净隔离与极速启动。
- **v0.1 升级默认值（Designer's Call）**：
  - 既有 v0.1 `settings.json` 平滑升级至 v0.2 时，`pillEnabled` 默认为 `true`（直接启用灵动胶囊）；托盘右键与设置首屏均提供一键关闭胶囊的开关，关闭后且无小组件时立即回归 v0.1 关闭即退行为。
- **可选用户级开机自启（`autostartEnabled`，默认 `false`）**：
  - 写入 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 键名 `AppKiln`，值为 `"<appkiln-studio.exe 绝对路径>" --minimized-to-pill`；
  - 带 `--minimized-to-pill` 启动时仅拉起灵动胶囊与已启用的桌面小组件（绝不弹大工作台窗）；
  - 卸载 AppKiln 时，NSIS `NSIS_HOOK_PREUNINSTALL` 同步执行 `DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "AppKiln"`，确保零残留。

---

### 5.2 壁纸动态取色磨砂玻璃引擎（`crates/kiln-window/src/wallpaper_theme.rs`）

#### 事件驱动采样管道（零闲时 CPU）
1. **触发时机**：`appkilnd` 启动时采样一次；`appkiln-studio` 监听 Win32 `WM_SETTINGCHANGE`（`SPI_SETDESKWALLPAPER`）与 `WM_DWMCOLORIZATIONCOLORCHANGED` 通知 `appkilnd` 刷新，或用户在设置中点击“重新采样壁纸”。
2. **安全读取壁纸源**：
   - 优先通过 `SystemParametersInfoW(SPI_GETDESKWALLPAPER, ...)`（或 COM `IDesktopWallpaper`）获取当前主显示器壁纸路径；
   - 校验目标为普通文件、非重解析点且体积 `<= 32 MiB`，解码 JPEG/PNG/BMP 后缩放到 `64 × 64` 像素采样；
   - 若用户使用纯色背景、动态幻灯片路径不可读或格式不受支持，平滑回退到 Windows 系统强调色（`DwmGetColorizationColor`），再不可得则回退至经典暖陶色 `#B84A27`。
3. **色彩聚类与 WCAG AA 对比度钳制**：
   - 剔除极低饱和度灰黑/纯白像素后取主色相，在 OKLCH / HSL 空间生成明暗两套和谐 Token（`WallpaperThemeTokens`）：
     - `source`: `"wallpaper" | "dwm_accent" | "warm_clay_fallback"`
     - `accent_light`, `accent_dark`（钳制至相对背景文字对比度 `>= 4.5:1`）
     - `accent_ink_light`, `accent_ink_dark`（按钮前景字 `#FFFFFF` 或 `#1B120D`，对比度 `>= 4.5:1`）
     - `glass_tint_light`, `glass_tint_dark`（低饱和度半透明玻璃底色，确保玻璃层下任何复杂壁纸都不影响正文可读性）
     - `border_tint_light`, `border_tint_dark`（微弱高光描边，对比度 `>= 3:1`）
   - `appkilnd` 提供 `get_theme_tokens` RPC 并在主题变化时同步至 `appkiln-studio`（注入 `:root` CSS 变量）与 `widget-host`（注入小组件玻璃壳 CSS 变量）。

#### Win11 / Win10 材质分级
| 系统版本 | 灵动胶囊 / 伴生窗 / 桌面小组件 | 完整 Studio 工作台 |
| :--- | :--- | :--- |
| **Windows 11（Build ≥ 22621）** | 原生 `Acrylic`（`DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW`）+ `DWMWCP_ROUND` 圆角 + 动态 `glass_tint` 叠层 | 原生 `Mica`（`DWMSBT_MAINWINDOW`）+ 柔和玻璃卡片 |
| **Windows 10 1903+（Build < 22000）** | 优雅降级为高质感半透明磨砂哑光卡片（CSS 半透明 `glass_tint` + 1px 高光描边 + `backdrop-filter`，禁用不稳定的旧版 AccentPolicy 黑框黑边） | 暖陶/动态色调纯色卡片，确保 100% 锐利无锯齿 |

---

### 5.3 AI 可塑桌面小组件与共享轻量宿主（`appkiln-runner --mode widget-host`）

#### 数据模型与注册表扩展（向后兼容 v0.1）
1. **`kiln.manifest.json`（保持 `schemaVersion: 1`）** 新增可选字段：
   ```json
   "widget": {
     "defaultWidth": 320,
     "defaultHeight": 240,
     "minWidth": 220,
     "minHeight": 140,
     "transparent": true,
     "defaultLayer": "desktop"
   }
   ```
   **全量 `kind: "web"` 支持（含后端服务）与单形态互斥运行**：
   - **支持范围**：任何 `kind: "web"` 应用均可启用桌面小组件模式，**既包括纯前端/静态构建（`static_dist`）应用，也包括含 Node/Python 后端服务（如 Streamlit、FastAPI、Express）的 Web 应用**。未声明 `widget` 字段时使用默认 `320×240`、`transparent: true`、`defaultLayer: "desktop"`。
   - **后端型小组件生命周期与提示**：对于需要后端进程的 Web 应用，启用小组件时由 `appkilnd` 复用现有 `ManagedAppSupervisor`（Windows Job Object 隔离 + `kiln-gateway` 反向代理）在后台拉起其沙盒服务进程，并在小组件开关/详情 UI 上明确标注「含后台服务（常驻额外内存）」；当用户隐藏/关闭该小组件或退出 AppKiln 时，`appkilnd` 立即终止对应 Job Object 进程树回收全部内存与端口，绝不残留孤儿进程。
   - **严格互斥形态（Single-Surface per `app_id`）**：同一个 `app_id` 同一时间只能以「桌面小组件」或「独立窗口」之一运行，不可双开。由此保持 `WindowHub`、`ManagedAppSupervisor` 与 `CompanionSessionEntry` 的 `app_id` 单例契约与 `Kiln Companion` 伴生截图/日志流完全唯一。若应用正作为小组件运行，点击 Pill/Studio 或 `.lnk` 快捷方式将聚焦并轻闪烁提醒该小组件；用户可通过菜单选择「切换为独立窗口打开」（`appkilnd` 先拆离小组件表面再拉起独立窗口，反之亦然）。
   - **存储隔离边界**：独立窗口继续使用 `<sandbox_dir>/webview2`，桌面小组件使用共享 `<KilnRoot>/widget-host/webview2` 下按 `http://<app-id>.kiln.local/` 隔离的 Origin 存储（二者不自动迁移浏览器 `localStorage`/`IndexedDB`，界面在首次切换形态时给出简明提示；而沙盒应用的文件与后端持久化数据位于 `<sandbox_dir>/data`，在两种形态间天然共享）。
2. **`registry.db` 新增 `widgets` 表**（`RegistryDb::open` 幂等建表，不修改现有 `apps` 表结构）：
   ```sql
   CREATE TABLE IF NOT EXISTS widgets (
       app_id TEXT PRIMARY KEY REFERENCES apps(id) ON DELETE CASCADE,
       enabled INTEGER NOT NULL DEFAULT 0,
       x INTEGER,
       y INTEGER,
       width INTEGER NOT NULL DEFAULT 320,
       height INTEGER NOT NULL DEFAULT 240,
       monitor_id TEXT,
       layer TEXT NOT NULL DEFAULT 'desktop', -- 'desktop' | 'top'
       locked INTEGER NOT NULL DEFAULT 0,
       opacity REAL NOT NULL DEFAULT 0.92
   );
   ```
3. **新增 2 个内置空白小组件模板**（嵌入 `kiln-agent` 模板库）：
   - `blank-widget-notes`：透明玻璃质感 AI 可塑便签小组件（本地 `localStorage` 持久化，开箱支持动态玻璃 CSS 变量）；
   - `blank-widget-pomodoro`：极简桌面番茄钟/倒计时小组件（演示交互动效与透明圆角卡片）。

#### 共享单进程小组件宿主（`appkiln-runner.exe --mode widget-host`）
- **进程隔离与内存预算口径**：
  - 由 `appkilnd` 按需拉起唯一一个 `appkiln-runner.exe --mode widget-host --user-data-dir <KilnRoot>/widget-host/webview2 --pac-url <pac> --pipe <daemon_pipe>` 进程；当所有小组件关闭/卸载时自动优雅退出。
  - 该进程通过控制管道接收 `appkilnd` 指令：`add_widget`、`remove_widget`、`update_widget_layout`、`set_widget_layer`、`set_widget_locked`、`set_theme_tokens`、`capture_widget`、`set_pick_mode`、`reload_widget`、`purge_widget_origin`、`shutdown`。
  - 所有活跃小组件共享同一个 WebView2 浏览器、GPU 与网络服务进程，同时**保留 Chromium 默认严格的按 Origin 独立渲染进程隔离**（绝不使用 `--renderer-process-limit=1` 妥协隔离），防止单个导入的第三方小组件崩溃或死循环拖垮其他小组件。每个小组件拥有独立无边框透明 HWND 与独立的 `http://<app-id>.kiln.local/` Origin，与 `kiln-gateway` 静态固化 / 开发态热更新 / 后端反向代理无缝兼容。
  - **验收内存口径**：仅计量 `widget-host` 及其 `msedgewebview2.exe` 子进程树的 **Private Working Set（专用工作集）**（与 `appkiln-studio` 本身的 ~55–75 MB 及用户自行启用的后端 Node/Python 服务进程分开计量）——验收目标为 **1–2 个活跃静态小组件 `≤ 90 MB`，4–5 个活跃静态小组件 `≤ 160 MB`**（较 5 个独立 WebView2 窗口 350+ MB 节省超 50%）。
- **桌面底层 Z-Order、`Win+D` 保护与可编辑焦点（Designer's Call：零 `WorkerW` 劫持、零注入）**：
  - **贴桌面层（`layer == "desktop"`，默认）**：采用非托管 `WS_POPUP | WS_EX_TOOLWINDOW`（不出现在任务栏和 `Alt+Tab`，且**不**常驻 `WS_EX_NOACTIVATE`），严禁 `SetParent(..., WorkerW)` 或跨进程 `GWLP_HWNDPARENT`。
  - **允许点击直接输入而不遮挡其他窗口**：在 `WM_MOUSEACTIVATE` 中返回 `MA_ACTIVATE` 让交互式小组件（如 `blank-widget-notes`）能正常获得键盘焦点输入文字，同时在 `WM_WINDOWPOSCHANGING` 中强制 `hwndInsertAfter = HWND_BOTTOM`（普通应用窗口存在时绝不升至其上方）。
  - **兼容 Win10 / Win11 24H2 的 `Win+D` 显示桌面保护**：窗口不设 `WS_MINIMIZEBOX` 并拦截非用户触发的最小化消息；同时监听 `EVENT_SYSTEM_FOREGROUND`，当检测到前景窗口切换为桌面壳层（`Progman` 或带 `SHELLDLL_DefView` 的 `WorkerW`，即触发“显示桌面/`Win+D`”）时，将 `desktop` 层小组件临时重排至桌面壳层正上方（`SetWindowPos(hwnd, HWND_TOP, ..., SWP_NOACTIVATE)`）确保 `Win+D` 后仍可见；一旦任意普通应用窗口重新获得前景焦点，立即恢复 `HWND_BOTTOM`。
  - **置顶层（`layer == "top"`）**：单组件一键切换为 `HWND_TOPMOST` 轻量置顶浮窗（适合番茄钟/实时监控），全屏游戏时可随全局策略暂停置顶避免遮挡。
- **悬停毛玻璃顶栏（宿主级 Shadow DOM 注入）**：
  - 静止态完全隐形，仅展示小组件自身内容（配合可选 `transparent` 透明画布与原生圆角毛玻璃）；
  - 鼠标悬停在小组件顶部 28px 区域时，平滑浮现极简半透明控制条：
    - 左侧拖拽把手（`locked == false` 时触发原生无边框窗口拖拽；四角隐形拖拽边支持缩放，结束后防抖持久化坐标尺寸到 `registry.db`）；
    - 右侧 4 个紧凑图标按钮：**置顶/贴桌面切换**、**锁定位置**、**唤起 AI 改造（`Alt+K`）**、**隐藏小组件**。
  - 同样完整复用 v0.1 WebView2 桥接能力（元素点选、`CapturePreview` 截屏、Console/Network 报错捕获与 Shadow Git 双轨快照回滚）。
- **卸载零残留（Per-Origin 清理）**：
  - 调用 `uninstall_app` 卸载一个启用了小组件的应用时，`appkilnd` 先通知 `widget-host` 销毁该组件 HWND 并清理该 `http://<app-id>.kiln.local` Origin 下的 WebView2 存储（执行 origin-scoped 存储清理，确保不伤及其他存活小组件的数据），再移除 `widgets` 表记录并删除 `<KilnRoot>/sandboxes/<app-id>/`。

---

### 5.4 智能双窗临时并排伴生（Auto-Tile Pair）

扩展 `crates/kiln-window/src/geometry.rs` 与 `apps/appkiln-studio/src/companion.rs`：

1. **触发判定**（`settings.autoTileCompanion == true`，默认开启；桌面小组件模式不触发重排，仍沿用侧边贴靠）：
   - 获取目标 `HWND` 所在显示器的工作区 `work_area`、`GetWindowPlacement`（记录 `showCmd`、`rcNormalPosition`）以及 `DWMWA_EXTENDED_FRAME_BOUNDS` 物理外框 `target_rect`。
   - 若目标窗未最大化且 `work_area` 右侧或左侧剩余空间 `>= companion_width + gap`，沿用 v0.1 **纯磁吸贴边**（不改变目标窗尺寸）。
   - 若目标窗处于最大化（`SW_SHOWMAXIMIZED`）或剩余空间不足以无遮挡放下伴生窗，且 `work_area.width >= min_target_width (480dp) + min_companion_width (340dp) + gap (8dp)`：
     - 进入 **Auto-Tile Pair**：保存 `SavedTargetPlacement { app_id, hwnd, pid, original_placement, tiled_target_rect }`；
     - 目标窗分配工作区左侧约 **66%** 宽度（全高、留 8px 边距），若原为最大化先温和 `ShowWindow(SW_RESTORE)` 再 `SetWindowPos`；
     - 伴生窗紧贴目标窗右侧约 **34%** 宽度（钳制在 `360–460 dp` 之间，确保目标窗尽可能宽敞）。
2. **安全还原规则**：
   - 关闭伴生窗或切换到另一个应用前，验证目标 `HWND` 仍有效、进程 PID 匹配 `saved.pid`，且当前位置与 `tiled_target_rect` 偏差在容差内（`<= 24 px`，说明用户未手动把目标窗拖走重排）；
   - 满足条件时调用 `SetWindowPlacement` 精确还原 `original_placement`（包括恢复原本的最大化状态）；若用户已手动移动/缩放过目标窗，则尊重用户意图不强行还原；
   - `appkiln-studio` 正常退出时先执行还原再结束伴生协调器；若目标窗在伴生期间已关闭，自动丢弃快照无副作用。

---

### 5.5 新增配置项与 IPC / Tauri 接口摘要

#### `Settings` 增量字段（全部带 `#[serde(default)]`，100% 兼容 v0.1 `settings.json`）
| 字段（JSON `camelCase`） | 类型 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `themeMode` | `"wallpaper_dynamic" \| "warm_clay"` | `"wallpaper_dynamic"` | 壁纸动态取色玻璃 vs 经典暖陶主题 |
| `pillEnabled` | `bool` | `true` | 是否显示顶部悬浮「软陶灵动胶囊」（v0.1 升级默认开启，托盘与设置可一键关闭恢复退出行为） |
| `pillAutoHide` | `bool` | `false` | 胶囊是否自动收缩为顶边极细光条 |
| `pillHotkey` | `string` | `"Alt+Shift+K"` | 展开/收起灵动胶囊全局快捷键 |
| `autostartEnabled` | `bool` | `false` | 是否启用当前用户级开机自启（`HKCU\...\Run`） |
| `autoTileCompanion` | `bool` | `true` | 伴生 AI 窗空间不足时是否自动双窗临时并排 |

#### 新增 `appkilnd` JSON-RPC 与 `appkiln-studio` Tauri 命令（按里程碑落地）
- **M5**：`get_theme_tokens`、`refresh_wallpaper_theme`、`get_pill_summary`（聚合已装应用、运行状态、活跃引导任务与待处理黄灯审批，供展开玻璃岛单次拉取）、`set_autostart`（操作 `HKCU\...\Run`）及 Studio 窗口命令 `show_studio_window` / `toggle_pill_expanded`。
- **M6**：`list_widgets`、`enable_widget`、`disable_widget`、`update_widget_layout`、`set_widget_layer`、`set_widget_locked`、`open_widget_companion`。
- **M7**：扩展 `CompanionWindowState` 返回 `auto_tiled: bool`，并在 `CompanionWindowController` 中实现并排与安全还原状态机。

---

## 6. v0.2 三阶段演进里程碑（M5 – M7）

- **M5｜软陶灵动胶囊、系统托盘与壁纸动态玻璃（1–2 周）**
  - 实现 `crates/kiln-window` 壁纸采样与 WCAG AA 对比度钳制引擎 + Win11 Acrylic/Mica 与 Win10 降级材质封装；
  - 实现 `appkiln-studio` `/pill` 同窗变形灵动胶囊 + 展开玻璃岛（Omni 搜索/粘贴直导、秒启应用网格、运行中与黄灯审批直达、精选配方入口）、全局快捷键 `Alt+Shift+K`、全屏自动隐藏、可选顶边吸顶收缩、系统托盘与双态生命周期、`HKCU` 可选开机自启（含 NSIS 卸载清理）；
  - 完整 Studio 界面同步接入动态玻璃主题与 M5 设置项（中英双语键对齐）。
- **M6｜AI 可塑桌面小组件与共享轻量宿主（2 周）**
  - 扩展 `kiln.manifest.json` 可选 `widget` 字段与 `registry.db` `widgets` 表，新增 2 个内置空白小组件模板（`blank-widget-notes`、`blank-widget-pomodoro`）；
  - 实现 `appkiln-runner --mode widget-host` 单进程共享 WebView2 多小组件宿主（保留按 Origin 渲染进程隔离）、桌面底层（兼容 Win11 24H2 `Win+D` 重排 + 点击直输保持 `HWND_BOTTOM`）+ 单组件置顶切换、悬停毛玻璃顶栏（拖拽/缩放/锁定/`Alt+K` AI 改造）、与独立窗口严格互斥切换、后端型（Node/Python）小组件 Job Object 托管与回收、与 `Kiln Companion` 改造联动及卸载时按 Origin 精准零残留清理；
  - 实机内存与稳定性验收（`widget-host` 进程树专用工作集：1–2 个静态小组件 `≤ 90 MB`、4–5 个静态小组件 `≤ 160 MB`；验证 `Win+D` 可见性、便签键盘输入、后端小组件关闭零孤儿进程）。
- **M7｜智能双窗临时并排伴生与动效打磨（1 周）**
  - 实现 `Auto-Tile Pair` 双窗并排几何算法与 `WINDOWPLACEMENT` 安全还原状态机（覆盖多屏、125%/150% 高分屏、用户手动拖动不覆写与异常退出保护）；
  - 统一胶囊展开、小组件悬停栏、玻璃岛切换的流畅微动效与 `prefers-reduced-motion` 无障碍支持；
  - 完成 v0.2 全仓回归测试与真实 Windows 11 NSIS 安装包端到端验收。

---

## 7. 明确留给实现阶段自主决定的细节（Left to the Builder）

- 壁纸主色聚类的具体算法实现（如中位切分 Median Cut vs 轻量 K-Means）与采样分辨率微调；
- 弹簧动效的具体贝塞尔曲线 / 时长参数与玻璃模糊透明度细微数值；
- Tauri v2 全局快捷键插件（`tauri-plugin-global-shortcut`）与 Win32 原生 `RegisterHotKey` 的具体选用；
- `widget-host` 清理单 Origin 存储时采用 WebView2 `ICoreWebView2Profile2` API 或受控隔离清理页的具体组合实现（以实测可验证 100% 清除 `localStorage`/`IndexedDB` 且不伤及其他 Origin 为准）；
- M5/M6/M7 各自详细计划书中的任务拆分粒度与单测/集成测试命名。

---

## 8. Builder Check 审阅闭环记录（Decisions & Designer's Calls）

本设计文档已通过独立实现者视角的歧义检查（Builder Check），所有关键边界均已落定：

### 用户明确拍板的产品决策
1. **桌面小组件支持范围**：全量 `kind: "web"` 应用（含纯前端/`static_dist` 及需要 Node/Python 后端服务的 Web 应用）均可开启桌面小组件模式；后端型小组件由 `appkilnd` 复用 Job Object 后台托管并在 UI 标注「含后台服务」，隐藏/关闭即刻回收进程。
2. **小组件与独立窗口互斥**：同一 `app_id` 同一时间仅以「桌面小组件」或「独立窗口」之一运行，确保 `WindowHub` / `ManagedAppSupervisor` / `Kiln Companion` 单例映射与日志流唯一；二者 WebView2 浏览器存储相互独立（不跨 Profile 迁移），沙盒文件数据目录（`<sandbox>/data`）共享。
3. **进程安全隔离优先与实测内存口径**：`widget-host` 共享浏览器/GPU/网络进程的同时保留 Chromium 默认按 Origin 独立渲染进程隔离；M6 内存验收以 `widget-host` 进程树 **Private Working Set** 为准（1–2 个静态小组件 `≤ 90 MB`，4–5 个静态小组件 `≤ 160 MB`，不含 Studio 与用户启用的后端进程）。

### 设计者代决的工程细节（Designer's Calls — 请审阅核对）
1. **Win11 24H2 `Win+D` 保护与可编辑焦点**：采用非托管 `WS_EX_TOOLWINDOW`（不常驻 `WS_EX_NOACTIVATE`），严禁 `WorkerW` 父窗口劫持或跨进程 `GWLP_HWNDPARENT`；点击小组件正常获焦输入但 `WM_WINDOWPOSCHANGING` 锁在 `HWND_BOTTOM`，监听 `EVENT_SYSTEM_FOREGROUND` 在桌面壳层（`Progman`/`WorkerW`）升起时临时重排至桌面正上方以保证 `Win+D` 仍可见。
2. **关闭胶囊但有小组件时的托盘驻留**：若 `pillEnabled == false` 且存在活跃小组件，关闭 Studio `main` 窗口时销毁 WebView、仅留 ~5–10 MB 纯 Rust 托盘图标进程供管理与退出。
3. **`widget-host` 触发归属**：由 `appkiln-studio` 启动（含 `--minimized-to-pill`）或显式 widget RPC 触发 `appkilnd` 拉起；在 Studio 未运行时直接双击独立应用 `.lnk` 快捷方式不会附带拉起 `widget-host`。
4. **v0.1 升级默认值**：旧版 `settings.json` 升级至 v0.2 后 `pillEnabled` 默认开启（`true`），托盘菜单与设置页首屏提供一键关闭开关，关闭且无活跃小组件时即恢复 v0.1 闲时全退行为。
