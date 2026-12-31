# AppKiln（软陶）Studio 主页与设置中心重构设计文档

- **日期**: 2027-01-01
- **分支 / 工作树**: `feat/m5-pill-tray-dynamic-glass`
- **范围**: Studio 主窗口顶部标题栏、主页（极简单屏启动台）、独立全屏分栏设置中心、Fluent 柔光玻璃 + 暖陶视觉体系与双语 i18n 更新

---

## 1. 设计意图与背景（Why）

当前 Studio 主页（`apps/web-ui/src/pages/StudioDashboard.tsx`）仍停留在开发验证期的「工程面板」形态，存在四个核心产品体验短板：

1. **开发痕迹外露**：页面直接露出 `M1 本地沙盒工作台`、`M0 诊断、运行时、存储与偏好`、`M0 验证窗口`、守护进程 `PID / 端口` 与卡片上的原始 `应用 ID`。
2. **应用卡片视觉与操作杂乱**：未展示已自动提取的真实应用图标，却在每张卡片底部平铺 5～7 个并排按钮；草稿/未完成/运行中卡片高度参差不齐。
3. **信息架构倒置**：精选开源配方被藏在「导入源码」弹窗里；而 AI 模型、桌面灵动岛、壁纸动态色、下载目录、镜像代理、运行时与 Disk Saver 全部塞在主页底部一个折叠 `<details>` 面板里。
4. **代码高度耦合**：`StudioDashboard.tsx` 膨胀至 2,346 行，主页、所有设置表单与诊断区块混在同一组件内。

本次重构目标是把 Studio 主窗口升级为**真实完整、视觉克制、面向普通消费级用户的桌面产品主页**，并与 M5 的无框顶栏、顶部悬浮灵动 Dock 和壁纸动态柔光玻璃体系保持浑然一体的视觉与交互语言。

---

## 2. 目标、非目标与反目标

### 目标（Goals）
- **极简常驻无框顶栏**：保留全宽可拖拽无框顶栏（`z-50`），精简为左侧品牌标识 + 右侧「设置」入口（未配置 AI 密钥时显示轻量提示点）+ `— □ ×` 窗口控制；进入设置中心时顶栏左侧切换为「← 返回主页」并显示设置标题，所有弹窗/抽屉依然严格限定在顶栏下方（`#kiln-stage-overlay`）。
- **单屏消费级启动台（Home）**：主页只聚焦三大核心板块：
  1. **首屏全能命令框（OmniCommandBar）**：输入关键词实时筛选「我的应用」与「精选工坊」；粘贴 GitHub URL、本地文件夹路径或 `.zip` 压缩包路径按回车即可一键直导装配；右侧提供「＋ 导入源码」入口打开完整多模式导入弹窗。
  2. **我的应用（AppCard 网格）**：每张卡片展示 48px 圆角真实提取图标（缺失时回退品牌首字母/KilnMark 占位，运行中叠加绿色呼吸状态点）、清晰名称、精简状态与占用元信息；底部仅外露 1～2 个最高频主操作，其余低频/危险操作（日志、密钥/BYOK、快捷方式管理、复制/查看应用 ID、彻底卸载）收进「⋯」溢出菜单；支持「全部 / 运行中 / 已安装 / 待完成」轻筛选胶囊与当前库空间总览。
  3. **精选工坊（CuratedGallery）**：常驻「我的应用」下方，带分类轻筛选胶囊（全部 / 效率工具 / 本地全栈 / AI 助手 / 桌面工具），卡片展示中英文名称、简介、开源协议、静态构建/BYOK 轻标签；已装应用标记「已在库中」并支持快捷定位/聚焦，未装应用点击「一键装配」直接启动沙盒装配并滑出右侧进度抽屉。
