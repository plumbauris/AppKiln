# 多服务商 AI 模型目录与伴生快捷切换实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 AppKiln 的单服务商 AI 设置升级为向后兼容的多服务商与模型目录管理体系（独立 DPAPI 密钥槽、脱敏前缀提示、折叠自定义设置与重试策略、实时获取可用模型、单模型上下文/最大输出/文本与图片输入/推理等级映射表），并在伴生助手输入框上方提供实时同步的模型与推理档位快捷切换。

**Architecture:** 在 `kiln-core` 的 `Settings.ai` 中向后兼容扩展 `providers[]`、`activeProviderId`、`activeModelId`、`activeReasoningLevel`（并镜像同步旧版平铺字段），同时在 `SecretStore` 增加只读安全脱敏预览；在 `kiln-agent` 实现三协议重试策略、模型输出/推理/图片输入守卫与 `/models` 实时拉取；在 `appkilnd` 与 `appkiln-studio` 暴露 `list_secret_hints` / `delete_secret` / `fetch_provider_models` 及 BYOK 非破坏热更新守卫；在 `web-ui` 抽取纯逻辑模块 `aiCatalog.ts`，重构 `AiProviderForm.tsx`（由设置中心与 `AiSettingsModal` 共享）并接入 `CompanionPanel.tsx` 快捷切换条。

**Tech Stack:** Rust (`kiln-core`, `kiln-agent`, `appkilnd`, `appkiln-studio`, Tauri v2, `reqwest`, `serde`, Windows DPAPI) + React 19 / TypeScript / Tailwind CSS v4 / i18next / Vitest.

**Spec:** `docs/superpowers/specs/2027-01-01-ai-model-catalog-design.md`

---

## Global Constraints

- 所有 Git 提交（含子代理提交）必须严格遵循 **Conventional Commits + 中文主题** 格式（`<type>(<scope>): <中文简明描述>`），禁止英文提交主题。
- 严格保持 Windows 10 1903+ / Windows 11 x64（含家庭版）零管理员权限兼容，所有命令在工作树 `D:\projects\Antigravity\AppKiln\.worktrees\m5-pill-tray-dynamic-glass` 下使用 Windows PowerShell 5.1 语法（用 `;` 而非 `&&`）。
- 零新增前端第三方依赖（`apps/web-ui/package.json` 保持不变），零新增 Rust 外部 crate 依赖。
- 严格保持 `apps/web-ui/src/i18n/locales/zh-CN.json` 与 `en.json` 键完全对齐、无空值。
- 严禁向 WebView2 回显或向日志打印明文 API Key；`list_secret_hints` 仅返回安全脱敏前缀（长度 `<= 8` 返回 `"••••••••"`，长度 `> 8` 最多保留前 `min(7, len / 4)` 个可打印 ASCII 字符 + `"••••••••••••••••"`）。
- 内置服务商模板仅包含 `OpenAI`、`Anthropic`、`Google Gemini`、`DeepSeek`、`OpenRouter`、`SiliconFlow`、`Ollama`（不含「阿里云百炼 Plan」内置预设；第三方兼容端点一律通过「自定义服务商」添加）。
- 仅 `openai_compatible` 协议的本地回环地址（`localhost` / `127.0.0.1` / `[::1]`）允许免密钥；`anthropic` 与 `gemini` 始终要求已保存密钥。
- 读取外部或配置文件 JSON 时必须剥离可选前导 UTF-8 BOM（`\u{feff}`）。

## Review Focus

以下 5 类高风险边界必须在对应任务中用自动化测试钉死：
1. **旧版 `settings.json` 含自定义 `baseUrl` 或非默认 `model` 的无缝升级**：加载旧配置（含/不含 UTF-8 BOM）时不得丢失原有 `baseUrl`、`model` 或 `OPENAI_API_KEY` 绑定（Task 1 测试覆盖）。
2. **OpenAI 推理参数在官方端点与第三方兼容端点的协议差异**：官方 `api.openai.com` 启用推理参数时须省略 `temperature` 并使用 `max_completion_tokens`；第三方兼容端点启用推理参数时须省略 `temperature` 并保留 `max_tokens`；`off` 档且 `api_value` 为空时须省略 `reasoning_effort` 并保留 `temperature`（Task 2 测试覆盖）。
3. **伴生窗切换至 `Anthropic`/`Gemini` 时不破坏运行中的 OpenAI BYOK 沙盒应用**：`handle_update_settings` 更新 `settings.ai` 后，仅当新激活协议为 `OpenAiCompatible` 时热更新运行中 BYOK 上游；且 `delete_secret` 拒绝删除三大旧全局槽位与仍被引用的密钥名（Task 3 测试覆盖）。
4. **未保存新密钥直接拉取模型 + 合并保留已有自定义参数**：`fetch_provider_models` 支持 `api_key_override` 即时拉取而不落盘/不泄露；`mergeFetchedModels` 合并时保留已存在模型的 `contextWindow`/`maxOutputTokens`/`inputs`/`reasoningLevels`（Task 3 & Task 4 测试覆盖）。
5. **删除自定义服务商时的密钥安全生命周期**：仅在 `saveSettings` 持久化成功后才调用 `deleteSecret` 清理孤儿 `AI_PROVIDER_KEY_*`；若保存失败或关闭未保存，绝不提前删密钥（Task 5 实现与验证覆盖）。

---

## File Structure

