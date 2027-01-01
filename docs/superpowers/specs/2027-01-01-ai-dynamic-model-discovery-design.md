# AI 服务商默认空态与实时动态模型拉取设计

## 1. 目标与意图

- 全新初始化或未配置时，AI 模型设置页默认**既不预置任何服务商（不预填 OpenAI / Anthropic / Google Gemini），也不预置任何写死的模型列表**，彻底避免「看起来像已配好、实际全未配置」的干扰项。
- 用户按需添加一个或多个服务商（可从内置模板一键创建或自定义 OpenAI 兼容端点）后，模型列表初始为空；填写 API Key（或本地回环端点地址，如 Ollama）后自动实时拉取该接口的可用模型并勾选加入，同时保留手动「获取可用模型」与「+ 添加模型」入口。

### 非目标与反目标

- **非目标**：不改变后端 `fetch_provider_models` 的协议支持范围（继续复用 OpenAI 兼容 / Anthropic / Gemini 实时查询与草稿密钥 `apiKeyOverride` 能力）；不引入新依赖。
- **反目标**：不静默清空用户已经保存过的旧服务商与模型配置；不在配置为空或拉取失败时偷偷回退注入默认服务商或硬编码模型；不在接口返回上百个模型时把表单撑爆。

## 2. 方案对比与选型

- **方案 A（已选定：默认全空 + 按需添加服务商 + 自动实时拉取内联勾选）**：
  - 初始状态 `providers: []`，界面展示空态引导与快捷模板入口（OpenAI / Anthropic / Google Gemini / DeepSeek / OpenRouter / SiliconFlow / Ollama / 自定义服务商），点选即创建该服务商（模型列表为空）；
  - 填写/粘贴 API Key（防抖 600ms）或修改本地回环地址后，自动调用 `fetch_provider_models` 并在模型区展开可搜索的实时可用模型列表，勾选即刻加入/移出目录（首个加入的模型自动设为当前启用模型）。
- **方案 B（未采用：自动拉取后全量直填目录）**：面对 OpenRouter / OpenAI / 硅基流动等返回上百个模型的聚合接口会产生大量噪音行，用户仍需逐条删减。

## 3. 核心设计

### 3.1 数据模型与后端规范化（`kiln-core`）

- `AiConfig::default()`：`providers: Vec::new()`，`active_provider_id: ""`，`active_model_id: ""`，`model: ""`，`base_url: None`。
- `normalize_in_place()`：
  - 仅在兼容非常早期的扁平配置（`providers` 为空、新字段 `active_provider_id`/`active_model_id` 均为空，且扁平 `model` 或 `base_url` 非空）时，迁移生成**对应的单条**服务商（而非 3 条内置服务商）；
  - 其余空 `providers` 场景保持 `providers: []`、`active_provider_id: ""`、`active_model_id: ""`、`model: ""`、`base_url: None`；
  - 绝不再向空 `profile.models` 强塞默认模型。
- `normalize_and_validate()`：允许 `providers` 为空，也允许单个 `profile.models` 为空，用户可自由删除到 0 个服务商或 0 个模型并正常保存；对已存在的服务商与模型仍严格校验 ID 合法性、去重及 token 上下限。
- `apply_legacy_flat_patch()`：当 `providers` 为空或缺少目标协议服务商时，仅按需创建目标协议对应的单条服务商（不批量注入其他服务商）。
- `kiln-agent` 各 Provider 构造器已具备 `validate_model_non_empty(&target.model_id)?`，无服务商或无模型时调用 AI 会明确返回配置错误。

### 3.2 前端目录与就绪判定（`aiCatalog.ts`、`homeView.ts`）

