# AppKiln 多服务商 AI 模型目录与推理参数管理设计文档

- **日期**：2027-01-01
- **分支 / 工作区**：`feat/m5-pill-tray-dynamic-glass`（`D:\projects\Antigravity\AppKiln\.worktrees\m5-pill-tray-dynamic-glass`）
- **状态**：已确认（Approved，方案 A：向后兼容内嵌档案模型 + 独立每服务商 DPAPI 密钥槽）

---

## 1. 背景与目标（Intent & Why）

当前 AppKiln 的 AI 设置（`Settings.ai` 与 `AiProviderForm.tsx`）仅支持单一全局配置（`provider` / `model` / `baseUrl`），且所有 OpenAI 兼容端点共享同一个 `OPENAI_API_KEY` 密钥槽。真实桌面用户通常会同时使用多个服务商（如阿里云百炼 Plan、DeepSeek、OpenRouter、本地 Ollama、Anthropic、Google Gemini），并在每个服务商下维护多个不同能力（上下文窗口、最大输出、是否支持图片输入、推理等级）的模型。

本次设计参考现代 AI 客户端的服务商与模型目录交互形态，在保持 AppKiln 零管理员权限、DPAPI 零明文回显与 Fluent 柔光玻璃美学的前提下，实现**从前端配置到 `kiln-agent` 实际请求与伴生窗快捷切换的完整闭环**：

### 核心目标（Goals）
1. **多服务商独立档案与独立密钥**：同时保存多个内置或自定义服务商（内置 `OpenAI`、`Anthropic`、`Google Gemini`、`DeepSeek`、`OpenRouter`、`SiliconFlow`、`Ollama`，以及其他任意第三方兼容端点通过「自定义服务商」添加），每个服务商拥有独立的 DPAPI 加密密钥槽，界面仅展示脱敏前缀提示（如 `sk-sp-H••••••` + 绿色“使用已保存的 API key”状态），绝不向前端回显明文。
2. **折叠式自定义设置与重试策略**：每个服务商提供可折叠的「自定义设置」区域，支持修改显示名称、API 地址、API 协议（`OpenAI Chat Completions` / `Anthropic Messages` / `Google Gemini`）和重试策略（`默认（仅临时错误）` / `关闭重试` / `积极重试`），并在底层 HTTP 请求真实生效。
3. **可展开的模型目录管理**：每个服务商下维护有序模型列表，支持：
   - **一键「获取可用模型」**：通过 `appkilnd` 实时请求上游模型列表接口，弹窗或内联勾选导入，合并保留已自定义参数；
   - **「恢复默认模型」**：一键还原内置模板的默认模型列表；
   - **增删与排序**：手动新增、删除、调整模型顺序（同时支持拖拽手柄与无障碍上下移动按钮）；
   - **展开配置单模型详情**：上下文窗口（支持 `128K` / `1M` 等简写与整数）、最大输出 token 数（如 `8K` / `64K` / `128K`）、输入类型（`文本` / `图片` 复选框）、推理等级开关与「档位 → API 参数值」映射表（支持 `off / low / medium / high` 及 `+ 添加档位`）。
4. **伴生窗快捷模型与推理档位切换**：在独立伴生窗（`CompanionPanel`）输入框上方提供紧凑型快捷切换条，可一键切换任意已配置服务商下的模型及当前推理档位；若所选模型未开启「图片」输入，伴生窗自动给出清晰提示并阻止附带截图发送。
5. **100% 向后兼容**：旧版 `settings.json`、`OnboardingWizard` 首次向导、BYOK 代理（`sync_byok_upstreams`）与所有既有测试零破坏升级。