- **独立全屏分栏「设置中心」（SettingsView）**：点击顶栏「⚙ 设置」直接在顶栏下方切换到带左侧 5 分组导航的完整设置页：
  1. `常规与下载`（界面语言切换、默认应用下载目录、镜像源预设与系统代理继承）
  2. `AI 模型`（完整内嵌 AI 服务商选择、OpenAI 兼容快捷预设、Base URL / 模型名、DPAPI 加密 API Key 保存与配置状态徽标）
  3. `外观与灵动岛`（壁纸动态玻璃 / 暖陶默认双模式、壁纸取色刷新与色板预览、灵动胶囊开关/自动隐藏/全局快捷键预设与冲突告警、沙盒微边框开关与宽度、开机自启、伴生窗自动平铺）
  4. `运行时与存储`（Node / pnpm / uv / Git 便携运行时状态与一键安装、Disk Saver 存储分类占用与一键清理）
  5. `高级与诊断`（守护进程状态、PAC 代理地址、KilnRoot 根目录路径与一键复制、保留沙盒自检体验窗口入口并去 M0 标签）
- **Fluent 柔光玻璃 + 暖陶精致感**：在 `wallpaper_dynamic` 与 `warm_clay` 两套主题的浅/深色模式下，统一采用柔和渐变画布、克制的半透明高光描边、舒展留白、统一卡片高度与微动效（尊重 `prefers-reduced-motion` 与 `forced-colors`）。
- **深度跳转完整兼容**：系统托盘菜单与顶部灵动胶囊发出的 `open-settings` 直达设置中心「外观与灵动岛」分组，`open-recipes` 返回主页并平滑滚动至「精选工坊」，`open-import` 返回主页并打开导入弹窗；从装配抽屉的「配置 AI 模型」快捷按钮仍直接弹出 `AiSettingsModal` 叠在抽屉上方完成配置。

### 非目标（Non-Goals）
- 不修改 SQLite `apps` 表结构或新增后端聚合 RPC 协议。
- 不改动独立磁吸伴生窗（`/companion?app_id=...&standalone=true`）、顶部悬浮灵动 Dock（`/pill`）与首次引导向导（`OnboardingWizard`）的既有功能。
- 不在本次范围中引入第三方 UI 组件库或图标库（延续零外部 UI 依赖的 React + Tailwind CSS + 内置 SVG 图标架构）。

### 反目标（Anti-Goals）
- 禁止在主页任何显眼位置残留 `M0`、`M1`、原始 `PID`、原始 `:port` 或原始 `应用 ID: xxxxxxxx`。
- 禁止应用卡片底部再次出现 4 个以上平铺按钮，或卡片高度因缺少操作/元信息而出现大片空白塌陷。
- 禁止破坏 `zh-CN.json` 与 `en.json` 的严格键对齐，或破坏无框顶栏拖拽与下方 `#kiln-stage-overlay` 弹窗层级。

---

## 3. 工程约束

- 目标平台：Windows 10 1903+ / Windows 11 x64（Edge WebView2，支持深浅色与 `forced-colors`）。
- 严格遵循 `AGENTS.md`：中英文 i18n 键严格对齐；Conventional Commits 中文主题提交。
- 前端复用既有 Tauri IPC（`apps/web-ui/src/lib/kilnApi.ts`）与主题订阅（`apps/web-ui/src/lib/theme.ts`）。
- 无障碍标准：遵循 Modern Web Guidance（按钮原生语义、溢出菜单键盘与外部点击关闭、合理焦点管理与 `aria-pressed` / `aria-expanded` / `aria-current`）。

---

## 4. 实现方案对比（Approaches）

| 方案 | 描述 | 权衡与结论 |
|---|---|---|
| **方案 A（已选定）** | **模块化拆分 + 复用既有 RPC**：将 `StudioDashboard.tsx` 拆分为 `OmniCommandBar`、`AppCard`、`CuratedGallery`、`SettingsView` 与纯函数辅助模块 `lib/homeView.ts`；通过现有 `getPillSummary()` 获取真实应用图标 `icon_data_url`、后台活跃装配任务与待审批计数，后端零破坏性变更。 | 结构清晰、易单测、零后端协议风险；唯一权衡是精选配方「已在库中」通过配方中英文名与已装应用名做规范化匹配（覆盖全部官方配方与默认导入命名）。 |
| **方案 B** | 在 `StudioDashboard.tsx` 单文件内原位换皮。 | 单文件会超 2,800 行，主页与 5 分组设置中心强耦合，难以维护与测试；已舍弃。 |
| **方案 C** | 后端新增 `get_home_snapshot` 聚合接口并做 SQLite `recipe_id` 表迁移。 | 与 `get_pill_summary` + `list_apps` + `list_recipes` 高度重复，引入数据库与 RPC 变更成本，过度设计；已舍弃。 |