- `AI_PROVIDER_TEMPLATES`（全部 7 个快捷模板）与 `createCustomProvider()` 默认 `models: []`；移除硬编码默认模型表、移除 `createDefaultCoreProviders()` 与 `restoreDefaultModelsForProvider()`。
- `normalizeAiConfigForUi()` 与 Rust `normalize_in_place()` 严格对齐：空配置返回 `providers: []`、`activeProviderId: ""`、`activeModelId: ""`、`model: ""`。
- `resolveActiveAiSelection()` 返回 `{ provider: AiProviderProfile | null, model: AiModelEntry | null, reasoningLevel: string | null }`。
- `hasConfiguredAiKey()` 要求同时满足：已选定有效活跃服务商 + 具备密钥（或本地回环地址）+ 已选定非空活跃模型；任意一项缺失时，设置徽标与主页 AI 助手均准确提示待配置。

### 3.3 AI 模型配置界面（`AiProviderForm.tsx`）

- **0 服务商空态**：
  - 不展示未配置的 OpenAI / Anthropic / Google Gemini 胶囊；
  - 主区域展示清晰的空态卡片，提供全部 7 个常用模板快捷按钮 +「+ 自定义服务商」，点击任意项立即创建并选中该服务商（模型初始为空），若为 Ollama 等本地回环端点则直接触发实时拉取，否则引导填写 API Key。
- **服务商管理**：
  - 顶部服务商条仅展示用户实际添加的服务商 +「+ 添加服务商」；
  - 移除 `providers.length <= 1` 限制，允许删除最后一个服务商并回到空态（删完也可点击「保存设置」清空）。
- **模型区布局与空态**（对齐参考图）：
  - 区域顶部左侧显示「模型」与已添加数量，右侧显示「获取可用模型」按钮，**移除**「恢复默认模型」按钮；
  - 当 `models.length === 0` 时展示虚线边框空态引导框；
  - 允许将模型删除至 0 个，保留左侧 `≡` Pointer Events 拖拽排序与键盘 `↑`/`↓` 排序；
  - 「+ 添加模型」按钮放在模型列表 / 空态框下方。
- **自动实时拉取与即勾即用**：
  - 输入/粘贴非空 API Key（600ms 防抖）、在已有 Key 或本地回环地址下修改 API 地址，或切到已配 Key（或本地回环）且尚无模型的服务商时，自动调用 `fetchProviderModels`（传草稿 `apiKeyOverride`，不落盘密钥）；
  - 通过递增序号 `fetchSeqRef` 丢弃过期响应，切换服务商、重填或卸载时自动清理防抖定时器；
  - 内联可搜索面板中勾选模型**即时加入**当前服务商目录（若尚无活跃模型则自动设为活跃模型），取消勾选即移出；若接口报错或不支持 `/models`，面板内展示清晰错误并引导手动「+ 添加模型」。

### 3.4 下游空态兼容与存量配置说明

- `StudioAssistantPanel.tsx` 与 `CompanionPanel.tsx`：空安全处理 `activeProvider` / `activeModel`；当尚无任何可用模型时，模型切换下拉框展示禁用的引导占位（「请先在设置中添加服务商和模型」），隐藏推理等级选择器且不触发视觉拦截。
- 中英文文案（`zh-CN.json` / `en.json`）保持严格键对齐。
- **存量 `settings.json` 说明**：代码中不静默销毁用户已保存配置；如本机 `D:\AppKiln\config\settings.json` 里仅有此前旧版本自动生成的 3 个未配 Key 默认服务商，实机验证时同步清理该未配置默认残留以呈现干净初始体验（用户在界面上也可一键逐个删除）。

## 4. 实施与验证

- 覆盖 `kiln-core`、`aiCatalog.ts`、`homeView.ts`、`AiProviderForm.tsx`、`StudioAssistantPanel.tsx`、`CompanionPanel.tsx`、双语词条及对应 Rust/前端单测。
- 完成后执行全量 `cargo test --workspace`、`pnpm --dir apps/web-ui test`、`pnpm --dir apps/web-ui build`、`cargo build`，并在桌面端实机验证「默认 0 服务商空态 → 点击模板添加服务商 → 0 模型虚线空态 → 填 API/回环地址自动实时拉取 → 即勾即用 & 拖拽排序 → 保存/删除至 0 → 助手面板空态」全链路。