### 非目标与反目标（Non-Goals & Anti-Goals）
- **非目标**：不做云端配置同步；不做模型计费统计面板；不做自定义 HTTP Header 编辑器；不修改 `OnboardingWizard` 为复杂多服务商表格（向导保持轻量三步体验，仅通过向后兼容写入默认档案）；本机官方 CLI 引擎桥接（如 Codex / Claude Code / Gemini CLI 等基于 `AgentBackend` 的子进程桥接）作为独立二期项目规划，不混入本期。
- **反目标**：
  - 绝不向 WebView2 返回明文 API Key（哪怕点击“显示密钥”也仅对本次新输入的草稿生效，已保存密钥仅展示安全脱敏前缀）；
  - 绝不因未识别的可选推理字段破坏不支持 `reasoning_effort` 的兼容端点（仅在模型启用推理且当前档位对应非空参数值时注入）；
  - 绝不在前端直连外部 LLM API（所有 `/models` 拉取必须经 `appkilnd` 统一走代理、校验 URL、防 SSRF 重定向与脱敏报错）；
  - 绝不引入第三方拖拽或 UI 图标库（零新增 `package.json` 依赖，保持 `zh-CN.json` / `en.json` 严格键对齐）。

---

## 2. 备选方案对比（Approaches）

| 维度 | 方案 A（已选定）：扩展 `Settings.ai` 内嵌档案 + 独立 DPAPI 密钥槽 | 方案 B（已放弃）：拆分独立 `ai_providers.json` + 独立 RPC 体系 |
|---|---|---|
| 配置持久化 | 复用 `KilnRoot/config/settings.json` 原子写入，旧字段 `provider/model/baseUrl` 自动镜像激活项 | 需维护两套 JSON 文件与跨文件引用一致性 |
| 跨窗实时同步 | 复用既有 `kiln://settings-updated` 广播（主页 ↔ 伴生窗 ↔ 胶囊零额外同步层） | 需新增独立事件与状态合并逻辑 |
| 向后兼容 | `#[serde(default)]` 无缝加载旧版 `settings.json`，BYOK 与首次引导零破坏 | 需显式双向迁移逻辑，容易产生双真源漂移 |
| 权衡 | 所有模型保存在 `settings.json` 内，对桌面端几十个模型体积可忽略 | 仅对未来“配置包导入导出”略有便利，当前收益不抵复杂度 |

用户已明确选定 **方案 A**。

---

## 3. 详细数据模型与向后兼容设计（`kiln-core`）

### 3.1 新增类型（`crates/kiln-core/src/settings.rs`）

所有 JSON 字段统一使用 `camelCase`，并标注 `#[serde(default)]` 兼容旧文件及 UTF-8 BOM：

```rust
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiRetryPolicy {
    #[default]
    DefaultTransient, // 仅对 408/429/5xx 与临时网络错误退避重试（最多 2 次重试）
    None,             // 关闭重试（仅请求 1 次）
    Aggressive,       // 高容错重试（最多 4 次重试）
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiModelInputs {
    pub text: bool,  // 默认 true
    pub image: bool, // 默认 true（视觉/截图输入能力）
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiReasoningLevelOption {
    pub level: String,     // 档位标识，如 "off" | "low" | "medium" | "high" 或自定义 ASCII 标识
    pub api_value: String, // 发送给上游的参数值，如 ""（关闭思考留空）| "low" | "medium" | "high"
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiModelEntry {
    pub id: String,                                  // 上游模型 ID，如 "deepseek-v4-pro"
    pub display_name: String,                        // 显示名称，空时回退 id
    pub context_window: Option<u64>,                 // token 数量，如 1_000_000 (1M)
    pub max_output_tokens: Option<u32>,              // 最大输出 token 数，如 131_072 (128K)
    pub inputs: AiModelInputs,                       // 文本 / 图片输入能力
    pub reasoning_enabled: bool,                     // 是否启用推理等级控制
    pub reasoning_levels: Vec<AiReasoningLevelOption>, // 档位映射表
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiProviderProfile {
    pub id: String,                     // 唯一 slug，如 "openai" / "qwen-tokens-plan" / "custom-1"
    pub display_name: String,           // 显示名称，如 "阿里云百炼 Plan"
    pub protocol: AiProviderKind,       // openai_compatible | anthropic | gemini
    pub base_url: Option<String>,       // 自定义 API 地址，None 表示使用协议默认地址
    pub secret_key_name: String,        // DPAPI 密钥槽名（内置三协议沿用原槽名，其余用 AI_PROVIDER_KEY_<ID>）
    pub retry_policy: AiRetryPolicy,    // 重试策略
    pub template_id: Option<String>,    // 关联内置模板 ID，用于“恢复默认模型”（自定义为 None）
    pub models: Vec<AiModelEntry>,      // 有序模型目录
}
```