| File | Responsibility |
|---|---|
| `crates/kiln-core/src/settings.rs` | 多服务商与模型目录类型（`AiRetryPolicy`、`AiModelInputs`、`AiReasoningLevelOption`、`AiModelEntry`、`AiProviderProfile`、`ResolvedAiTarget`）、扩展 `AiConfig`、向后兼容迁移与严格校验 |
| `crates/kiln-core/src/secrets.rs` | `mask_secret_preview` 纯函数与 `SecretStore::list_key_hints` 脱敏前缀读取 |
| `crates/kiln-core/src/lib.rs` | 导出新增 AI 配置类型与 `mask_secret_preview` |
| `crates/kiln-agent/src/provider/mod.rs` | `send_and_check_with_retry` 重试机制、`FetchedModelInfo` 与三协议 `fetch_provider_models`、基于 `ResolvedAiTarget` 构造 Provider |
| `crates/kiln-agent/src/provider/openai.rs` | `max_output_tokens` / `max_completion_tokens`、推理参数与 `temperature` 兼容、重试接入 |
| `crates/kiln-agent/src/provider/anthropic.rs` | `max_output_tokens`、Anthropic `thinking` budget 映射与 `temperature` 省略、重试接入 |
| `crates/kiln-agent/src/provider/gemini.rs` | `maxOutputTokens`、`thinkingConfig` 映射、重试接入 |
| `crates/kiln-agent/src/customizer.rs` | `inputs.image == false` 截图守卫 |
| `crates/kiln-agent/src/lib.rs` | 导出 `fetch_provider_models` 与 `FetchedModelInfo` |
| `apps/appkilnd/src/daemon.rs` | `list_secret_hints` / `delete_secret` / `fetch_provider_models` RPC、`update_settings` 平铺补丁兼容与 BYOK 保护、`handle_send_companion_message` 图片守卫 |
| `apps/appkilnd/src/app_runner.rs` | `build_byok_upstream_config` 读取 `resolved.secret_key_name` |
| `apps/appkiln-studio/src/commands.rs` & `main.rs` | 注册 `list_secret_hints`、`delete_secret`、`fetch_provider_models` Tauri 命令 |
| `apps/web-ui/src/lib/kilnApi.ts` | 新增 TypeScript 类型与 3 个 IPC 封装函数 |
| `apps/web-ui/src/lib/aiCatalog.ts` | 内置 7 模板、token 简写解析/格式化、模型合并/排序、本地回环判定、UI 状态归一化纯函数 |
| `apps/web-ui/src/lib/homeView.ts` | 升级 `hasConfiguredAiKey` 支持独立密钥槽与仅 `openai_compatible` 本地回环免密钥 |
| `apps/web-ui/src/i18n/locales/zh-CN.json` & `en.json` | 补齐模型目录、拉取面板、推理等级表与伴生窗快捷切换器双语词条 |
| `apps/web-ui/src/components/AiProviderForm.tsx` | 重构为完整多服务商与模型目录配置面板（由 `SettingsView` 与 `AiSettingsModal` 复用） |
| `apps/web-ui/src/components/AiSettingsModal.tsx` & `SettingsView.tsx` | 接入新版 `AiProviderForm`（传递 `secretHints` / 刷新回调） |
| `apps/web-ui/src/pages/CompanionPanel.tsx` | 输入框上方紧凑型模型 + 推理档位快捷切换器与 `inputs.image === false` 截图提示守卫 |

---

### Task 1: `kiln-core` 多服务商 AI 数据模型、向后兼容迁移与脱敏密钥前缀

**Files:**
- Modify: `crates/kiln-core/src/settings.rs`
- Modify: `crates/kiln-core/src/secrets.rs`
- Modify: `crates/kiln-core/src/lib.rs`

**Interfaces:**
- Consumes: existing `AiProviderKind`, `Settings::load_or_default`, `SecretStore::load_all`, `KilnCoreError::InvalidSetting`.
- Produces (exported from `kiln_core`):
  - `AiRetryPolicy` (`DefaultTransient`, `None`, `Aggressive`, `#[serde(rename_all = "snake_case")]`)
  - `AiModelInputs { pub text: bool, pub image: bool }`
  - `AiReasoningLevelOption { pub level: String, pub api_value: String }`
  - `AiModelEntry { pub id: String, pub display_name: String, pub context_window: Option<u64>, pub max_output_tokens: Option<u32>, pub inputs: AiModelInputs, pub reasoning_enabled: bool, pub reasoning_levels: Vec<AiReasoningLevelOption> }`
  - `AiProviderProfile { pub id: String, pub display_name: String, pub protocol: AiProviderKind, pub base_url: Option<String>, pub secret_key_name: String, pub retry_policy: AiRetryPolicy, pub template_id: Option<String>, pub models: Vec<AiModelEntry> }`
  - `ResolvedAiTarget { pub provider_id: String, pub protocol: AiProviderKind, pub base_url: Option<String>, pub secret_key_name: String, pub retry_policy: AiRetryPolicy, pub model_id: String, pub context_window: Option<u64>, pub max_output_tokens: Option<u32>, pub inputs: AiModelInputs, pub reasoning_enabled: bool, pub active_reasoning_level: Option<String>, pub resolved_reasoning_param: Option<String> }`
  - `AiConfig` methods: `pub fn default_builtin_providers() -> Vec<AiProviderProfile>`, `pub fn normalize_in_place(&mut self)`, `pub fn normalize_and_validate(&mut self) -> Result<(), KilnCoreError>`, `pub fn apply_legacy_flat_patch(&mut self, provider: Option<AiProviderKind>, model: Option<String>, base_url: Option<Option<String>>)`, `pub fn resolve_active(&self) -> ResolvedAiTarget`, `pub fn is_valid_provider_secret_key_for_delete(key: &str) -> bool`, `pub fn references_secret_key(&self, key: &str) -> bool`
  - `mask_secret_preview(value: &str) -> String` and `SecretStore::list_key_hints(path: &Path) -> Result<BTreeMap<String, String>, KilnCoreError>`