---

## 5. 详细交互与视觉规格

### 5.1 顶栏（`App.tsx`）
- **保留**：`data-tauri-drag-region` 拖拽、双击标题栏最大化/还原、`relative z-50` 常驻于 `#kiln-stage-overlay` 之上、右侧 Windows 窗口控制按钮（`—` / `□` / `×` 最小化至托盘）。
- **精简变化**：
  - 去掉原顶栏的「工作台 / 伴生助手」分段与「中文 / English」切换组，也去掉品牌下方占高度的副标题行，使顶栏更纤细利落（约 52px 高）。
  - **主页态**：左侧展示 `KilnMark`（28px）+ `AppKiln` + 轻淡 `· 软陶`；右侧放一个轻巧的「⚙ 设置」按钮（仅在 `kiln_root` 已初始化后查询 `listSecretKeys()`，当当前选中 AI 服务商尚未配置密钥时在图标右上角显示暖琥珀色提示点，点击在未配 AI 时可直接打开设置中心默认页或 `ai` 分组——设计决策：普通点击打开「常规与下载」，若点击带提示点状态仍从「常规与下载」进入但左侧 `AI 模型` 分组同步亮起琥珀提示点，避免误以为设置页丢了常规项）+ 细分隔线 + `— □ ×`。
  - **初始化前 / 异常态（`!status?.kiln_root`）**（架构补充决策）：在 `OnboardingWizard` 首次引导或守护进程加载出错阶段，后端 `update_settings` / `list_secret_keys` / `runtime_status` 均尚未就绪，因此隐藏「⚙ 设置」按钮，并仅在此阶段临时在顶栏保留紧凑的 `中文 / English` 语言切换器，保证首次初始化前即可自由切换界面语言。
  - **设置态**：左侧切换为「← 返回主页」按钮 + 分隔线 + `设置中心` 标题；右侧保持 `— □ ×`（不再重复展示「⚙ 设置」按钮），并支持在无弹窗覆盖时按 `Esc` 返回主页。
  - **路由兼容**（架构补充决策）：`/pill` 与 `/companion?standalone=true` 路由保持 100% 原样；移除原 `App.tsx` 中仅靠已删除顶栏 Tab 才可达的内置非独立 `/companion` 选择器页面（非独立 `/companion` 路径统一归一化回 Studio 主页），同时将原选择器的「启动并 AI 改造」能力迁移到已停止应用卡片的「⋯」菜单中；主页与设置页切换由 `App.tsx` 的视图状态控制（切换至设置时将 `#kiln-main-content` 滚动回顶部）。

### 5.2 主页视图（`StudioDashboard.tsx` → `Home` 舞台）
主容器最大宽度 `max-w-6xl`，舒适边距（`px-6 py-7 sm:px-8`），从上到下依次为：

1. **轻量待处理提示条（条件显示，架构补充决策）**
   - 仅当 `getPillSummary()` 返回活跃装配任务（`active_jobs`）或待审批请求（`pending_approvals`，含 `source: "onboarding"` 与 `source: "companion"`）时，在命令框下方展示一条纤细的柔光状态条，按「待审批优先、活跃装配其次」渲染可点击快捷胶囊（最多展示 3 项 + 其余计数）：
     - `source === "onboarding"`（且存在 `job_id`）或活跃装配任务：点击直接打开对应 `OnboardingDrawer(job_id, app_id)`；
     - `source === "companion"`（`job_id === null`）：点击调用 `openCompanionWindow(app_id)` 聚焦独立磁吸伴生窗处理审批，确保零无效点击。
