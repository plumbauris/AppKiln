# AppKiln（软陶）主页全局 AI 助手（Studio Home AI Assistant）与 `pnpm` 幽灵依赖兼容设计

> 日期：2027-01-01
> 状态：已完成 Builder Check，待用户审批
> 关联分支：`feat/m5-pill-tray-dynamic-glass`

---

## 1. 意图与背景（Intent & Why）

当前 AppKiln 的 AI 能力存在一个明显的产品断层：

1. **装配期（`crates/kiln-agent/src/onboarding.rs`）**：仅提供后台无交互的 `SelfHealing` 自动修复循环（最多 5 轮）。一旦未配置 AI 密钥、修复轮次耗尽、遇到不兼容判定（`unsupported`）或长尾构建报错，界面只剩「重试装配」，用户无法让 AI 介入排查并交互式解决。
2. **伴生助手（`crates/kiln-agent/src/customizer.rs` + `apps/appkilnd/src/companion.rs`）**：具备完整的多轮对话、工具调用、安全审批卡和 Git 快照回滚能力，但**强绑定在单个已启动应用的独立磁吸窗口上**。应用尚未装配成功、处于草稿/未完成/停止状态，或用户想排查全局环境/运行时/镜像网络问题时，根本无法唤起它。
3. **典型真实故障（Flatnotes `ENOENT: prismjs/themes/prism.css`）**：上游使用 `npm` 扁平依赖的开源仓库（含 `package-lock.json`，如 `dullage/flatnotes`）在软陶使用 `pnpm` 严格隔离模式安装时，间接/幽灵依赖（如 `prismjs`）未提升到 `node_modules/` 顶层，导致 `vite build` / `postcss-import` 构建失败。

本设计一次性解决两件事：
- **Part A（根因修复）**：修复 `recipes/curated/flatnotes/kiln.manifest.json` 的工作目录，并为含 `package-lock.json` / `yarn.lock` 的仓库在执行 `pnpm` 时自动启用 `shamefully-hoist`，消除此类 `npm → pnpm` 幽灵依赖构建故障。
- **Part B（主页全局 AI 助手）**：在 Studio 主界面新增可折叠的「全能主页 AI 管家」（右侧常驻分栏 / 窄屏抽屉），复用现有 `LlmProvider`、`WorkspaceToolbox`、`ToolPolicyGate`、`ApprovalCard` 与 Git 快照机制，覆盖跨应用只读诊断、单应用沙盒排障修复与主页级运维动作（导入源码/配方、重试装配、启停应用、安装运行时、切换镜像/代理、卸载应用）。

---

## 2. 目标、非目标与反目标

### 目标（Goals）
- **主页随时可用**：Studio 顶栏提供常驻「AI 助手」按钮与快捷键（`Ctrl+J`），宽屏为右侧挤压式可折叠分栏，窄屏退化为右侧浮层抽屉，默认收起不打扰主页极简布局。
- **故障一键交接**：在 `OnboardingDrawer`（`failed` / `cancelled` / `unsupported` 状态）及 `AppCard`（失败/未完成/暂不支持卡片主按钮或所有卡片的 `...` 菜单）提供「AI 排查修复」入口，点击后自动展开侧栏、绑定该应用为聚焦上下文并注入最新脱敏错误与日志摘要。
- **全能主页管家 + 严格分域审批**：
  - 全局只读诊断与单应用沙盒只读检查自动放行（Green）。
  - 主页级写操作（导入、重试装配、启停、重建静态产物、安装运行时、调整镜像/代理）与单应用沙盒修改/命令均走现有 `ApprovalCard` 审批；**Red 级危险命令继续保持硬拒绝（`PolicyDecision::Deny`，绝不降级为审批弹窗）**；高危操作（`uninstall_app`、改写非免审 `start` 启动命令、以及高危 Yellow 命令如 `script_or_shell` / `path_escape` / `downloader` / `inline_code` / `network_bind` / `bulk_delete`）强制每次单独确认、禁止 `TrustSession` 跳过。