### 3.2 扩展 `AiConfig` 与迁移/同步不变量

```rust
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiConfig {
    // 旧版平铺字段：始终作为当前激活服务商+模型的镜像保留，保证 100% 向后兼容
    pub provider: AiProviderKind,
    pub model: String,
    pub base_url: Option<String>,

    // 新版多服务商目录字段
    pub active_provider_id: String,
    pub active_model_id: String,
    pub active_reasoning_level: Option<String>, // 如 Some("medium")；None 或不在当前模型档位中时按关闭/默认处理
    pub providers: Vec<AiProviderProfile>,
}
```

**强制同步与校验规则（`AiConfig::normalize_and_validate`）**：
1. **旧版配置自动升级**：当反序列化旧版 `settings.json`（`providers` 为空）时，`Settings::load_or_default` 自动调用 `ai.normalize()`，生成 3 个内置默认协议档案（`openai`、`anthropic`、`gemini`，分别绑定 `OPENAI_API_KEY`、`ANTHROPIC_API_KEY`、`GEMINI_API_KEY`），把原 `provider / model / base_url` 合并到对应内置档案并置为激活项，且若原 `model` 不在默认模型列表中则自动插入到首位。
2. **平铺补丁兼容**：在 `daemon::handle_update_settings` 中，如果调用方（如 `OnboardingWizard` 或旧测试）传入的 `patch["ai"]` **仅修改** `provider / model / baseUrl` 且未传 `providers` / `activeProviderId` / `activeModelId`，先将其反映到对应服务商档案（按 `protocol` 与 `base_url` 匹配或更新内置对应档案）并切换 `active_provider_id` / `active_model_id`，随后再执行统一校验与镜像回写。
3. **严格字段校验**：
   - `providers` 不可为空（至少 1 个服务商），`id` 须为非空 ASCII slug（`[a-z0-9_-]`，最长 64 字符，去重）；
   - 每个服务商至少 1 个非空 `models[].id`（同一服务商内 `id` 去重，最长 160 字符）；
   - `secret_key_name` 必须为合法非空 ASCII 密钥名（`[A-Za-z0-9_-]`）；
   - `context_window` 若存在须 `>= 1024 && <= 100_000_000`；`max_output_tokens` 若存在须 `>= 64 && <= 2_000_000`；
   - 若 `active_provider_id` 缺失或不在 `providers` 中，自动回退到 `providers[0].id`；若 `active_model_id` 不在当前激活服务商的 `models` 中，自动回退到该服务商的 `models[0].id`；
   - 最后将激活服务商的 `protocol` / `base_url` 与激活模型的 `id` **回写镜像**到平铺字段 `ai.provider` / `ai.base_url` / `ai.model`。
4. **内置服务商模板与默认模型表**：由前端共享常量模块（`apps/web-ui/src/lib/aiCatalog.ts`）与后端内置预设表提供一致默认值，包含：
   - **OpenAI** (`id: "openai"`, `OPENAI_API_KEY`, `https://api.openai.com/v1`, 默认模型 `gpt-4o-mini` / `gpt-4.1` / `o4-mini` 等)
   - **Anthropic** (`id: "anthropic"`, `ANTHROPIC_API_KEY`, `https://api.anthropic.com`, 默认模型 `claude-sonnet-4-5` / `claude-opus-4-1` 等)
   - **Google Gemini** (`id: "gemini"`, `GEMINI_API_KEY`, `https://generativelanguage.googleapis.com`, 默认模型 `gemini-2.5-flash` / `gemini-2.5-pro` 等)
   - **DeepSeek** (`id: "deepseek"`, `AI_PROVIDER_KEY_DEEPSEEK`, `https://api.deepseek.com/v1`, 默认 `deepseek-chat` / `deepseek-reasoner`，后者带推理等级预设)
   - **OpenRouter** (`id: "openrouter"`, `AI_PROVIDER_KEY_OPENROUTER`, `https://openrouter.ai/api/v1`)
   - **SiliconFlow** (`id: "siliconflow"`, `AI_PROVIDER_KEY_SILICONFLOW`, `https://api.siliconflow.cn/v1`)
   - **Ollama (本地)** (`id: "ollama"`, `AI_PROVIDER_KEY_OLLAMA`, `http://127.0.0.1:11434/v1`，本地回环允许免密钥)
   - **自定义服务商**（生成唯一 slug `custom-<short>` 与独立槽位 `AI_PROVIDER_KEY_CUSTOM_<SHORT>`，支持用户自由配置任意第三方 OpenAI/Anthropic/Gemini 兼容端点，如阿里云百炼、LM Studio 等）