- [ ] **Step 1: 在 `settings.rs` 与 `secrets.rs` 中先编写失败单元测试**

在 `crates/kiln-core/src/settings.rs` 测试模块新增：
1. `legacy_settings_with_custom_base_url_and_model_upgrades_without_data_loss`：反序列化含/不含 UTF-8 BOM 的旧版 `settings.json`（`provider: "openai_compatible"`, `model: "deepseek-chat"`, `baseUrl: "https://api.deepseek.com/v1"`，无 `providers` 字段），断言 `load_or_default` 后 `providers.len() == 3`，`active_provider_id == "openai"`，`active_model_id == "deepseek-chat"`，`resolve_active().base_url.as_deref() == Some("https://api.deepseek.com/v1")`，`resolve_active().secret_key_name == "OPENAI_API_KEY"`，且平铺镜像字段 `ai.provider / ai.model / ai.base_url` 一致。
2. `ai_config_validation_rejects_invalid_slug_bounds_and_output_exceeding_context`：断言非法 `provider.id`（含空格或中文）、空 `models`、重复 `model.id`、`max_output_tokens > context_window`、越界 `context_window < 1024` 均返回 `Err(KilnCoreError::InvalidSetting(_))`。
3. `apply_legacy_flat_patch_updates_active_profile_and_mirrors_fields`：在多服务商配置下调用 `apply_legacy_flat_patch(Some(AiProviderKind::Anthropic), Some("claude-opus-4-1".into()), Some(None))`，断言切换到 `anthropic` 档案、插入该模型、且 `resolve_active()` 与平铺字段同步。
4. `resolve_active_maps_reasoning_param_and_omits_blank_off`：验证 `reasoning_enabled = true` 时 `medium -> Some("medium")`、`off`（`api_value = ""`）`-> None`、`reasoning_enabled = false -> None`。

在 `crates/kiln-core/src/secrets.rs` 测试模块新增：
5. `mask_secret_preview_never_leaks_short_keys_or_suffixes`：断言 `""` / `"short123"`（长度 8）返回 `"••••••••"`；`"sk-sp-H1234567890abcdef"` 返回 `"sk-sp-••••••••••••••••"`（只保留前 `min(7, len / 4)` 字符 + 16 个圆点，不含尾部 `abcdef`）。
6. `list_key_hints_returns_masked_previews_from_dpapi_store`：在临时目录写入两个 DPAPI 密钥，断言 `list_key_hints` 返回脱敏映射且不含任何明文尾串。

- [ ] **Step 2: 运行测试确认编译/断言失败**

Run: `cargo test -p kiln-core`
Expected: FAIL（新增类型与函数尚未定义）。

- [ ] **Step 3: 实现 `crates/kiln-core/src/settings.rs`、`secrets.rs` 与 `lib.rs` 导出**

- `default_builtin_providers()` 仅预置 3 个核心协议默认档案（`openai` / `anthropic` / `gemini`，各自绑定 `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` / `GEMINI_API_KEY` 与各自默认模型），不预置阿里云百炼 Plan。
- `Settings::load_or_default` 反序列化后调用 `settings.ai.normalize_in_place()`；`AiConfig::default()` 同样产出已归一化的 3 档案结构。
- `normalize_and_validate()` 严格校验 slug `[a-z0-9_-]{1,64}`、`secret_key_name` `[A-Za-z0-9_-]{1,96}`、模型 ID 去重非空（最长 160 字符）、`context_window` `1024..=100_000_000`、`max_output_tokens` `64..=2_000_000` 且若有 `context_window` 则 `max_output_tokens <= context_window`、激活项回退及平铺字段回写镜像。
- `is_valid_provider_secret_key_for_delete(key)` 仅当 `key.starts_with("AI_PROVIDER_KEY_")` 且所有字符为 `[A-Za-z0-9_-]` 时返回 `true`（禁止删 `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` / `GEMINI_API_KEY`）。
- `mask_secret_preview(value)` 对 trimmed 字节/字符长度 `<= 8` 返回 `"••••••••"`；`> 8` 仅取前 `min(7, chars.len() / 4)` 个可打印 ASCII 字符拼 `"••••••••••••••••"`。

- [ ] **Step 4: 运行测试验证全部通过**

Run: `cargo test -p kiln-core`
Expected: PASS（0 failed，0 warnings）。

- [ ] **Step 5: 提交**

```powershell
git add crates/kiln-core/src/settings.rs crates/kiln-core/src/secrets.rs crates/kiln-core/src/lib.rs
git commit -m "feat(core): 新增多服务商 AI 模型目录数据结构、向后兼容迁移与密钥脱敏提示"
```

---

### Task 2: `kiln-agent` 重试策略、单模型推理/输出/图片守卫与实时模型拉取