- **零安全退化**：所有单应用沙盒读写/命令必须复用 `ToolPolicyGate` + `WorkspaceToolbox` + 写前数据备份 + Git 快照，严禁读取 `.env`/密钥文件，所有工具输出与流式回复经 `SecretRedactor` 脱敏。
- **Flatnotes 开箱装通**：即使未配置 AI 密钥，Flatnotes 配方与同类 `package-lock.json` 仓库也能通过 `pnpm` 提升策略直接构建通过。

### 非目标（Non-Goals）
- 不在本期引入 Phase 2 外部 CLI Agent 桥接（Claude Code / Codex / Antigravity 等，保持 `kiln-agent::backend::AgentBackend` 预留接口）。
- 不在本期实现跨守护进程重启的聊天记录 SQLite 持久化（会话状态驻留 `appkilnd` 内存，与现有 `CompanionSessionManager` 一致，支持前端「清空对话」）。
- 不取代单应用窗口旁的磁吸「伴生助手」（窗口截图圈选、DOM 元素拾取和热重载改造仍归 `Companion` 负责）。
- 不允许主页 AI 修改 AI API 密钥、DPAPI 密钥库、`KilnRoot` 路径或 Windows 开机自启注册表（`autostartEnabled`）。

### 反目标（Anti-Goals）
- 不把 `CompanionPanel.tsx`（1,689 行）与 `apps/appkilnd/src/companion.rs`（1,321 行）改造成充斥条件分支的双模式巨型组件。
- 不允许主页 AI 在目标应用正在执行装配任务（活跃 `OnboardingJob`）或正在卸载/运行伴生修改回合时并发写入同一沙盒目录。
- 不在 `DaemonHandler` 中引入 `Arc` 循环引用，不因活跃 AI 回合阻塞守护进程优雅退出，也不因空闲退出定时器中断正在运行的主页 AI 回合。

---

## 3. 工程与安全约束

- 目标平台：Windows 10 1903+ / Windows 11 x64（兼容家庭版，零管理员权限、无内核驱动）。
- 零新增第三方 crate 或 npm 依赖。
- 严格遵循 `apps/web-ui/src/i18n/locales/zh-CN.json` 与 `en.json` 键完全对齐与非空约束。
- 所有 JSON 读取保持剥离可选前导 UTF-8 BOM（`\u{feff}`）。
- 遵循高对比度模式（`forced-colors: active`）、减弱动效（`motion-safe:`）与 WCAG 键盘无障碍规范。

---

## 4. 方案对比与选型（Approaches）

| 方案 | 核心做法 | 取舍 | 结论 |
|------|---------|------|------|
| **方案 1：独立主页编排器 + 分域复用沙盒工具箱** | 在 `kiln-agent` 新增 `StudioAssistantOrchestrator` + `StudioHostActions` trait，在 `appkilnd` 新增 `StudioAssistantManager`，按需针对指定 `app_id` 动态构建 `ToolPolicyGate` + `WorkspaceToolbox` + Git 快照钩子；前端新增独立 `StudioAssistantPanel` 右侧可折叠分栏。 | 与单窗口 `Companion` 彻底解耦，同时 100% 复用底层模型、安全策略、审批卡与快照能力，便于未来接 `AgentBackend`；需新增一套独立的会话管理器与 5 个 RPC。 | **已选定** |
| 方案 2：泛化 `Companion` 为可选 `app_id` 双模式 | 修改 `companion.rs`、`customizer.rs` 与 `CompanionPanel.tsx` 使其同时服务单窗口伴生和主页管家。 | 表面少少量样板代码，但 `Companion` 强耦合磁吸窗口、HWND 截屏、DOM 拾取和关闭自动重建，强揉双模式会导致分支膨胀与高回归风险。 | 放弃 |
| 方案 3：只读诊断 + 前端预置建议卡片 | 主页 AI 仅输出分析与预定义操作按钮，不直接调用工具修改沙盒。 | 实现最轻，但无法真正闭环修复 Flatnotes 这类需要查源码、改配置、跑命令验证的长尾安装报错。 | 放弃 |