### 3.3 脱敏密钥前缀提示（`crates/kiln-core/src/secrets.rs`）

新增纯函数 `mask_secret_preview(value: &str) -> String` 与 `SecretStore::list_key_hints(path) -> Result<BTreeMap<String, String>>`：
- 若 trimmed 密钥长度 `<= 8`：返回 `"••••••••"`（不暴露任何明文字符，防止短密钥泄露）；
- 若长度 `> 8`：仅保留前 `min(7, len / 4)` 个可打印 ASCII 前缀字符 + 固定 `"••••••••••••••••"`（如 `sk-sp-H••••••••••••••••`，绝不暴露末尾字符或真实长度）；
- `SecretStore::list_keys` 保持原样不变；新增 `list_secret_hints` RPC 仅返回 `Record<string, string>`（键名 → 安全脱敏预览串）。

---

## 4. 底层 LLM 引擎与守护进程能力（`kiln-agent` + `appkilnd` + `appkiln-studio`）

### 4.1 解析激活模型目标（`ResolvedAiTarget`）与 BYOK 兼容守卫
`AiConfig::resolve_active() -> ResolvedAiTarget` 产出：
- `provider_id`, `protocol`, `base_url`, `secret_key_name`, `retry_policy`
- `model_id`, `context_window`, `max_output_tokens`, `inputs` (`text`, `image`)
- `reasoning_enabled`, `active_reasoning_level`, `resolved_reasoning_param: Option<String>`（仅当 `reasoning_enabled == true` 且在 `reasoning_levels` 中匹配到 `active_reasoning_level` 且 `api_value.trim()` 非空时为 `Some(...)`）。

同时扩展 `build_optional_provider(root, settings)` 与 `build_byok_upstream_config(root, settings)` 读取 `resolved.secret_key_name`，并在 `daemon.rs` `set_secret` / `delete_secret` 中同步刷新 BYOK 上游。