**Files:**
- Modify: `crates/kiln-agent/src/provider/mod.rs`
- Modify: `crates/kiln-agent/src/provider/openai.rs`
- Modify: `crates/kiln-agent/src/provider/anthropic.rs`
- Modify: `crates/kiln-agent/src/provider/gemini.rs`
- Modify: `crates/kiln-agent/src/customizer.rs`
- Modify: `crates/kiln-agent/src/lib.rs`

**Interfaces:**
- Consumes: `kiln_core::{AiConfig, AiProviderKind, AiRetryPolicy, ResolvedAiTarget}` from Task 1.
- Produces (exported from `kiln_agent` / `kiln_agent::provider`):
  - `pub struct FetchedModelInfo { pub id: String, pub display_name: String }`
  - `pub async fn fetch_provider_models(protocol: AiProviderKind, base_url: Option<&str>, api_key: String, inherit_system_proxy: bool) -> Result<Vec<FetchedModelInfo>, AgentError>`
  - `pub fn build_provider_for_target(target: &ResolvedAiTarget, api_key: String, inherit_system_proxy: bool) -> Result<Arc<dyn LlmProvider>, AgentError>` (and `build_provider_with_proxy` delegates to `config.resolve_active()`)
  - `send_and_check_with_retry` supporting `AiRetryPolicy::DefaultTransient` / `None` / `Aggressive`
  - `CustomizerOrchestrator::run_turn` rejecting `screenshot_png_base64.is_some()` when `!self.deps.settings.ai.resolve_active().inputs.image` with `AgentError::InvalidConfig(...)`

- [ ] **Step 1: 编写失败单元测试（含本地 Mock HTTP 服务测试）**

1. `provider/mod.rs` 测试：
   - `send_with_retry_retries_429_and_500_then_succeeds_under_default_transient`（本地 `TcpListener` 前两次返回 429/503，第三次 200；验证 `DefaultTransient` 成功、`None` 首次即失败）。
   - `send_with_retry_does_not_retry_400_client_error`（返回 400，断言仅请求 1 次）。
   - `send_with_retry_honors_cancellation_during_backoff`（返回 429 带 `Retry-After: 5`，立即取消 `CancellationToken`，断言快速返回 `AgentError::Cancelled`）。
   - `fetch_provider_models_parses_openai_anthropic_and_gemini_and_redacts_key`：用本地 `TcpListener` 分别模拟 OpenAI `{"data":[{"id":"z-model"},{"id":"a-model"}]}`, Anthropic `{"data":[{"id":"claude-sonnet-4-5","display_name":"Claude Sonnet 4.5"}]}`, Gemini `{"models":[{"name":"models/gemini-2.5-flash","displayName":"Gemini 2.5 Flash","supportedGenerationMethods":["generateContent"]},{"name":"models/embedding-001","supportedGenerationMethods":["embedContent"]}]}`，断言排序去重、剥离 `models/` 前缀、过滤不支持 `generateContent` 的 Gemini 模型；以及 Anthropic/Gemini 回环空密钥仍报错，仅 OpenAI 回环允许空密钥。
2. `provider/openai.rs` 测试：
   - `openai_reasoning_payload_official_vs_third_party_and_off`（覆盖 Review Focus #2）：
     - 官方 `https://api.openai.com/v1` + `reasoning_param = Some("high")` + `max_output_tokens = Some(16384)` + `req.temperature = Some(0.0)` → payload 含 `"reasoning_effort": "high"`、`"max_completion_tokens": 16384`，**不含** `"max_tokens"` 与 `"temperature"`；
     - 第三方 `https://api.deepseek.com/v1` + `reasoning_param = Some("medium")` + `max_output_tokens = Some(8192)` + `req.temperature = Some(0.0)` → payload 含 `"reasoning_effort": "medium"`、`"max_tokens": 8192`，**不含** `"max_completion_tokens"` 与 `"temperature"`；
     - `reasoning_param = None`（`off` 档留空）→ **不含** `"reasoning_effort"`，保留 `"temperature": 0.0` 与 `"max_tokens"`。
3. `provider/anthropic.rs` 测试：
   - `anthropic_thinking_maps_level_adjusts_max_tokens_and_omits_temperature`：验证 `"medium"` 映射为 `thinking: { type: "enabled", budget_tokens: 8192 }`、`max_tokens > 8192` 且不含 `temperature`；数字 `"4096"` 映射为 `budget_tokens: 4096`；`"off"` / `None` 不含 `thinking` 且保留 `temperature`。
4. `provider/gemini.rs` 测试：
   - `gemini_thinking_config_handles_level_budget_and_off`：验证 `"high"` → `thinkingConfig: { thinkingLevel: "HIGH" }`，`"2048"` → `{ thinkingBudget: 2048 }`，`"off"` → `{ thinkingBudget: 0 }`，`None` → 省略 `thinkingConfig`。
