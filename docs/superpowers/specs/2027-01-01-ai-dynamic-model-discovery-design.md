# AI 服务商默认空模型与实时动态拉取设计

## 1. 目标与意图

- 新建或内置的 AI 服务商默认**不预填任何写死的模型列表**，避免与用户实际 API 密钥权限、代理端点或最新模型目录脱节。
- 模型目录初始呈空态；用户填写 API Key（或本地回环端点地址，如 Ollama）后，自动向接口实时拉取当前可用的模型列表，并提供交互式筛选勾选加入目录；同时保留手动「获取可用模型」刷新与「+ 添加模型」手动录入入口。

### 非目标与反目标

- **非目标**：不改变后端 `fetch_provider_models` 的协议支持范围（继续复用现有 OpenAI 兼容 / Anthropic / Gemini 实时查询与草稿密钥 `apiKeyOverride` 能力）；不引入新依赖。
- **反目标**：不静默清空用户已手动保存过的旧模型目录；不在拉取失败或未填 Key 时偷偷回退注入硬编码模型；不在拉取返回上百个模型时直接把表单撑爆。

## 2. 方案对比与选型

- **方案 A（已选定：自动实时拉取 + 内联可搜索勾选面板）**：填写/粘贴 API Key（防抖）或切换到已配 Key/本地回环且尚无模型的服务商时，自动调用 `fetch_provider_models` 并在模型区展示可搜索的实时可用模型列表，点击勾选即刻加入/移出当前服务商目录（首个加入的模型自动设为当前启用模型）。兼顾自动化与可控性，避免 OpenRouter / OpenAI / 硅基流动等返回上百个模型时淹没表单。
- **方案 B（未采用：自动全量直填目录）**：拉取成功后直接把全部（或前 N 个）模型写入目录。面对多模型聚合接口会造成大量噪音行，用户仍需逐条删除。

## 3. 核心设计

### 3.1 数据模型与后端规范化（`kiln-core`）

- `AiConfig::default()` 与 `AiConfig::default_builtin_providers()`：`openai` / `anthropic` / `gemini` 初始 `models: Vec::new()`，`active_model_id: ""`，`model: ""`。
- `normalize_in_place()`：移除「`profile.models.is_empty()` 时强制补回默认模型」的逻辑；当活跃服务商没有模型时，`active_model_id` 与扁平字段 `model` 均保持 `""`。
- `normalize_and_validate()`：允许 `profile.models` 为空（允许只配好部分服务商或尚未挑选模型时保存设置）；仍严格校验已添加模型的 ID 合法性、去重及 token 上下限。
- `upgrade_legacy_providers()`：仅当旧版扁平配置显式带有非空 `ai.model` 时才保留该单条历史模型，否则保持空列表。
- `kiln-agent` 各 Provider 构造器已具备 `validate_model_non_empty(&target.model_id)?`，无模型时调用 AI 会明确报错提示。

### 3.2 前端目录与就绪判定（`aiCatalog.ts`、`homeView.ts`）

- `AI_PROVIDER_TEMPLATES`（全部 7 个模板）与 `createCustomProvider()` 默认 `models: []`；移除硬编码默认模型表与 `restoreDefaultModelsForProvider`。
- `normalizeAiConfigForUi()` 不再强制注入回退模型，与 Rust 端保持严格一致。
- `resolveActiveAiSelection()` 返回 `{ provider, model: AiModelEntry | null, reasoningLevel }`。
- `hasConfiguredAiKey()`（AI 就绪判定）除校验密钥/本地回环外，同时要求当前活跃服务商已选定非空模型，避免「只填 Key 未选模型」时误判为就绪并在对话时报错。

### 3.3 AI 模型配置界面（`AiProviderForm.tsx`）

- **布局调整**（对齐参考图）：
  - 顶部服务商条与 API Key 区块保留；
  - 「模型」区头左侧显示标题与已选数量，右侧保留「获取可用模型」按钮，**移除**「恢复默认模型」按钮；
  - 当 `models.length === 0` 时，展示虚线边框空态引导卡（提示填写 API 密钥自动获取可用模型，或手动添加）；
  - 模型行支持删除至 0 个（移除 `models.length <= 1` 限制），保留 Pointer Events 拖拽排序与键盘 `↑`/`↓` 排序；
  - 「+ 添加模型」按钮置于模型列表 / 空态卡下方，视觉层次更清晰。
- **自动实时拉取**：
  - 用户在当前服务商输入/粘贴非空 API Key，或在已有 Key / 本地回环地址下修改 `baseUrl` 时，防抖（600ms）自动调用 `fetchProviderModels`（传草稿 `apiKeyOverride`，不落盘密钥）；
  - 切换到已配置 Key（或本地回环）且当前 `models.length === 0` 的服务商时，自动拉取一次；
  - 通过递增序号 `fetchSeqRef` 丢弃过期响应，切换服务商、重填 Key 或卸载组件时取消防抖定时器。
- **内联可用模型勾选面板**：
  - 实时搜索过滤模型 ID / 名称；
  - 勾选某模型即刻加入当前服务商目录（若当前尚无活跃模型则自动设为活跃模型），取消勾选则移出；提供「收起」关闭面板。
  - 若接口报错（如密钥无效、端点不支持 `/models`）或返回空列表，面板内清晰展示错误/提示，引导用户手动「+ 添加模型」。
- **保存校验**：允许服务商模型目录为空保存；仅对已存在的模型行校验必填 ID、重复 ID 与 token 数值合法性。

### 3.4 下游空模型兼容（`StudioAssistantPanel.tsx`、`CompanionPanel.tsx`）

- 模型快捷切换器仅渲染有模型的服务商 `<optgroup>`；当所有服务商均无模型时，下拉框展示禁用的占位提示（如「请先在设置中获取或添加模型」），并安全隐藏推理等级选择器与视觉能力拦截逻辑。
- 中英文文案（`zh-CN.json` / `en.json`）保持严格键对齐。

## 4. 范围界定与实施原则

- 本次为中等规模的定向改造，核心涉及 `kiln-core`、`aiCatalog.ts`、`homeView.ts`、`AiProviderForm.tsx`、`StudioAssistantPanel.tsx`、`CompanionPanel.tsx`、双语词条及对应单测。
- 实施完成后执行全量 Rust + 前端单测、构建检查，并在桌面端实机验证空态展示、填写 API/回环地址自动实时拉取、勾选添加与保存、拖拽排序以及助手面板空模型态。