2. **首屏全能命令框（`OmniCommandBar.tsx`）**
   - 居中偏宽（满容器宽，柔光玻璃胶囊框 `.kiln-omni-shell`），左侧搜索/链接自适应图标，输入框占位符：「搜索应用，或粘贴 GitHub 链接 / 本地文件夹 / ZIP 回车直导…」。
   - **实时分类**：复用 `classifyOmniInput(query)`：
     - 普通关键词：实时过滤下方「我的应用」与「精选工坊」；右侧出现清空 `×` 按钮。
     - Git URL / 本地路径 / `.zip` 路径：输入框边框轻亮为主色，右侧即时出现主色「直导装配」按钮（支持回车提交；`.zip` 路径自动校验并调用 `importSource({ sourceType: "zip", path })`，本地目录调用 `local_dir`，Git URL 调用 `git`）；若校验失败，在命令框下方预留槽内联显示清晰报错。
     - 远程导入提交中时，在框内显示耗时与加载态，成功后清空输入并立即打开右侧 `OnboardingDrawer`。
   - **右侧副按钮**：紧邻命令框右侧放「＋ 导入源码」按钮，点击打开 `ImportModal`（用于手动选择本地路径/ZIP/空白模板/自定义应用名）。
3. **我的应用（App Library + `AppCard.tsx`）**
   - **区块标题行**：左侧「我的应用」+ 数量徽标；中间为状态筛选胶囊组（架构补充决策：与顶部灵动胶囊口径严格统一为 **`全部` / `运行中` / `已就绪` / `待完成`**）：
     - `all`（全部）：所有应用；
     - `running`（运行中）：`runningSet.has(app.id)`（有运行中应用时带绿点与计数）；
     - `ready`（已就绪）：`state === "draft" || state === "installed"`（所有可一键启动的应用，卡片元信息里仍清晰区分「草稿」与「已安装 v1」）；
     - `pending`（待完成）：`state === "importing" || state === "uninstalling"`（正在装配、装配未完成/失败/取消或卸载中的条目）。
     右侧为轻量的空间总览徽标（点击可直接跳转到「设置 → 运行时与存储」清理空间）+ 静默刷新小图标按钮。
   - **卡片网格**：`grid gap-4 sm:grid-cols-2 lg:grid-cols-3`（默认窗口约 1100px 宽时排 2～3 列，最大化时自适应 3 列且等高对齐）。
   - **每张 `AppCard` 结构（统一高度与留白）**：
     - **顶行**：
       - 左：48×48px 圆角图标容器（`.kiln-app-icon-frame`），优先渲染 `iconDataUrl`（来自 `getPillSummary` 的真实提取 `.ico`/`.png`）；无图标时展示柔和主色底的精美首字母/类别图标；运行中时在右下角叠一颗带白边的绿色呼吸状态点。
       - 中：加粗应用名（单行截断带 `title`）+ 精简元信息行（如 `Web 应用 · 已安装 v1 · 1.23 GB`，或 `原生桌面 · 运行中 · 31 MB`，或 `装配未完成 · 148 MB`）。不展示原始 App ID 与本地代理 URL。
       - 右：简洁的「⋯」更多操作按钮（点击弹出浮层菜单，支持点击外部/`Esc` 关闭、同一时刻仅展开一个菜单，并支持上下贴边防裁切）：
         - 菜单项视状态动态呈现：
           - 已就绪且未运行（`draft | installed`）：「启动并 AI 改造」（一键拉起应用并唤起磁吸伴生窗，承接原伴生选择器功能）
           - 已安装：「管理快捷方式」；草稿态：「固化安装到桌面」（若主栏未展示）
           - 通用：「查看日志」「密钥 / BYOK」
           - 信息只读项：点击可复制 `应用 ID`（如 `ID: 65a9f510`，满足排障需求而不污染主卡片）
           - 分隔线 + 危险操作：「彻底卸载（零残留）」
     - **底行（仅 1～2 个高频主操作，视觉干净均衡）**：
       - **运行中**：主色「打开窗口 / 聚焦窗口」+ 柔光主色「AI 改造」（停止收进「⋯」或小图标按钮——为兼顾直觉与克制，运行中展示 `聚焦` + `AI 改造` 两个主按钮，右侧一个紧凑的 `■ 停止` 图标按钮带 `aria-label` 与 `title`，避免误点又一触即停）。
       - **已安装（未运行）**：主色「启动」（满宽或主操作）+ 次级轻按钮「快捷方式」（可选）——推荐：已安装未运行直接展示一个大气的「▶ 启动」主按钮，快捷方式放「⋯」菜单，卡片极度清爽；草稿态（未固化）展示「▶ 启动」+ 轻描边「固化安装」。
       - **装配中（活跃任务）**：主色「查看进度」（带旋转图标）。
       - **未完成 / 失败 / 已取消**：主色「重试装配」+（若有历史任务快照）次级「查看进度」。
       - **卸载中**：禁用态「正在卸载…」。
   - **空态与无搜索结果态**：
     - 空库态：柔和居中引导卡，提示粘贴 GitHub 链接或直接从下方「精选工坊」一键装配。
     - 筛选/搜索无匹配态：清晰提示并带一键「清除筛选」按钮。