5. `customizer.rs` 测试：
   - `run_turn_rejects_screenshot_when_active_model_disables_image_input`：设置激活模型 `inputs.image = false`，携带合法 PNG base64 调用 `run_turn`，断言在发起任何 LLM 请求前返回 `AgentError::InvalidConfig` 且错误说明未启用图片输入。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p kiln-agent`
Expected: FAIL（新增结构体、方法与能力尚未实现）。

- [ ] **Step 3: 实现 `kiln-agent` 变更**

- `provider/mod.rs`：
  - 新增 `FetchedModelInfo` 与 `fetch_provider_models`（复用 `parse_base_url` + `build_http_client`，15s 超时，2 MiB 读取上限，`SecretRedactor` 脱敏错误，非回环/非 OpenAI 空密钥校验）。
  - 新增 `send_and_check_with_retry`（`DefaultTransient` 最多重试 2 次 `600ms/1800ms` 上限 `10s`；`Aggressive` 最多重试 4 次 `500ms/1000ms/2000ms/4000ms` 上限 `15s`；`None` 0 次重试；尊重 `Retry-After` 数字秒数与 `CancellationToken`）。
  - 新增 `build_provider_for_target` 并让 `build_provider_with_proxy` 委托给 `config.resolve_active()`。
- `openai.rs`、`anthropic.rs`、`gemini.rs`：增加 `new_from_target(target, api_key, inherit_system_proxy)`（保留旧 `new`/`new_with_proxy` 委托给默认 `ResolvedAiTarget` 避免破坏既有测试），在 `build_payload` 中落地 `max_output_tokens` 合并截断、推理参数与 `temperature` 规则，并将 `send_and_check` 替换为 `send_and_check_with_retry`。
- `customizer.rs`：在 `run_turn` 开头若 `req.screenshot_png_base64.is_some()` 且 `!self.deps.settings.ai.resolve_active().inputs.image`，返回明确 `AgentError::InvalidConfig`。

- [ ] **Step 4: 运行测试验证全部通过**

Run: `cargo test -p kiln-agent`
Expected: PASS（0 failed，0 warnings）。

- [ ] **Step 5: 提交**

```powershell
git add crates/kiln-agent/src/provider/mod.rs crates/kiln-agent/src/provider/openai.rs crates/kiln-agent/src/provider/anthropic.rs crates/kiln-agent/src/provider/gemini.rs crates/kiln-agent/src/customizer.rs crates/kiln-agent/src/lib.rs
git commit -m "feat(agent): 接入重试策略、单模型输出与推理参数、图片能力守卫及可用模型拉取"
```

---

### Task 3: `appkilnd` RPC 与 BYOK 保护 + `appkiln-studio` Tauri 命令

**Files:**
- Modify: `apps/appkilnd/src/daemon.rs`
- Modify: `apps/appkilnd/src/app_runner.rs`
- Modify: `apps/appkiln-studio/src/commands.rs`
- Modify: `apps/appkiln-studio/src/main.rs`
- Test: `apps/appkilnd/tests/m1_onboarding_rpc.rs` (或新增 `apps/appkilnd/tests/ai_catalog_rpc.rs`)

**Interfaces:**
- Consumes: `kiln_core::{AiConfig, SecretStore::list_key_hints, AiConfig::is_valid_provider_secret_key_for_delete, AiConfig::references_secret_key}`, `kiln_agent::{build_provider_for_target, fetch_provider_models, FetchedModelInfo}`.
- Produces:
  - Daemon JSON-RPC methods:
    - `list_secret_hints` → `{ "hints": { "<KEY>": "<masked>" } }`
    - `delete_secret` (`{ "key": String }`) → `{ "ok": true, "key": String }`
    - `fetch_provider_models` (`{ "protocol": AiProviderKind, "base_url"?: Option<String>, "secret_key_name"?: Option<String>, "api_key_override"?: Option<String> }`) → `{ "models": Vec<FetchedModelInfo> }`
  - Tauri commands registered in `appkiln-studio`:
    - `list_secret_hints() -> Result<BTreeMap<String, String>, String>`
    - `delete_secret(key: String) -> Result<Value, String>`
    - `fetch_provider_models(protocol: AiProviderKind, base_url: Option<String>, secret_key_name: Option<String>, api_key_override: Option<String>) -> Result<Vec<FetchedModelInfo>, String>`

- [ ] **Step 1: 编写失败集成测试 `apps/appkilnd/tests/ai_catalog_rpc.rs`**

覆盖以下场景（复用现有 daemon 测试 harness 模式）：
1. `list_secret_hints_returns_masked_hints_without_plaintext`：保存 `OPENAI_API_KEY` 与 `AI_PROVIDER_KEY_DEEPSEEK`，调用 `list_secret_hints`，断言返回脱敏前缀且不含原始密钥或尾串。
2. `delete_secret_enforces_allowlist_and_active_reference_guard`（覆盖 Review Focus #3）：
   - 删除 `OPENAI_API_KEY` → 返回 `invalid_params` 错误；
   - 删除仍被 `settings.ai.providers` 引用的 `AI_PROVIDER_KEY_DEEPSEEK` → 返回 `invalid_request` 错误；
   - 先 `update_settings` 移除 `deepseek` 服务商，再调用 `delete_secret("AI_PROVIDER_KEY_DEEPSEEK")` → 成功并从 `list_secret_keys` 消失。
3. `update_settings_supports_legacy_flat_patch_and_protects_running_byok_on_anthropic_switch`（覆盖 Review Focus #3）：
   - 传入旧版平铺补丁 `{ "ai": { "provider": "anthropic", "model": "claude-sonnet-4-5", "baseUrl": null } }`，断言 `providers` 与激活项同步更新；
   - 验证在存在 OpenAI 兼容 BYOK 租约时，将 `settings.ai` 切换到 `Anthropic` 不覆写正在运行中的 OpenAI BYOK 上游（不会令其返回 501）。
4. `fetch_provider_models_uses_override_key_or_saved_secret_against_mock_server`（覆盖 Review Focus #4）：
   - 启动本地 Mock HTTP 服务校验 `Authorization: Bearer sk-temp-override-key-999` 与 `GET /v1/models`，调用 `fetch_provider_models` 传入 `api_key_override`，断言返回模型列表且 `list_secret_keys` 未将该临时密钥落盘；再测试不传 override 时自动读取 DPAPI 密钥。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p appkilnd --test ai_catalog_rpc`