---

## 5. Part A：Flatnotes 配方与 `pnpm` 幽灵依赖兼容修复

### 5.1 根因
- `dullage/flatnotes` 在仓库根目录放置 `package.json`、`package-lock.json` 与 `vite.config.js`（官方 `Dockerfile` 在根路径执行 `npm ci && npm run build`），但当前 `recipes/curated/flatnotes/kiln.manifest.json` 将 `pnpm install` / `pnpm build` 的 `cwd` 误配为 `"client"`。
- Flatnotes 的 `ToastViewer.vue` 直接 `@import "prismjs/themes/prism.css"`，`prismjs` 属于 `@toast-ui/editor-plugin-code-syntax-highlight` 的间接依赖。`pnpm` 默认严格隔离 `node_modules`，不提升幽灵依赖，导致构建报 `ENOENT`。

### 5.2 修复设计
1. **修正 Flatnotes 配方**（`recipes/curated/flatnotes/kiln.manifest.json`）：
   - 将两个 `pnpm` setup 步骤的 `"cwd"` 从 `"client"` 改为 `"."`（省略或显式 `"."`），保持 `pnpm install` 与 `pnpm build` 为 Green 命令并继续享受 Disk Saver 硬链接去重。
2. **通用 `pnpm` 幽灵依赖提升策略**（`crates/kiln-agent/src/onboarding.rs` 及 `crates/kiln-agent/src/tools.rs`）：
   - 抽取共用辅助函数 `inject_pnpm_compat_env(cwd: &Path, workspace_dir: &Path, cmd: &str, env: &mut HashMap<String, String>)`（同时在 `onboarding.rs` 的 setup 执行与 `WorkspaceToolbox::run_command` 中调用）。
   - 当执行命令 stem 为 `"pnpm"` 且 `env` 中未显式设置 `pnpm_config_shamefully_hoist` / `npm_config_shamefully_hoist` / `pnpm_config_node_linker` 时：
     - 向上检查 `cwd` 至 `workspace_dir`（含两者）是否存在 `package-lock.json` 或 `yarn.lock`；
     - 且对应目录的 `.npmrc`（若存在）未显式配置 `shamefully-hoist` 或 `node-linker`；
     - 若满足，则注入 `pnpm_config_shamefully_hoist=true` 与 `npm_config_shamefully_hoist=true`。
   - **关键细节**：即便沙盒因之前的失败安装已经生成了 `pnpm-lock.yaml`（如用户已导入的 `65bf2ae7`），只要 `package-lock.json` 或 `yarn.lock` 仍存在，该条件依然成立，点击「重试装配」即可直接修复提升并构建通过。
3. **回归测试**：
   - 在 `crates/kiln-agent/tests/curated_recipes.rs` 断言 `flatnotes` 的 setup 步骤运行在仓库根目录（`cwd` 为 `None` 或 `"."`）。
   - 在 `crates/kiln-agent` 单元测试验证 `inject_pnpm_compat_env` 在有 `package-lock.json`（含已有 `pnpm-lock.yaml`）、纯 `pnpm-lock.yaml`、以及 `.npmrc` 显式配置 `shamefully-hoist=false` / `node-linker=isolated` 四种场景下的行为。

---

## 6. Part B：主页全局 AI 助手架构设计

### 6.1 后端分层与模块划分

```text
StudioDashboard / StudioAssistantPanel (React)
        │  Tauri commands (apps/appkiln-studio/src/commands.rs)
        ▼
DaemonHandler (apps/appkilnd/src/daemon.rs)
        ├── StudioAssistantManager (apps/appkilnd/src/studio_assistant.rs)
        │       ├── 持有单全局会话状态、消息流、工具轨迹、审批 channel、取消令牌
        │       └── 回合启动时传入临时 Arc<DaemonHandler> 实现 StudioHostActions（无 Arc 循环引用）
        └── StudioAssistantOrchestrator (crates/kiln-agent/src/studio_assistant.rs)
                ├── Layer 1：主页全局工具（通过 StudioHostActions trait 回调 daemon）
                └── Layer 2：按 app_id 按需实例化的 ToolPolicyGate + WorkspaceToolbox + SnapshotEngine
```