- **[设计裁定 #1 — BYOK 热更新保护]**：在伴生窗或设置中心切换激活模型时，统一更新全局 `settings.ai`（保持设置中心与伴生窗状态单一真源同步）；但当新激活服务商切换为 `Anthropic` / `Gemini` 时，`sync_byok_upstreams` **跳过覆盖正在运行中的 OpenAI 兼容 BYOK 应用上游**（仅当新激活服务商为 `OpenAiCompatible` 时才热更新运行中的 BYOK 上游），避免在伴生窗切到 Claude/Gemini 时把正在运行的 BYOK 应用瞬间打成 HTTP 501。新建/查看 BYOK 状态仍以当前全局激活服务商协议为准。

### 4.2 重试策略（`crates/kiln-agent/src/provider/mod.rs`）
将 `send_and_check` 升级为 `send_and_check_with_retry`（保留原 `send_and_check` 作为单次调用便捷包装）：
- 接受闭包 `build_req: impl Fn() -> reqwest::RequestBuilder` 与 `retry_policy: AiRetryPolicy`；
- **可重试条件**：网络传输/连接/超时错误，或 HTTP 状态码 `408`、`429`、`500`、`502`、`503`、`504`（不重试 400/401/403/404/422 等客户端配置错误）；
- **重试次数与退避**：
  - `None`：0 次重试；
  - `DefaultTransient`：最多 2 次重试，基础延迟 `600ms`, `1800ms`（若响应含合法 `Retry-After` 秒数则尊重，上限 `10s`）；
  - `Aggressive`：最多 4 次重试，基础延迟 `500ms`, `1000ms`, `2000ms`, `4000ms`（`Retry-After` 上限 `15s`）；
- 等待期间通过 `tokio::select!` 监听 `CancellationToken`，取消时立即返回 `AgentError::Cancelled`。

### 4.3 单模型能力参数在三大协议中的落地
1. **`max_output_tokens` 与 `context_window`**：
   - `LlmRequest.max_tokens` 与模型配置 `model.max_output_tokens` 合并策略：
     - 若两者皆有值：`req_max.min(model_max)`；
     - 若仅模型有值：使用 `model_max`；
     - 若皆为 `None`：OpenAI/Gemini 省略（交给上游默认），Anthropic 沿用 `DEFAULT_MAX_TOKENS (4096)`。
   - **[设计裁定 #4 — `context_window` 定位]**：本期 `context_window` 作为模型能力元数据持久化、校验并在目录中展示（同时校验若与 `max_output_tokens` 同时填写，`max_output_tokens <= context_window`），暂不在 `customizer.rs` / `onboarding.rs` 引入自定义分词器或动态历史截断器，保持会话历史条数策略简洁可控。
2. **推理等级（`resolved_reasoning_param`）**：
   - **OpenAI Chat Completions** (`openai.rs`)：当 `resolved_reasoning_param` 为 `Some(val)` 时写入 `body["reasoning_effort"] = json!(val)`；当 `active_reasoning_level == Some("off")` 且 `api_value` 为空或推理开关关闭时，不写入推理字段（最大兼容各类第三方代理）。
     - **[设计裁定 #2 — OpenAI 推理模式下的 `temperature` 与 `max_completion_tokens` 兼容]**：当 `resolved_reasoning_param.is_some()` 时，**始终省略 `temperature`**（避免 OpenAI `o1/o3/o4-mini/gpt-5` 与部分推理代理因 `temperature: 0.0` 返回 HTTP 400）；仅当目标主机为官方 `api.openai.com` 且启用推理参数时，将输出上限字段名切换为 `max_completion_tokens`，其余所有第三方 OpenAI 兼容端点（阿里云百炼、DeepSeek、OpenRouter、SiliconFlow、Ollama、自定义代理）继续使用兼容性最广的 `max_tokens`。
   - **Anthropic Messages** (`anthropic.rs`)：当 `resolved_reasoning_param` 为 `Some(val)` 时：
     - 支持直接填数字 budget（如 `"4096"` / `"16384"`）或档位名映射（`"low" => 2048`, `"medium" => 8192`, `"high" => 16384`）；若值为 `"none"` / `"off"` / `"0"` 则不启用；
     - 确保 `max_tokens > budget_tokens`（自动将 `budget_tokens` 限制在 `max_tokens.saturating_sub(512).max(1024)` 或在未设 `max_tokens` 时将 `max_tokens` 提升到 `budget_tokens + 4096`），写入 `body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget })`，并省略 `temperature`（满足 Anthropic API 约束）。
   - **Google Gemini** (`gemini.rs`)：当 `resolved_reasoning_param` 为 `Some(val)` 时：
     - 若为非负整数字符串（含 `"0"`），写入 `generationConfig.thinkingConfig = { "thinkingBudget": n }`；
     - 若为 `"none"` / `"off"`，写入 `generationConfig.thinkingConfig = { "thinkingBudget": 0 }`；
     - 否则按大写枚举值写入 `generationConfig.thinkingConfig = { "thinkingLevel": val.to_uppercase() }`。
3. **图片输入守卫（`inputs.image`）**：
   - 在 `daemon.rs` `handle_send_companion_message`（以及 `customizer.rs`）：若本次请求携带 `screenshot_png_base64`，先检查 `settings.ai.resolve_active().inputs.image`；为 `false` 时立即返回明确错误（不发起注定失败的上游 400 请求）。
   - 在 `CompanionPanel.tsx`：读取当前激活模型的 `inputs.image`，为 `false` 时在截图缩略图旁显示温和提示，禁用附带截图发送或提供一键「移除截图」按钮。

### 4.4 实时获取可用模型（`fetch_provider_models`）
- **后端引擎**（`crates/kiln-agent/src/provider/mod.rs`）：
  ```rust
  #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
  #[serde(rename_all = "camelCase")]
  pub struct FetchedModelInfo {
      pub id: String,
      pub display_name: String,
  }
  pub async fn fetch_provider_models(
      protocol: AiProviderKind,
      base_url: Option<&str>,
      api_key: String,
      inherit_system_proxy: bool,
  ) -> Result<Vec<FetchedModelInfo>, AgentError>
  ```
  - URL 构造与安全校验严格复用 `parse_base_url` + `build_http_client(inherit_system_proxy)`（禁重定向、15s 超时、响应体上限 2 MiB、错误经 `SecretRedactor` 脱敏）：
    - `OpenAiCompatible`：`GET <base>/models`（与 `chat/completions` 同样处理尾部 `/v1` 或无 `/v1` 路径），`Authorization: Bearer <api_key>`（回环地址可省略），解析 `data[].id`（兼容直接返回数组或 `{ models: [...] }` 的非标实现）。
    - `Anthropic`：`GET <base>/v1/models`（避免重复 `/v1`），附带 `x-api-key` 与 `anthropic-version: 2023-06-01`，解析 `data[].{ id, display_name }`。
    - `Gemini`：`GET <base>/v1beta/models`，附带 `x-goog-api-key`，解析 `models[].{ name, displayName }` 并剥离 `models/` 前缀，过滤支持 `generateContent` 的模型（若上游未返回 `supportedGenerationMethods` 则保留）。
  - 返回去重并按 `id` 排序的结果列表。
- **Daemon RPC & Tauri Command**：
  - `appkilnd` 新增 3 个 RPC：
    1. `list_secret_hints` → `{ hints: Record<string, string> }`（仅脱敏前缀，不含明文）；
    2. `delete_secret` → `{ key: string }`：**[设计裁定 #5]** 服务端白名单允许删除任意 `AI_PROVIDER_KEY_*` 槽位（覆盖用户添加的百炼/DeepSeek 等预设及自定义服务商），禁止删除三大旧全局槽位（`OPENAI_API_KEY` / `ANTHROPIC_API_KEY` / `GEMINI_API_KEY`），且拒绝删除仍被当前已保存 `settings.ai.providers` 引用的密钥名；前端在删除服务商时，严格等 `saveSettings` 持久化成功后再调用 `delete_secret` 清理孤儿密钥槽，防止保存失败或取消时误删正在使用的密钥；
    3. `fetch_provider_models` → 入参 `{ protocol, base_url?, secret_key_name?, api_key_override? }`（若用户在保存前刚输入了新 Key，优先使用 `api_key_override` 立即拉取，绝不落盘也不回显日志；否则从 `SecretStore` 读取 `secret_key_name` 对应已保存密钥；仅 `openai_compatible` 的本地回环地址允许空密钥拉取，与运行时校验保持严格一致），返回 `{ models: FetchedModelInfo[] }`。
  - `appkiln-studio` 注册对应 Tauri 命令：`list_secret_hints`、`delete_secret`、`fetch_provider_models`，并在 `apps/web-ui/src/lib/kilnApi.ts` 暴露类型化封装。

---

## 5. 前端界面与交互设计（Fluent 柔光玻璃 + 暖陶）

### 5.1 复用架构：`AiProviderManager` 取代旧 `AiProviderForm`
- 新增纯逻辑模块 `apps/web-ui/src/lib/aiCatalog.ts`（带完整单元测试 `ai_catalog.test.ts`）：
  - Token 简写解析与格式化：`parseTokenCount("1M") -> 1_000_000`、`parseTokenCount("128K") -> 131_072`（采用 `1K = 1024` / `1M = 1_000_000` 或明确规则：为与 LLM 行业惯例一致，**`1K = 1024`（`128K = 131072`）、`1M = 1_000_000`（`1M = 1000000`）**，纯整数原样保存，格式化显示 `1M` / `128K` / `64K` / `8K`）；
  - 服务商预设模板构造、slug 生成、模型列表合并去重（拉取导入时保留已有自定义参数）、排序上下移/拖拽重排纯函数、判断某服务商/激活配置是否已有有效密钥（`hasConfiguredAiKey` 同步升级支持 `activeProvider.secretKeyName` 与 Ollama 本地回环免密钥判定！）。
- `AiProviderForm.tsx` 升级为完整的多服务商管理面板（继续同时被 `SettingsView`「AI 模型」与 `AiSettingsModal` 复用）：
  1. **服务商切换条**（顶部横向可换行胶囊条 + `+ 添加服务商` 弹出选择面板）：
     - 每个服务商芯片展示名称、密钥就绪绿点（或未配置琥珀点）与「当前使用」徽标；
     - `+ 添加服务商` 提供一键选择模板（OpenAI、Anthropic、Google Gemini、DeepSeek、OpenRouter、SiliconFlow、Ollama、自定义服务商）。
  2. **服务商头部与 API 密钥区**（对照参考图 1）：
     - 标题行：显示名称 + 灰色等宽 slug ID + 右侧「设为默认服务商」/「删除服务商」按钮（最后 1 个服务商不可删除）；
     - API 密钥输入：若已保存密钥且输入框为空，占位符显示安全脱敏前缀（如 `sk-sp-H••••••••••••••••`），下方绿色文案 `✓ 使用已保存的 API key。`（Ollama 本地回环显示「本地端点可留空」）；支持切换明文可见（仅作用于当前新输入的草稿）；输入新 Key 点击保存即更新 DPAPI。
  3. **可折叠「自定义设置」**（`<details>` 或受控折叠面板，自定义服务商默认展开、内置已配置可折叠）：
     - 显示名称（text）、API 地址（url）、API 协议下拉（`OpenAI Chat Completions` / `Anthropic Messages` / `Google Gemini`）、重试策略下拉（`默认（仅临时错误）` / `关闭重试` / `积极重试（高容错）`）。
  4. **模型目录区**（对照参考图 1 & 图 2）：
     - 标题行左侧「模型目录」+ 副状态（如“已自定义模型目录” / 共 N 个模型），右侧操作：`恢复默认模型`（内置模板可用）、`获取可用模型`（点击拉取上游列表，弹出轻量可搜索多选列表导入所选模型）、`+ 添加模型`；
     - 每行模型卡片：
       - 左侧激活单选按钮（直接将该服务商+该模型标为默认激活）+ 拖拽手柄 `≡`（HTML5 Drag & Drop，同时在展开态或行内提供无障碍 `↑` / `↓` 顺序微调）+ 模型 ID 输入 + 显示名称输入 + 展开/收起箭头 `>` / `⌄` + 删除按钮 `🗑`（至少保留 1 个模型）；
       - **展开详情区**（对照参考图 2）：
         - 两列：`上下文窗口`（占位 `1M` / `128K`）与 `最大输出 token 数`（占位 `128K` / `8K`）；
         - `输入类型`：`[✓] 文本` 与 `[✓] 图片` 复选框；
         - `推理等级`：右侧 `.kiln-switch` 开关；开启后显示两列映射表（`档位` 下拉/输入支持 `off / low / medium / high` 及自定义值 + `API 参数值` 输入框，其中 `off` 占位符为“关闭思考（留空）” + 单行删除 `🗑`）与 `+ 添加档位` 按钮。
  5. **底部保存区**：统一「保存设置」主按钮（带同步防重锁 `savingRef`），保存时先写入新密钥（如有），再调用 `saveSettings({ ai: nextAi })` 并刷新 `secretKeys` / `secretHints`，立即更新顶栏与设置导航的琥珀提示点。

### 5.2 伴生助手快捷切换器（`CompanionPanel.tsx`）
- 订阅既有 `kiln://settings-updated`（并在挂载时读取 `getSettings()`），在底部输入框上方新增紧凑单行工具条：
  - **模型选择器**（原生 `<select>` 分组 `<optgroup label="服务商名称">`，零弹窗裁切风险且键盘/窄窗原生友好）：快速切换任意已保存服务商下的模型，选中后立即调用 `saveSettings({ ai: ... })`（自动更新激活服务商+模型并同步到主页）；
  - **推理档位选择器**（仅当当前激活模型 `reasoningEnabled === true` 且 `reasoningLevels.length > 0` 时展示）：紧凑下拉选择 `off / low / medium / high` 等档位，即时持久化到 `settings.ai.activeReasoningLevel`；
  - **图片输入能力联动**：若当前模型 `inputs.image === false`，且用户已截屏，在截图预览旁显示醒目温和提示“当前模型未启用图片输入”并提供一键移除截图，阻止发送带截图消息；无截图时仅禁用/标注截屏附带提示，不影响纯文本改造。

### 5.3 主页顶栏与设置导航的 AI 就绪点升级
- 更新 `apps/web-ui/src/lib/homeView.ts` 中的 `hasConfiguredAiKey(settings, configuredSecretKeys)`：
  - 优先检查当前激活服务商的 `secretKeyName` 是否在 `configuredSecretKeys` 中；
  - **[设计裁定 #3 — 本地回环免密钥范围]**：仅当当前激活服务商协议为 `openai_compatible` 且 `baseUrl` 指向本地回环地址（如 `http://127.0.0.1:11434/v1` / `localhost` / `[::1]`，与后端 `OpenAiProvider` 一致）时，视为免密钥已就绪、不亮琥珀提示点；`anthropic` 与 `gemini` 始终要求已保存密钥，杜绝 UI 显示“已就绪”而后端调用失败的不一致。

---

## 6. 留给实施者的合理自主空间（Left to the Builder）
- 「获取可用模型」拉取结果的选择交互可采用内联折叠面板或 `<StageOverlay>` 轻量选择器（支持搜索过滤、全选/反选、已存在标记与一键导入），只要不覆盖顶栏且符合无障碍与深浅色主题规范。
- 拖拽排序的视觉反馈细节（插入指示线、光标样式）与无障碍键盘上下移按钮布局可按 Fluent 柔光玻璃样式统一打磨。
- 错误提示文案细节与单元测试边界样例可由实施者按 `zh-CN.json` / `en.json` 严格对齐原则补齐。

---

## 7. 验证与验收标准
1. **Rust 单元测试与集成测试**：
   - `kiln-core`：旧版 `settings.json`（含/不含 UTF-8 BOM）无缝升级为多服务商档案；平铺字段镜像同步；非法 slug/空模型/越界 token 拦截；`mask_secret_preview` 对短/长密钥绝不泄露原文或尾字符。
   - `kiln-agent`：`OpenAiProvider` / `AnthropicProvider` / `GeminiProvider` 对 `max_output_tokens`、`reasoning_effort`/`thinking`/`thinkingConfig`、三大 `RetryPolicy`（含 429/500 重试与 400 不重试及取消中断）、`fetch_provider_models`（Mock 本地 HTTP 服务）全部通过测试；`customizer` 拦截 `inputs.image == false` 携带截图的请求。
   - `appkilnd`：验证 `list_secret_hints`、`delete_secret`、`fetch_provider_models`、平铺 `update_settings` 兼容以及自定义服务商密钥槽同步 BYOK 上游。
2. **Web UI 单元测试与构建**：
   - `ai_catalog.test.ts`：覆盖 token 简写解析/格式化、模型合并、重排、推理映射归一化、本地回环免密钥 `hasConfiguredAiKey`。
   - `i18n_and_validation.test.ts`：`zh-CN.json` 与 `en.json` 严格键对齐。
   - `pnpm --dir apps/web-ui test` 与 `pnpm --dir apps/web-ui build` 全绿。
3. **实机桌面端验证**：
   - 编译最新 `appkilnd` + `appkiln-studio`，实机截图验证设置中心「AI 模型」、添加自定义服务商与预设服务商、折叠自定义设置、展开单模型详情（上下文/最大输出/输入类型/推理等级映射表）、伴生窗快捷模型与推理档位切换、中英文切换及零明文密钥回显。