Expected: FAIL（RPC 方法尚未注册）。

- [ ] **Step 3: 实现 `daemon.rs`、`app_runner.rs`、`commands.rs` 与 `main.rs`**

- `apps/appkilnd/src/app_runner.rs`：`build_byok_upstream_config` 通过 `let resolved = settings.ai.resolve_active();` 读取 `resolved.secret_key_name`、`resolved.protocol`、`resolved.base_url`、`resolved.model_id`。
- `apps/appkilnd/src/daemon.rs`：
  - `build_optional_provider` 改为使用 `let resolved = settings.ai.resolve_active();` 读取 `resolved.secret_key_name` 并调用 `build_provider_for_target`。
  - `handle_update_settings`：若 `patch` 含 `"ai"`，检查 `patch["ai"]` 是否为仅含旧平铺字段的补丁（不含 `providers` / `activeProviderId` / `activeModelId`）；若是则调用 `apply_legacy_flat_patch`，随后调用 `next.ai.normalize_and_validate()`；调用 `sync_byok_upstreams` 前按设计裁定 #1 判断：仅当 `next.ai.resolve_active().protocol == AiProviderKind::OpenAiCompatible` 时才热更新运行中的 BYOK 上游。
  - `set_secret`：当 `key` 为三大旧密钥之一或等于当前激活的 `secret_key_name` 且当前激活协议为 `OpenAiCompatible` 时，调用 `sync_byok_upstreams`。
  - `handle_send_companion_message`：若 `screenshot_png_base64.is_some()` 且 `!settings.ai.resolve_active().inputs.image`，直接返回 `RpcError::invalid_request(...)`。
  - 新增 `list_secret_hints`、`delete_secret`（白名单 + 未被 `ctx.settings.ai.references_secret_key(key)` 引用检查）、`fetch_provider_models`（不持有全局 state mutex 发起网络请求，snapshot `root` 与 `inherit_system_proxy` 后释放锁再 `await fetch_provider_models`）。
- `apps/appkiln-studio/src/commands.rs` & `main.rs`：新增并注册 `list_secret_hints`、`delete_secret`、`fetch_provider_models`（参数名使用 snake_case/camelCase 与 Tauri v2 自动映射一致；严禁打印 `api_key_override`）。

- [ ] **Step 4: 运行测试并编译双端校验**

Run: `cargo test -p appkilnd --test ai_catalog_rpc; cargo test -p appkilnd --lib; cargo check --bin appkiln-studio`
Expected: PASS（0 failed，0 warnings）。

- [ ] **Step 5: 提交**

```powershell
git add apps/appkilnd/src/daemon.rs apps/appkilnd/src/app_runner.rs apps/appkilnd/tests/ai_catalog_rpc.rs apps/appkiln-studio/src/commands.rs apps/appkiln-studio/src/main.rs
git commit -m "feat(daemon): 新增模型拉取、密钥脱敏提示与安全清理 RPC 及 BYOK 切换保护"
```

---

### Task 4: `web-ui` 纯逻辑模块 `aiCatalog.ts`、API 封装、`homeView.ts` 与双语词条

**Files:**
- Modify: `apps/web-ui/src/lib/kilnApi.ts`
- Create: `apps/web-ui/src/lib/aiCatalog.ts`
- Modify: `apps/web-ui/src/lib/homeView.ts`
- Modify: `apps/web-ui/src/i18n/locales/zh-CN.json`
- Modify: `apps/web-ui/src/i18n/locales/en.json`
- Create: `apps/web-ui/src/__tests__/ai_catalog.test.ts`
- Modify: `apps/web-ui/src/__tests__/home_redesign.test.ts`

**Interfaces:**
- Consumes: Task 1 JSON schema (`camelCase`) & Task 3 Tauri commands (`list_secret_hints`, `delete_secret`, `fetch_provider_models`).
- Produces:
  - `kilnApi.ts`: `AiRetryPolicy`, `AiModelInputs`, `AiReasoningLevelOption`, `AiModelEntry`, `AiProviderProfile`, updated `AiConfig`, `FetchedModelInfo`, `listSecretHints(): Promise<Record<string, string>>`, `deleteSecret(key: string): Promise<void>`, `fetchProviderModels(params): Promise<FetchedModelInfo[]>`.
  - `aiCatalog.ts`:
    - `AI_PROVIDER_TEMPLATES`（7 个内置模板：OpenAI、Anthropic、Google Gemini、DeepSeek、OpenRouter、SiliconFlow、Ollama；**不含**阿里云百炼 Plan）
    - `DEFAULT_REASONING_LEVELS: readonly AiReasoningLevelOption[]`（`off`→`""`, `low`→`"low"`, `medium`→`"medium"`, `high`→`"high"`）
    - `parseTokenCount(raw: string): number | null` & `formatTokenCount(value: number | null | undefined): string`（`1K = 1024`, `1M = 1_000_000`）
    - `isOpenAiLoopbackUrl(protocol: AiProviderKind, baseUrl: string | null | undefined): boolean`
    - `normalizeAiConfigForUi(ai: AiConfig | undefined): AiConfig`
    - `resolveActiveAiSelection(ai: AiConfig | undefined): { provider: AiProviderProfile; model: AiModelEntry; reasoningLevel: string | null }`
    - `createProviderFromTemplate(templateId: string, existingIds: readonly string[]): AiProviderProfile`
    - `createCustomProvider(existingIds: readonly string[], displayName?: string): AiProviderProfile`
    - `restoreDefaultModelsForProvider(profile: AiProviderProfile): AiModelEntry[]`
    - `mergeFetchedModels(existing: readonly AiModelEntry[], selected: readonly FetchedModelInfo[]): AiModelEntry[]`
    - `reorderModels(models: readonly AiModelEntry[], fromIndex: number, toIndex: number): AiModelEntry[]`
    - `buildAiConfigUpdate(providers: readonly AiProviderProfile[], activeProviderId: string, activeModelId: string, activeReasoningLevel: string | null): AiConfig`
  - `homeView.ts`: updated `hasConfiguredAiKey(settings: Settings | null | undefined, configuredSecretKeys: readonly string[]): boolean`（支持独立 `secretKeyName` 且仅 `openai_compatible` 本地回环免密钥）。