### 6.2 核心类型与会话状态（`crates/kiln-agent/src/studio_assistant.rs` & `apps/appkilnd/src/studio_assistant.rs`）

- **`StudioAssistantStatus`**：`idle | running | awaiting_approval | error`
- **`StudioAssistantMessage`**：
  - `id: String`、`role: "user" | "assistant"`、`text: String`、`focused_app_id: Option<String>`、`focused_app_name: Option<String>`、`timestamp_ms: u64`
- **`StudioToolActivityEntry`**：
  - `tool_name: String`、`target_app_id: Option<String>`、`summary: String`、`is_error: bool`、`timestamp_ms: u64`
- **`StudioApprovalRequest`**：复用 `kiln_agent::ApprovalRequest`，并新增一个明确字段：
  - `#[serde(default = "default_true")] pub allow_trust_session: bool`：默认 `true`（保持与现有 `ApprovalRequest` 序列化向前兼容）；对不可跨回合自动信任的高危动作（`uninstall_app`、`app_write_manifest` 变更非免审 `start` 启动命令、以及 `ToolPolicyGate` 中高危 Yellow `action_kind`：`script_or_shell` / `path_escape` / `downloader` / `inline_code` / `network_bind` / `bulk_delete`）固定设为 `false`。前端据此隐藏「本次会话信任」按钮，服务端同样强制拒绝把 `TrustSession` 写入禁止信任的作用域。
  - **Red 级命令语义保持不变**：`ToolPolicyGate` 中的 Red 命令始终返回 `PolicyDecision::Deny` 硬拒绝，永不生成审批卡。
- **`StudioAssistantSessionSnapshot`**：
  - `status: StudioAssistantStatus`
  - `focused_app_id: Option<String>`
  - `messages: Vec<StudioAssistantMessage>`（上限 `MAX_MESSAGES = 200`）
  - `streaming_text: String`
  - `tool_activities: Vec<StudioToolActivityEntry>`（上限 `MAX_TOOL_ACTIVITIES = 100`）
  - `pending_approval: Option<ApprovalRequest>`
  - `last_snapshots: Vec<StudioAppSnapshotRef>`（本回合涉及沙盒修改并成功提交 Git 快照的 `(app_id, SnapshotInfo)` 列表）
  - `state_mutation_seq: u64`（每当工具触发导入/重试/启停/安装运行时/修改设置/卸载/沙盒写入成功时递增，前端据此按需刷新应用库、运行时与设置，避免盲目轮询全量状态）
  - `last_started_job: Option<StudioStartedJobRef>`（若本回合触发了 `import_app` 或 `retry_app_onboarding`，携带 `{ app_id, job_id }`，方便前端卡片立即关联实时进度）
  - `error: Option<String>`
- **单回合配置默认值**：`max_agent_turns = 20`，`max_history_messages = 24`，`max_data_backup_bytes = 50 MiB`。

### 6.3 两层工具清单与权限审批矩阵

#### Layer 1：主页全局只读工具（Green，自动放行）
| 工具名 | 入参 | 返回内容（全部经 `SecretRedactor` 脱敏） |
|--------|------|----------------------------------------|
| `list_apps` | `{}` | 全部已注册 `AppRecord`、是否运行中、最新装配任务阶段（含失败原因摘要）与活跃 job_id。 |
| `get_app_diagnostics` | `{ app_id, log_lines?: 1..=120 }` | 该应用的 `AppRecord`、是否运行中、`kiln.manifest.json` 内容（若存在）、最新装配任务完整报错与脱敏日志尾段、运行日志脱敏尾段、以及若处于 `importing`/`unsupported` 时的 `scan_workspace` 报告。 |
| `get_environment_status` | `{}` | `DaemonStatus`、各便携运行时（`uv`/`node`/`pnpm`/`min_git`）安装状态与版本、当前镜像预设与系统代理开关、下载目录、各应用与公共缓存存储占用摘要（不包含任何 API 密钥或明文凭据）。 |
| `list_curated_recipes` | `{}` | 内置精选工坊配方列表（id、名称、分类、简介、依赖运行时）。 |