4. **精选工坊（`CuratedGallery.tsx`）**
   - 紧接「我的应用」下方，用细分隔线区隔。
   - **标题行**：左侧「精选工坊」+ 一句话说明；右侧分类轻筛选胶囊（`全部` / `效率工具` / `本地全栈` / `AI 助手` / `桌面工具`）。
   - **配方卡片网格**：`grid gap-3.5 sm:grid-cols-2 lg:grid-cols-3`，卡片比「我的应用」更轻巧，区分“已拥有”和“可发现”：
     - 顶行：配方名称 + 类型轻标签（Web / 原生桌面）+ 开源协议（如 `MIT`）。
     - 中部：两行限高的一句话中文/英文介绍 + 精简能力标签（静态构建、支持 BYOK、需密钥等，最多显示 2～3 枚避免喧宾夺主）。
     - 底行（架构补充决策，避免重复建沙盒与无效点击）：
       - 若匹配到 `draft | installed` 就绪应用：显示柔绿「✓ 已在库中」按钮，点击时自动清空可能遮挡该卡片的搜索/状态筛选、平滑滚动定位到对应 `AppCard` 并短暂高亮边框（约 1.5s）；
       - 若匹配到正在运行装配任务的 `importing` 应用：显示「装配中…」，点击直接打开 `OnboardingDrawer`；
       - 若匹配到未完成的 `importing` 应用（无活跃任务）：显示「继续装配」，点击直接调用 `retryOnboarding(app.id)` 复用原沙盒重试；
       - 未匹配时显示「＋ 一键装配」按钮，点击直接调用 `importSource({ sourceType: "recipe", recipeId })` 触发装配并立刻滑出 `OnboardingDrawer`（提交中带加载防重复点击）。
   - **错误/加载态**：加载中显示轻量骨架/加载条；失败时提供「重试」按钮。