- [ ] **Step 1: 编写失败单元测试 `ai_catalog.test.ts` 并扩展 `home_redesign.test.ts`**

在 `apps/web-ui/src/__tests__/ai_catalog.test.ts` 测试：
1. `parseTokenCount` & `formatTokenCount`：`"1M" -> 1_000_000 -> "1M"`，`"128K" -> 131_072 -> "128K"`，`"64k" -> 65_536 -> "64K"`，`"4096" -> 4096 -> "4K"`，非法字符串 `""` / `"-5"` / `"abc"` → `null`。
2. `AI_PROVIDER_TEMPLATES`：验证包含 7 个指定模板且**不包含** `qwen-tokens-plan` / 阿里云百炼；每个模板都有唯一 `id`、`secretKeyName` 与非空 `models`。
3. `mergeFetchedModels`（覆盖 Review Focus #4）：已有模型 `deepseek-reasoner` 自定义了 `contextWindow: 131072`, `inputs.image: false`, `reasoningEnabled: true`；导入包含 `deepseek-reasoner` + 新模型 `deepseek-v3` 后，原有自定义参数原样保留，新模型追加且不重复。
4. `reorderModels`：前移/后移/越界安全返回新数组且不修改原数组。
5. `isOpenAiLoopbackUrl` 与 `hasConfiguredAiKey`（同时更新 `home_redesign.test.ts`）：
   - 自定义服务商（`AI_PROVIDER_KEY_DEEPSEEK`）在 `configuredSecretKeys` 中时返回 `true`；
   - Ollama（`openai_compatible` + `http://127.0.0.1:11434/v1`）即使 `configuredSecretKeys = []` 也返回 `true`；
   - `anthropic` / `gemini` 即便指向 `http://127.0.0.1:8080` 且无密钥时仍返回 `false`（设计裁定 #3）。

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL（`aiCatalog.ts` 与新测试断言尚未实现）。

- [ ] **Step 3: 实现 `kilnApi.ts`、`aiCatalog.ts`、`homeView.ts` 与双语词条**

- 在 `zh-CN.json` 与 `en.json` 的 `aiSettings` 与 `companion` 命名空间下成对添加所有新词条（服务商管理、脱敏密钥状态、折叠自定义设置、重试策略、模型目录操作、拉取模型选择器、上下文/最大输出、输入类型文本/图片、推理等级开关与档位表、伴生窗模型与推理档位切换器及图片不支持提示），确保零空值与严格键对齐。

- [ ] **Step 4: 运行前端测试与类型检查确认全部通过**

Run: `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build`
Expected: PASS（含 `i18n_and_validation.test.ts`、`ai_catalog.test.ts`、`home_redesign.test.ts` 全部通过，`tsc --noEmit` 零错误）。

- [ ] **Step 5: 提交**

```powershell
git add apps/web-ui/src/lib/kilnApi.ts apps/web-ui/src/lib/aiCatalog.ts apps/web-ui/src/lib/homeView.ts apps/web-ui/src/i18n/locales/zh-CN.json apps/web-ui/src/i18n/locales/en.json apps/web-ui/src/__tests__/ai_catalog.test.ts apps/web-ui/src/__tests__/home_redesign.test.ts
git commit -m "feat(ui): 新增多服务商模型目录纯逻辑模块、API 封装与双语词条"
```

---

### Task 5: 重构 `AiProviderForm` 模型目录管理界面 + `CompanionPanel` 快捷切换器 + 全仓验证

**Files:**
- Modify: `apps/web-ui/src/components/Icons.tsx`（仅补充轻量内联 SVG，如拖拽手柄 `GripIcon`、上/下箭头或大脑/推理图标）
- Modify: `apps/web-ui/src/components/AiProviderForm.tsx`
- Modify: `apps/web-ui/src/components/AiSettingsModal.tsx`
- Modify: `apps/web-ui/src/components/SettingsView.tsx`
- Modify: `apps/web-ui/src/pages/CompanionPanel.tsx`
- Modify: `apps/web-ui/src/App.tsx`（若需传递/刷新 `secretHints` 或保持向后兼容）