#### Layer 1：主页全局动作工具（需显式审批）
| 工具名 | 入参 | 审批策略 | 执行语义 |
|--------|------|----------|---------|
| `import_app` | `{ source_type: "git" \| "local_dir" \| "recipe", url?: string, path?: string, recipe_id?: string, name?: string }` | Yellow（`scope: "host:import"`） | 复用 `DaemonHandler::handle_import_source` 启动异步装配任务，立即返回 `{ app_id, job_id, status: "started" }` 并递增 `state_mutation_seq` 与记录 `last_started_job`（不阻塞等待装配结束；AI 告知用户进度已在主页跟踪，可随时查 `get_app_diagnostics`）。 |
| `retry_app_onboarding` | `{ app_id }` | Yellow（`scope: "host:onboarding"`） | 复用 `DaemonHandler::handle_retry_onboarding`，立即返回 `{ app_id, job_id }`。 |
| `launch_app` | `{ app_id }` | Yellow（`scope: "host:lifecycle"`） | 复用 `DaemonHandler::handle_launch_app`，返回启动结果与虚拟源站 URL。 |
| `stop_app` | `{ app_id }` | Yellow（`scope: "host:lifecycle"`） | 复用 `DaemonHandler::handle_stop_app`。 |
| `rebuild_app` | `{ app_id }` | Yellow（`scope: "host:lifecycle"`） | 复用 `DaemonHandler::handle_trigger_app_rebuild`，用于对已修改源码或清单的 `Installed` Web 应用重建静态产物（`manifest.build`），避免启动后仍加载旧 `dist`。 |
| `install_runtime` | `{ kind: "uv" \| "node" \| "pnpm" \| "min_git" }` | Yellow（`scope: "host:runtime"`） | 复用 `DaemonHandler::handle_ensure_runtime` 安装缺失便携运行时。 |
| `update_network_settings` | `{ mirror_preset?: "global" \| "china", inherit_system_proxy?: bool }` | Yellow（`scope: "host:settings"`） | 仅允许修改 `mirrorPreset` 与 `inheritSystemProxy`，复用 `DaemonHandler::handle_update_settings` 并广播同步；**禁止**触及 AI 配置、密钥、KilnRoot、开机自启。 |
| `uninstall_app` | `{ app_id }` | **高危单次确认（`allow_trust_session = false`，每次必须单独确认）** | 复用 `DaemonHandler::handle_uninstall_app` 执行零残留卸载（审批卡明确列出应用名、占用空间与不可逆影响）。 |

#### Layer 2：按需挂载的单应用沙盒工具（每 `app_id` 独立 `ToolPolicyGate` + `WorkspaceToolbox`）
| 工具名 | 入参 | 审批与安全规则 |
|--------|------|----------------|
| `app_list_files` | `{ app_id, path?, max_depth?, max_entries? }` | Green，复用 `WorkspaceToolbox::list_files`（自动跳过 `.git`/`.kiln`/符号链接）。 |
| `app_read_file` | `{ app_id, path, start_line?, end_line? }` | Green，复用 `WorkspaceToolbox::read_file`（禁止读取 `.env`/密钥文件，输出脱敏）。 |
| `app_search_files` | `{ app_id, query, path?, max_results? }` | Green，复用 `WorkspaceToolbox::search_files`。 |
| `app_write_file` | `{ app_id, path, content }` | Yellow（独立作用域 `sandbox:<app_id>:write`）+ 首次写前数据备份 + 回合结束自动 Git 快照。 |
| `app_patch_file` | `{ app_id, path, old_text, new_text }` | Yellow（独立作用域 `sandbox:<app_id>:write`）+ 首次写前数据备份 + 回合结束自动 Git 快照。 |
| `app_write_manifest` | `{ app_id, manifest }` | 普通字段变更走 `sandbox:<app_id>:write`；若 `manifest.start` 为 Red 命令则硬拒绝；若 `manifest.start` 为非免审 Yellow 命令且与当前 `.kiln/approved_start.json` 不一致，则**强制弹出 `allow_trust_session = false` 的专项启动命令确认卡**，用户批准后同步写入 `.kiln/approved_start.json`（彻底消除 `Draft`/`Installed` 应用改完 `start` 后被 `launch_app` 永久锁死的问题）；校验 `manifest.id == app_id` + 写前备份 + Git 快照。 |
| `app_run_command` | `{ app_id, cmd, args?, cwd?, timeout_sec? }` | 复用 `WorkspaceToolbox::run_command`：Green 命令自动放行；Red 命令硬拒绝；常规 Yellow 命令走独立作用域 `sandbox:<app_id>:exec`（绝不与 `:write` 共用信任）；高危 Yellow `action_kind`（`script_or_shell`、`path_escape`、`downloader`、`inline_code`、`network_bind`、`bulk_delete`）强制 `allow_trust_session = false` 单次确认。继承隔离环境、`pnpm` 幽灵依赖兼容 env 与脱敏输出。 |