### 5.3 独立全屏分栏「设置中心」（`SettingsView.tsx`）
- 占据顶栏下方全部可用区域（`flex h-full min-h-0`），左侧固定宽度导航栏（`w-52 sm:w-56 shrink-0 border-r`），右侧独立滚动内容区（`.kiln-scroll flex-1 overflow-y-auto`，最大内容宽度 `max-w-3xl`）。
- **5 个清晰分组（`SettingsSection`）**：
  1. **`general`（常规与下载）**：
     - 界面语言（简体中文 / English 分段按钮，即时生效并写入守护进程）
     - 应用默认下载目录（路径输入 + 原生文件夹选择 + 保存 + 恢复默认）
     - 网络与镜像加速（国内加速 / 全球官方 / 自定义状态 + 继承系统代理开关）
  2. **`ai`（AI 模型）**：
     - 直接内嵌 AI 服务商单选卡（OpenAI 兼容 / Anthropic / Gemini）、OpenAI 兼容快捷预设（OpenAI / DeepSeek / OpenRouter / SiliconFlow / Ollama）、Base URL、模型名称、API Key 密文输入与显示切换、DPAPI 加密安全说明与保存状态；
     - 导航项在当前活跃服务商未配置密钥时显示暖琥珀色圆点，保存成功后即时同步取消提示点（包括顶栏「⚙ 设置」上的提示点）。
     - 原 `AiSettingsModal` 保留为弹窗组件，供 `OnboardingDrawer` 内触发「配置 AI 模型」时直接叠在抽屉上方完成配置而无需离开装配现场。
  3. **`appearance`（外观与灵动岛）**：
     - 主题模式（壁纸动态色 / 暖陶默认）+ 立即重新采样壁纸 + 色板与来源预览（桌面壁纸 / 系统强调色 / 暖陶默认）+ Win11/Win10 材质支持徽标
     - 顶部灵动胶囊开关、自动隐藏开关、全局唤起快捷键预设（`Alt+Shift+K` / `Ctrl+Shift+K` / `Alt+Space`）与冲突告警
     - 沙盒窗口微边框开关与 `1px / 2px` 宽度切换
     - 开机静默自启、伴生窗口自动左右平铺
  4. **`runtimes`（运行时与存储）**：
     - 4 项便携运行时卡片（uv / Node.js / pnpm / MinGit）状态、目标/已装版本、路径与一键安装
     - `DiskSaverPanel` 共享缓存/沙盒空间分类明细与一键清理
  5. **`advanced`（高级与诊断）**：
     - 守护进程状态摘要（运行态、PID、活跃连接、运行中应用数、空闲回收时长）
     - 本地虚拟域名网关地址与 PAC URL（一键复制）
     - KilnRoot 根目录路径（一键复制）
     - 沙盒窗口自检体验卡（去掉 `M0` 标识，重命名为「沙盒环境自检 / Sandbox Self-Check」，保留打开体验窗口能力供用户验证本地网关与隔离渲染）

### 5.4 视觉令牌与材质（`apps/web-ui/src/index.css`）
- 新增语义化视觉类，确保同时兼容 `wallpaper_dynamic` 和 `warm_clay`、浅色与深色模式：
  - `.kiln-surface-elevated`：Fluent 柔光卡片（微半透明底色 + `inset 0 1px 0` 顶部高光 + 克制的主题色边框融合 + 平滑 hover 抬升）。
  - `.kiln-omni-shell`：首屏全能命令框（柔和玻璃感 + 聚焦时主色光晕环）。
  - `.kiln-app-icon-frame`：48px 图标底座（微内阴影 + 柔和圆角 `rounded-2xl`，深浅色图标都能清晰衬托）。
  - `.kiln-menu-popover`：溢出菜单弹出层（高对比柔光背景 + 立体投影 + 细腻入场动效）。
- 所有动效包裹在 `@media (prefers-reduced-motion: no-preference)` 内；`@media (forced-colors: active)` 下回退为 `Canvas` / `CanvasText` / `Highlight` 纯边框。

---

## 6. 留给实施者的工程细节（Left to Builder）

- `apps/web-ui/src/lib/homeView.ts` 中纯函数的设计与单测覆盖：
  - `filterAppsByTabAndQuery(apps, runningSet, activeJobIds, filter, query)`
  - `filterRecipesByCategoryAndQuery(recipes, category, query)`
  - `findInstalledAppForRecipe(recipe, apps)`
  - `classifyHomeOmniAction(raw)`（复用 `classifyOmniInput` 并识别 `.zip` 压缩包路径）
  - `computeAppFilterCounts(apps, runningSet, activeJobIds)`
- 「⋯」溢出菜单在卡片靠近视口底部时的定位防裁切处理，以及点击外部 / `Esc` / 滚动时自动收起。
- 在 `apps/web-ui/src/__tests__/home_redesign.test.ts` 中补充完整的纯逻辑单测，并确保既有 `i18n_and_validation.test.ts` 与 `m5_pill_and_theme.test.ts` 的双语键对齐测试全量通过。
- 复用并保留 `StageOverlay`、`ImportModal`、`OnboardingDrawer`、`AppSecretsModal`、`AiSettingsModal`、`InstallAppModal`、`UninstallAppDialog`、`DiskSaverPanel` 的既有契约与测试。