**Interfaces:**
- Consumes: `aiCatalog.ts`、`kilnApi.ts` (`listSecretHints`, `deleteSecret`, `fetchProviderModels`, `saveByokSecret`, `saveSettings`)、`homeView.ts` (`hasConfiguredAiKey`)。
- Produces:
  - 升级后的 `AiProviderForm`：保持被 `SettingsView`（「AI 模型」分区）与 `AiSettingsModal` 无缝复用，内部按需读取 `listSecretHints()`（仅在桌面态且挂载/保存后），完整覆盖参考图中的：
    1. 服务商切换条（含密钥就绪点、当前使用标识、`+ 添加服务商` 模板与自定义服务商入口）；
    2. 当前服务商标题 + slug +「设为默认」/「删除」+ API 密钥脱敏输入（占位展示 `sk-sp-H••••••••••••••••`，下方绿色「使用已保存的 API key。」状态，本地回环显示免密钥提示，眼标仅作用于草稿）；
    3. 可折叠「自定义设置」：显示名称、API 地址、API 协议下拉、重试策略下拉（默认仅临时错误 / 关闭 / 积极重试）；
    4. 模型目录区：`恢复默认模型`、`获取可用模型`（支持用未保存草稿 Key 或已保存 Key 拉取，展示可搜索多选导入面板）、`+ 添加模型`；每行支持激活单选、拖拽手柄 `≡` + 键盘 `↑`/`↓` 重排、ID 与显示名编辑、展开详情（上下文窗口、最大输出 token 数、`文本` / `图片` 勾选框、`推理等级` `.kiln-switch` 开关 + 档位/API 参数值映射表 + `+ 添加档位`）与删除；
    5. 保存流程：防重锁 `savingRef` → 先保存草稿 API Keys → `saveSettings({ ai })` → **持久化成功后再调用 `deleteSecret` 清理已被移除的 `AI_PROVIDER_KEY_*` 孤儿槽位**（覆盖 Review Focus #5）→ 刷新 `secretKeys` 与 `secretHints`。
  - 升级后的 `CompanionPanel.tsx`：
    1. 挂载读取 `getSettings()` 并订阅 `kiln://settings-updated` 保持模型目录实时同步；
    2. 在底部输入框上方渲染紧凑单行快捷切换条：原生 `<select>`（按服务商 `<optgroup>` 分组选择模型）+ 条件显示的推理档位 `<select>`（仅在激活模型 `reasoningEnabled && reasoningLevels.length > 0` 时展示），切换即调 `saveSettings({ ai })`；
    3. 视觉能力守卫：当前激活模型 `inputs.image === false` 且存在待发截图时，展示温和提醒条与一键「移除截图」按钮，并禁止发送附带截图的消息。

- [ ] **Step 1: 补充所需轻量 SVG 图标到 `Icons.tsx`**

添加 `GripIcon`（拖拽 `≡` 手柄）与 `ChevronUpIcon`（如尚未存在，先检查 `Icons.tsx` 避免重复），均设 `aria-hidden="true"`。

- [ ] **Step 2: 重构 `AiProviderForm.tsx` 并更新 `AiSettingsModal.tsx` / `SettingsView.tsx`**

- 完整实现多服务商切换条、API 密钥脱敏提示、可折叠「自定义设置」、模型目录（拖拽 + 键盘上下移 + 展开单模型详情 + 推理等级映射表）与「获取可用模型」内联可搜索多选导入面板。
- 严格遵循 Fluent 柔光玻璃样式、浅/深色、`prefers-reduced-motion`（`motion-safe:animate-spin`）与 `forced-colors`（关键状态圆点加 `forcedColorAdjust: "none"`），所有按钮与输入符合可访问性标签规范。
- 保持 `AiSettingsModal.tsx` 仍作为 `<StageOverlay>` 轻量包装，弹窗宽度适当放宽（如 `max-w-3xl`）以容纳模型目录不拥挤，不遮挡无框顶栏。

- [ ] **Step 3: 升级 `CompanionPanel.tsx` 快捷切换条与图片输入守卫**

- 在底部 `<form>` 内、错误条与 `<textarea>` 上方放置紧凑单行工具条（窄窗 `380px` 宽下自动截断模型名不溢出、不破坏回车发送与 `Shift+Enter` 换行）。
- 切换模型或推理档位时通过同步 ref 防重并回显错误（若保存失败）。
- 若 `!activeModel.inputs.image` 且有 `attachedScreenshotBase64`，禁用提交并显示清晰 inline 提示 + 一键清除截图。

- [ ] **Step 4: 全仓测试与构建验证**

Run:
```powershell
pnpm --dir apps/web-ui test; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
pnpm --dir apps/web-ui build; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo test --workspace; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Stop-Process -Name 'appkiln-studio','appkilnd' -Force -ErrorAction SilentlyContinue
cargo build --bin appkilnd --bin appkiln-studio; exit $LASTEXITCODE
```
Expected: 全部 Vitest、TypeScript/Vite 构建、Rust 全工作区测试与 `appkilnd`/`appkiln-studio` 编译 0 错误 0 警告。

- [ ] **Step 5: 提交**

```powershell
git add apps/web-ui/src/components/Icons.tsx apps/web-ui/src/components/AiProviderForm.tsx apps/web-ui/src/components/AiSettingsModal.tsx apps/web-ui/src/components/SettingsView.tsx apps/web-ui/src/pages/CompanionPanel.tsx apps/web-ui/src/App.tsx
git commit -m "feat(studio): 实现多服务商 AI 模型目录配置界面与伴生窗模型快捷切换"
```