#### 并发、生命周期与安全硬规则
1. **沙盒互斥与运行中保护**：执行 `app_write_file` / `app_patch_file` / `app_write_manifest` / `app_run_command` 前，后端必须检查目标 `app_id`：
   - 若 `app.state == AppState::Uninstalling`，直接返回工具错误拒绝执行；
   - 若该 `app_id` **正在运行**（`supervisor.is_running(app_id)`），返回清晰的工具错误，要求 AI 先调用 `stop_app` 停止进程再修改（规避 Windows 文件锁冲突，同时把“热改运行中 UI”清晰留给单窗口 `Companion`）；
   - 若该 `app_id` 有未结束的 `OnboardingJob`，或有正在运行的 `Companion` 回合，直接返回清晰的工具错误（提示 AI 先等待或停止当前任务），绝不并发改写同一沙盒。
2. **审批作用域严格隔离**：
   - `TrustSession` 按 `scope_key` 存储在当前 `StudioAssistantManager` 会话中：文件写入（`sandbox:<app_id>:write`）与命令执行（`sandbox:<app_id>:exec`）彻底分离；信任 `sandbox:65bf2ae7:write` 仅放行 `65bf2ae7` 的常规文件写入，**绝不会**自动放行任何命令执行、其他应用沙盒、`host:*` 全局动作，或任何 `allow_trust_session == false` 的高危操作（`uninstall_app`、非免审 `start` 变更、高危 Yellow 命令）。
   - 「清空对话（Reset）」时同步清空该会话的所有 `trusted_scopes`。
3. **失败应用与 `Unsupported` 应用的恢复闭环**：
   - 若目标应用在生成 `kiln.manifest.json` 前就失败了（如扫描失败或手动中断），`StudioHostActions` 在为其构建 `WorkspaceToolbox` 时构造一个最小占位 `KilnManifest`（`id = app_id`、`name = app.name`、空 `setup`/`userdata_paths`），使 AI 可以读源码、用 `app_write_manifest` 补全或修复清单，并调用 `retry_app_onboarding` 重新装配。
   - **同步放通 `OnboardingOrchestrator` 对 `<sandbox_dir>/kiln.manifest.json` 的显式覆盖**：在 `OnboardingOrchestrator::run_imported_inner` 中，若 `<sandbox_dir>/kiln.manifest.json` 已存在且经 `load_and_normalize_manifest` 校验有效（由用户审批通过 `app_write_manifest` 写入），则与 `workspace/kiln.manifest.json` 保持一致——允许跳过 `scan_workspace` 的 Tier 2+ 阻断器并按该清单进入装配验证；同时在系统提示词中明确要求 AI 遇到真正缺少工具链的项目（如纯 Rust/C++/Docker 强依赖项目，例如 `Seelen-UI`）时诚实解释原因与替代建议，不要伪造无效清单。
4. **`Installed` Web 应用修改后的静态产物重建**：
   - 当主页 AI 修改了 `Installed` Web 应用的源码或 `kiln.manifest.json`（且清单含 `build` 步骤）时，工具返回与系统提示词会提醒 AI 在 `launch_app` 之前调用 `rebuild_app` 重新构建静态产物，确保重新启动后加载最新内容而非陈旧 `dist`。
5. **回合结束自动快照**：
   - 本回合内每发生过文件写入的 `app_id`，若 `git` 可用且其沙盒仓库已初始化（或能自动 `ensure_repo`），在回合结束时自动通过 `SnapshotEngine` 提交一条标注来源为 Studio Assistant 的 Git 快照；若回合中途取消或失败但写入了部分文件，同样遵循 `customizer.rs` 的安全处理逻辑并在快照信息中反映。
6. **敏感信息脱敏与守护进程生命周期**：
   - 每次发送消息时从 `SecretStore` 与当前 BYOK 代理令牌构建最新 `SecretRedactor`，覆盖所有工具结果、流式文本与错误信息。
   - `DaemonHandler` 的空闲自动退出检查加入 `self.studio_assistant.has_active_turn()`；守护进程收到退出信号时先调用 `studio_assistant.cancel_and_wait(CLOSE_COMPANION_WAIT_TIMEOUT)` 优雅终止活跃回合。
   - `get_pill_summary` 的 `pending_approvals` 同步纳入主页 AI 助手的待审批项（`source: "studio_assistant"`），让灵动胶囊角标也能感知未处理的审批。

### 6.4 Named Pipe RPC 与 Tauri 命令契约

在 `apps/appkilnd/src/daemon.rs` 新增 5 个 JSON-RPC 方法，并在 `apps/appkiln-studio/src/commands.rs` 与 `apps/web-ui/src/lib/kilnApi.ts` 做一一透传：

1. `get_studio_assistant_session`：`{}` → `StudioAssistantSessionSnapshot`
2. `send_studio_assistant_message`：`{ prompt: string, focused_app_id?: string | null, attach_diagnostics?: boolean, ui_language?: string }` → `StudioAssistantSessionSnapshot`
   - 当 `focused_app_id` 非空且 `attach_diagnostics` 为 `true`（如用户点击「AI 排查修复」进入）时，后端自动在首条用户消息的上下文中附带该应用的最新装配错误与脱敏日志摘要（最多 80 行），无需前端手动拼大段日志进文本框。
   - 若当前没有可用的 AI 模型密钥，直接返回明确的错误码/提示，前端展示一键跳转「设置 → AI 模型」的引导卡片。
3. `respond_studio_assistant_approval`：`{ approval_id: string, decision: "allow_once" | "trust_session" | "deny" }` → `{ ok: true }`
4. `cancel_studio_assistant_turn`：`{}` → `StudioAssistantSessionSnapshot`
5. `reset_studio_assistant_session`：`{ focused_app_id?: string | null }` → `StudioAssistantSessionSnapshot`（若当前有活跃回合，先取消并等待结束后清空消息、工具轨迹、聚焦状态与信任作用域）。

### 6.5 前端交互与界面设计

1. **顶部栏入口（`apps/web-ui/src/App.tsx`）**：
   - 在已初始化且 `studioView === "home"` 时，顶栏右侧「设置」按钮左侧新增「AI 助手」按钮（`SparkIcon` + 文案 `AI 助手` / `AI Assistant`）。
   - 收起状态下，若后台仍有正在运行的回合则展示柔和脉冲点；若有待处理审批则展示琥珀色角标点。
   - 支持快捷键 `Ctrl+J` 随时展开/收起（不与输入框/录制态冲突）。
2. **可折叠右侧分栏组件（`apps/web-ui/src/components/StudioAssistantPanel.tsx`）**：
   - **宽屏（`>= 1024px`）**：在 `App.tsx` 的主内容 flex 行中作为右侧固定宽分栏（`w-[390px] xl:w-[420px] shrink-0 border-l`）与左侧 `StudioDashboard` 并排显示、各自独立滚动；切到「设置」视图时保留会话状态但自动隐藏分栏以免挤压设置页。
   - **窄屏（`< 1024px`）**：作为右侧滑出覆盖抽屉渲染（带半透明遮罩，点击遮罩或按 `Esc` 收起，集成 `stageOverlayStack` 避免与模态框/装配抽屉抢 `Esc`）。
   - **顶栏区**：
     - 标题「软陶主页助手」+ 状态徽标（思考中 / 等待确认 / 空闲）+ 「清空对话」按钮 + 「收起」按钮。
     - 紧凑 **AI 模型与推理档位快切条**（复用 `apps/web-ui/src/lib/aiCatalog.ts` 的 `normalizeAiConfigForUi` / `resolveActiveAiSelection` / `buildAiConfigUpdate`，与 `CompanionPanel` 行为完全一致；同步响应 `kiln://settings-updated`）。
     - **聚焦应用上下文条**：下拉选择「全部环境（全局）」或任意已导入应用；选中某个应用时显示简洁标签（应用名 + 当前状态徽标 + `×` 清除聚焦）。
   - **未配置 AI 密钥引导**：当 `!aiKeyConfigured` 时，在对话区顶部展示清晰提示卡与「前往配置 AI 模型」按钮（一键跳转到 `Settings → AI 模型`）。
   - **空态快捷建议（Quick Prompts）**：无历史消息时展示 3–4 个按当前真实状态动态生成的快捷问题按钮——例如存在失败应用时优先出现「排查 Flatnotes 装配失败原因」，否则显示「检查本机运行时与网络镜像」「帮我导入一个 GitHub 开源应用」「查看磁盘占用与可清理项」。
   - **消息与工具区**：
     - 用户/助手消息气泡（带聚焦应用标注）、可折叠的工具调用轨迹列表（显示工具名、目标应用与成功/失败状态）、流式输出区域。
     - 复用现有 `ApprovalCard` 组件（当 `approval.allow_trust_session === false` 时隐藏「本次会话信任」按钮，并在卡片高亮高危提示）。
     - 当 `state_mutation_seq` 递增时，自动通知 `StudioDashboard` 刷新应用列表、活跃装配任务、运行时与设置；若 `last_started_job` 更新且为本次新触发的任务，主页卡片立即显示「装配中」并提供「查看进度」。
   - **底部输入区**：自动增高多行输入框（`Enter` 发送、`Shift+Enter` 换行，严格遵循 IME `isComposing` 安全检查）、运行中切换为「停止」按钮。
3. **一键「AI 排查修复」联动入口**：
   - `OnboardingDrawer.tsx`：当 `phase` 为 `failed`、`cancelled` 或 `unsupported` 时，在底部操作栏「重试装配」旁增加「AI 排查修复」按钮。点击后关闭装配抽屉、展开右侧 `StudioAssistantPanel`、自动将聚焦应用设为该 `app_id`，若已配置 AI 密钥则立即发送带诊断上下文的排查指令；若未配置 AI 密钥则展开面板并提示先配置模型。
   - `AppCard.tsx`：
     - 处于 `failed` / `incomplete` / `unsupported` 状态的应用卡片，在主操作区增加紧凑的「AI 排查」入口（或在「重试装配」「查看进度」旁合理排布，避免按钮溢出），并在所有应用卡片的 `...` 更多菜单中添加「在主页 AI 中排查」。

---

## 7. 留给实施阶段决定的细节（Left to the Builder）

以下实现细节不在规格中写死，交由计划与实现阶段按仓库惯例落地：
- `StudioAssistantOrchestrator` 系统提示词的具体中英文措辞与 tool JSON schema 描述文本。
- `StudioAssistantPanel` 的轮询间隔策略（参考 `CompanionPanel`：活跃回合 `300ms`、空闲停止轮询或由用户动作触发刷新）。
- 从 `CompanionPanel` 抽取公共模型快切子组件 vs 复用 `aiCatalog.ts` 纯函数实现紧凑快切 UI。
- 单元测试与守护进程集成测试的具体 mock `LlmProvider` 用例拆分方式。
