# AI 服务商默认空态与实时动态模型拉取 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove hardcoded default AI providers and hardcoded default models across Rust (`kiln-core`) and Web UI (`apps/web-ui`), replace them with clean zero-provider and zero-model empty states, and auto-fetch live available models when an API key or loopback URL is entered with instant-toggle selection.

**Architecture:** `kiln-core::settings::AiConfig` becomes empty by default (`providers: []`, `active_provider_id: ""`, `active_model_id: ""`, `model: ""`) and validates/roundtrips zero providers and zero-model providers without injecting fallbacks, while still migrating genuine legacy flat configs into a single matching provider. Frontend `aiCatalog.ts` mirrors this contract with nullable `resolveActiveAiSelection`, `AiProviderForm.tsx` renders zero-provider quick-template onboarding, a dashed empty-model card, debounced auto-fetch (`fetchProviderModels` with draft `apiKeyOverride`), and instant-toggle model checkboxes, and `StudioAssistantPanel` / `CompanionPanel` handle empty provider/model state safely.

**Tech Stack:** Rust (`kiln-core`, `kiln-agent`, `appkilnd`), React 19 + TypeScript + Tailwind CSS + i18next (`apps/web-ui`), Vitest, Tauri v2.

**Spec:** [2027-01-01-ai-dynamic-model-discovery-design.md](../specs/2027-01-01-ai-dynamic-model-discovery-design.md)

## Global Constraints

- Target platform: Windows 10 1903+ / Windows 11 x64; zero new Rust crates or npm dependencies.
- All Git commits MUST follow Conventional Commits with Chinese subject: `<type>(<scope>): <中文简明描述>`.
- `apps/web-ui/src/i18n/locales/zh-CN.json` and `en.json` MUST remain strictly key-aligned.
- JSON files read from disk (including `settings.json`) MUST strip optional leading UTF-8 BOM (`\u{feff}`).
- Never silently wipe existing user-saved providers or models in production code; never log or persist unsaved `apiKeyOverride`.
- Keep existing Pointer Events drag-to-reorder and keyboard `↑` / `↓` model reordering working intact.

## Review Focus

1. **Explicitly saved empty `providers: []` reload (with or without UTF-8 BOM):** After deleting the last provider and saving `settings.json`, reloading must stay `providers: []` and must NOT resurrect built-in providers or default models.
2. **Saved API key with zero models selected:** A provider that has a saved DPAPI key (or Ollama loopback URL) but `models: []` must report `hasConfiguredAiKey(...) === false` so Studio Assistant and Settings warning badges guide the user to pick/add a model instead of failing mid-chat.
3. **Rapid API key typing / provider switch race during auto-fetch:** Typing quickly, switching provider tabs, or closing Settings before the 600ms debounce or in-flight `fetchProviderModels` resolves must cancel pending timers and discard stale responses (`fetchSeqRef`), never leaking one provider's fetched models into another provider's panel.
4. **Deleting active provider or last model:** Deleting the currently active provider (including when it is the only provider) or unchecking/deleting the active model must cleanly reassign `activeProviderId` / `activeModelId` (or reset to `""` / `null`) and allow saving cleanly without validation failure.
5. **Legacy flat `settings.json` upgrade without phantom providers:** An old flat `settings.json` specifying `{ provider: "anthropic", model: "claude-custom", baseUrl: "https://..." }` with no `providers` array must migrate into strictly **1** Anthropic provider containing that single model (not 3 providers with hardcoded models).

---

### Task 1: Backend empty-default `AiConfig` & empty-safe validation (`kiln-core`, `kiln-agent`, `appkilnd`)

**Files:**
- Modify: `crates/kiln-core/src/settings.rs:148-776` (and tests `crates/kiln-core/src/settings.rs:940-1300`)
- Modify: `crates/kiln-agent/src/customizer.rs:840-856`
- Modify: `apps/appkilnd/src/daemon.rs:837-846`

**Interfaces:**
- Produces:
  - `AiConfig::default() -> AiConfig` with `providers: Vec::new()`, `active_provider_id: ""`, `active_model_id: ""`, `model: ""`, `base_url: None`.
  - `AiConfig::normalize_in_place(&mut self)` — upgrades legacy flat config into a single matching provider ONLY when `providers.is_empty() && active_provider_id.trim().is_empty() && active_model_id.trim().is_empty() && (!model.trim().is_empty() || base_url.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()))`; never injects default providers or fallback models otherwise; clears active pointers and flat mirrors cleanly when `providers` or `active_provider.models` is empty.
  - `AiConfig::normalize_and_validate(&mut self) -> Result<(), KilnCoreError>` — allows `providers.is_empty()` and allows `profile.models.is_empty()`; keeps all existing validation rules for every present provider and model.
  - `AiConfig::apply_legacy_flat_patch(&mut self, provider: Option<AiProviderKind>, model: Option<String>, base_url: Option<Option<String>>)` — creates only the single target protocol provider (with empty `models` unless `model` is given) when none matches.

- [ ] **Step 1: Write failing Rust unit tests in `crates/kiln-core/src/settings.rs`**

Add/update tests covering:
- `ai_config_default_starts_empty_and_roundtrips_with_and_without_bom` (Review Focus #1): asserts `AiConfig::default()` has `providers.is_empty()`, `active_provider_id == ""`, `active_model_id == ""`, `model == ""`, `normalize_and_validate().is_ok()`, and saving/loading `Settings::default()` (plain and with leading `\u{feff}`) reloads with `providers.is_empty()`.
- `ai_config_allows_empty_models_on_saved_provider` (Review Focus #4): provider with valid slug, valid secret key, and `models: vec![]` passes `normalize_and_validate()`, produces `active_model_id == ""` and `model == ""`, and `resolve_active().model_id == ""`.
- Update `legacy_settings_with_custom_base_url_and_model_upgrades_without_data_loss` (Review Focus #5): asserts `loaded.ai.providers.len() == 1`, `loaded.ai.providers[0].id == "openai"`, `loaded.ai.providers[0].models.len() == 1`, `loaded.ai.providers[0].models[0].id == "deepseek-chat"`.
- Update `ai_config_validation_rejects_invalid_slug_bounds_and_output_exceeding_context` to build a fixture provider with one model instead of relying on `AiConfig::default().providers[0]`, and assert empty `providers` and empty `profile.models` are now `Ok(())` while invalid slug / duplicate provider / duplicate model / invalid token bounds / bad secret slot / long model ID still return `Err(KilnCoreError::InvalidSetting(_))`.

- [ ] **Step 2: Run `kiln-core` tests to verify they fail**

Run: `cargo test -p kiln-core settings::tests`
Expected: FAIL because `AiConfig::default()` still seeds 3 providers with hardcoded models and `normalize_and_validate` rejects empty providers/models.

- [ ] **Step 3: Update `AiConfig` in `crates/kiln-core/src/settings.rs`, test fixture in `crates/kiln-agent/src/customizer.rs`, and BYOK sync guard in `apps/appkilnd/src/daemon.rs`**

1. In `crates/kiln-core/src/settings.rs`:
   - Change `AiConfig::default()` to empty `providers: Vec::new()`, `model: String::new()`, `active_provider_id: String::new()`, `active_model_id: String::new()`, `base_url: None`, `active_reasoning_level: None`.
   - Replace `default_builtin_providers()` usage with a small private helper `blank_provider_for_protocol(protocol: AiProviderKind) -> AiProviderProfile` (producing id `"openai"`/`"anthropic"`/`"gemini"`, displayName `"OpenAI"`/`"Anthropic"`/`"Google Gemini"`, `models: Vec::new()`, `template_id: Some(...)`, `secret_key_name: protocol.secret_key_name().into()`). Remove hardcoded model arrays from `settings.rs`.
   - In `normalize_in_place()`:
     - Only call `upgrade_legacy_providers()` when `self.providers.is_empty() && self.active_provider_id.trim().is_empty() && self.active_model_id.trim().is_empty() && (!self.model.trim().is_empty() || self.base_url.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()))`.
     - Remove the `if profile.models.is_empty() { ... fallback_model ... }` injection block.
   - In `upgrade_legacy_providers()`: create strictly one `blank_provider_for_protocol(self.provider)` profile, attach `legacy_base_url` and (if non-empty) the single `legacy_model`.
   - In `ensure_active_pointers()`: if `self.providers.is_empty()`, clear `active_provider_id`, `active_model_id`, `active_reasoning_level`, `model`, `base_url` and return; if `models.is_empty()` on the active provider, set `self.active_model_id.clear()`.
   - In `mirror_active_to_flat()`: if no active provider exists, clear `self.model` and `self.base_url`; if active provider has no active model, clear `self.model`.
   - In `normalize_and_validate()`: allow `self.providers.is_empty()` (clearing active pointers/mirrors and returning `Ok(())`) and remove the `if profile.models.is_empty()` error return.
   - In `apply_legacy_flat_patch()`: when creating a missing protocol provider, use `blank_provider_for_protocol(target_protocol)` (and when `profile.models.is_empty()`, clear `self.active_model_id`).
2. In `crates/kiln-agent/src/customizer.rs:840-856`: construct `settings.ai = AiConfig::from_legacy(AiProviderKind::OpenAiCompatible, "test-vision-model", None);` before setting `active_model.inputs.image = false`.
3. In `apps/appkilnd/src/daemon.rs:840`: guard BYOK upstream sync with `if !next.ai.providers.is_empty() && next.ai.resolve_active().protocol == AiProviderKind::OpenAiCompatible`.

- [ ] **Step 4: Run workspace Rust tests to verify pass**

Run: `cargo test -p kiln-core; cargo test -p kiln-agent; cargo test -p appkilnd`
Expected: PASS across all crates with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/kiln-core/src/settings.rs crates/kiln-agent/src/customizer.rs apps/appkilnd/src/daemon.rs
git commit -m "feat(ai): 后端 AiConfig 默认零服务商零模型并允许空目录保存"
```

---

### Task 2: Frontend `aiCatalog.ts`, AI readiness (`homeView.ts`), and bilingual i18n keys

**Files:**
- Modify: `apps/web-ui/src/lib/aiCatalog.ts`
- Modify: `apps/web-ui/src/lib/homeView.ts:420-435`
- Modify: `apps/web-ui/src/i18n/locales/zh-CN.json`
- Modify: `apps/web-ui/src/i18n/locales/en.json`
- Test: `apps/web-ui/src/__tests__/ai_catalog.test.ts`
- Test: `apps/web-ui/src/__tests__/home_redesign.test.ts`

**Interfaces:**
- Consumes: `AiConfig`, `AiModelEntry`, `AiProviderProfile`, `FetchedModelInfo`, `NormalizedAiConfig` from `apps/web-ui/src/lib/kilnApi.ts`.
- Produces:
  - `AI_PROVIDER_TEMPLATES: readonly AiProviderTemplate[]` — all 7 templates (`openai`, `anthropic`, `gemini`, `deepseek`, `openrouter`, `siliconflow`, `ollama`), each with `models: []`.
  - `createCustomProvider(existingIds: readonly string[], displayName?: string): AiProviderProfile` — starts with `models: []`.
  - `normalizeAiConfigForUi(ai: AiConfig | undefined): NormalizedAiConfig` — returns `providers: []`, `activeProviderId: ""`, `activeModelId: ""`, `model: ""`, `baseUrl: null` for undefined/empty configs; migrates legacy flat config with non-empty `model` or `baseUrl` into strictly 1 provider; never injects fallback models into empty `profile.models`.
  - `resolveActiveAiSelection(ai: AiConfig | undefined): { provider: AiProviderProfile | null; model: AiModelEntry | null; reasoningLevel: string | null }`.
  - `toggleFetchedModelInCatalog(existing: readonly AiModelEntry[], item: FetchedModelInfo): { models: AiModelEntry[]; added: boolean }` — pure helper: if `item.id` is absent, appends a new entry with default `inputs: { text: true, image: true }`, `reasoningEnabled: false`, `reasoningLevels: clone(DEFAULT_REASONING_LEVELS)` and returns `added: true`; if present, removes it and returns `added: false`.
  - `hasConfiguredAiKey(settings: Settings | null | undefined, configuredKeys: readonly string[]): boolean` — returns `false` if `!provider || !model || !model.id.trim()`; otherwise checks loopback or `configuredKeys.includes(provider.secretKeyName)`.
  - Aligned i18n keys under `aiSettings` (`emptyProvidersTitle`, `emptyProvidersDesc`, `emptyProvidersTemplatesLabel`, `emptyModelsHint`, `emptyModelsLoopbackHint`, `autoFetchingModels`, `fetchModelsCollapse`, `fetchModelsCount`, `fetchModelsRetry`) and `studioAssistant.modelSwitcher.emptyOption` / `companion.modelSwitcher.emptyOption`.

- [ ] **Step 1: Write failing Vitest tests in `ai_catalog.test.ts` and `home_redesign.test.ts`**

Add/update tests covering:
- All 7 `AI_PROVIDER_TEMPLATES` have `models: []`, and `createCustomProvider` starts with `models: []`.
- `normalizeAiConfigForUi(undefined)` and `normalizeAiConfigForUi({ provider: "openai_compatible", model: "", baseUrl: null, providers: [] })` both return `providers: []`, `activeProviderId: ""`, `activeModelId: ""`, `model: ""`, and `resolveActiveAiSelection(...)` returns `{ provider: null, model: null, reasoningLevel: null }`.
- Legacy flat `AiConfig` `{ provider: "anthropic", model: "claude-custom-test", baseUrl: "https://proxy.example.com" }` upgrades into strictly `1` provider (`anthropic`) containing `1` model (`claude-custom-test`).
- Provider with `models: []` keeps `models: []` through `normalizeAiConfigForUi` and `buildAiConfigUpdate` without injecting fallback models.
- `toggleFetchedModelInCatalog` appends on first toggle (`added: true`), preserves existing customized fields on other rows, and removes on second toggle (`added: false`).
- `hasConfiguredAiKey` returns `false` when `providers: []`, returns `false` when active provider has a saved API key (or Ollama loopback URL) but `models: []` (Review Focus #2), and returns `true` once a model is added.
- i18n test asserts all new `aiSettings`, `studioAssistant.modelSwitcher.emptyOption`, and `companion.modelSwitcher.emptyOption` keys exist and are non-empty in both `zh-CN.json` and `en.json` (and removes assertion for deleted `restoreDefaults`).

- [ ] **Step 2: Run Vitest to verify tests fail**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL on empty templates, empty default `normalizeAiConfigForUi`, `toggleFetchedModelInCatalog`, `hasConfiguredAiKey` empty-model check, and new i18n keys.

- [ ] **Step 3: Implement `aiCatalog.ts`, `homeView.ts`, and `zh-CN.json` / `en.json`**

1. In `apps/web-ui/src/lib/aiCatalog.ts`:
   - Set `models: []` on every template in `AI_PROVIDER_TEMPLATES` and in `createCustomProvider`.
   - Remove `createDefaultCoreProviders` and `restoreDefaultModelsForProvider`.
   - Update `normalizeAiConfigForUi` to mirror Rust Task 1 (`providers: []` when unconfigured; single-provider upgrade only when legacy flat `model` or `baseUrl` is non-empty; zero fallback model injection; empty `activeModelId`/`model` when active provider has 0 models).
   - Update `resolveActiveAiSelection` return type so `provider` and `model` are nullable (`AiProviderProfile | null`, `AiModelEntry | null`).
   - Export `toggleFetchedModelInCatalog(existing, item)`.
   - Keep `mergeFetchedModels` and `reorderModels` intact.
2. In `apps/web-ui/src/lib/homeView.ts`:
   - Update `hasConfiguredAiKey`: destructure `{ provider, model } = resolveActiveAiSelection(settings.ai)`; return `false` if `!provider || !model || !model.id.trim()`.
3. In `apps/web-ui/src/i18n/locales/zh-CN.json` and `en.json`:
   - Add the new keys symmetrically and remove obsolete `aiSettings.restoreDefaults` (update `aiSettings.fetchModels` label in zh-CN to `"获取可用模型"` and en to `"Fetch available models"` to match reference UX).

- [ ] **Step 4: Run Vitest to verify Task 2 tests pass**

Run: `pnpm --dir apps/web-ui exec vitest run src/__tests__/ai_catalog.test.ts src/__tests__/home_redesign.test.ts src/__tests__/i18n_and_validation.test.ts`
Expected: PASS (note `tsc --noEmit` across components completes after Tasks 3–4 update nullable consumers).

- [ ] **Step 5: Commit**

```bash
git add apps/web-ui/src/lib/aiCatalog.ts apps/web-ui/src/lib/homeView.ts apps/web-ui/src/i18n/locales/zh-CN.json apps/web-ui/src/i18n/locales/en.json apps/web-ui/src/__tests__/ai_catalog.test.ts apps/web-ui/src/__tests__/home_redesign.test.ts
git commit -m "feat(ui): 重构前端 AI 目录为默认零服务商零模型并补充就绪判定与词条"
```

---

### Task 3: `AiProviderForm.tsx` empty onboarding, dashed empty-model box, auto-fetch & instant-toggle picker

**Files:**
- Modify: `apps/web-ui/src/components/AiProviderForm.tsx`
- Test: `apps/web-ui/src/__tests__/ai_catalog.test.ts`

**Interfaces:**
- Consumes: `AI_PROVIDER_TEMPLATES`, `buildAiConfigUpdate`, `createCustomProvider`, `createProviderFromTemplate`, `normalizeAiConfigForUi`, `toggleFetchedModelInCatalog`, `isOpenAiLoopbackUrl`, `reorderModels` from `../lib/aiCatalog`; `fetchProviderModels` from `../lib/kilnApi`.
- Produces:
  - Pure exported helper `shouldAutoFetchModels(params: { hasDraftKey: boolean; hasSavedKey: boolean; protocol: AiProviderKind; baseUrl: string | null | undefined }): boolean` — returns `true` when credentials are available (non-empty draft key, saved key, or valid OpenAI-compatible loopback URL) and `baseUrl` (if provided) passes `isValidProviderBaseUrl`.
  - Updated `AiProviderForm` UI supporting 0..N providers and 0..N models with auto-fetch and instant-toggle picker.

- [ ] **Step 1: Write failing unit tests for `shouldAutoFetchModels` in `apps/web-ui/src/__tests__/ai_catalog.test.ts`**

Add tests asserting `shouldAutoFetchModels`:
- returns `false` when no draft key, no saved key, and non-loopback / empty `baseUrl`;
- returns `true` when `hasDraftKey` is true with empty or valid `baseUrl`;
- returns `false` when `hasDraftKey` is true but `baseUrl` is malformed (`"not-a-url"` or `"ftp://bad"`);
- returns `true` when `protocol === "openai_compatible"` and `baseUrl === "http://127.0.0.1:11434/v1"` with no keys;
- returns `false` when `protocol === "anthropic"` and `baseUrl === "http://127.0.0.1:8080"` with no keys.

- [ ] **Step 2: Run test to verify it fails**

Run: `pnpm --dir apps/web-ui exec vitest run src/__tests__/ai_catalog.test.ts`
Expected: FAIL because `shouldAutoFetchModels` is not exported yet.

- [ ] **Step 3: Refactor `AiProviderForm.tsx` to implement full Spec Section 3.3**

1. Export `shouldAutoFetchModels` (reusing `isValidProviderBaseUrl` and `isOpenAiLoopbackUrl`).
2. Support `providers.length === 0`:
   - `selectedProvider` is `UiProviderProfile | undefined`.
   - When `providers.length === 0`: render the clean empty-state onboarding card showing `aiSettings.emptyProvidersTitle`, `aiSettings.emptyProvidersDesc`, quick-add buttons for all 7 `AI_PROVIDER_TEMPLATES`, and `+ 自定义服务商`; keep the bottom Save button available when dirty (e.g., right after deleting the last saved provider!).
   - When adding the first provider (via template or custom): automatically set `activeProviderId = created.id`, `activeModelId = ""`, `activeModelUid = null`, `activeReasoningLevel = null`, `selectedProviderId = created.id`.
   - Allow deleting any provider even when `providers.length === 1`: remove `providers.length <= 1` guards in `handleConfirmDeleteProvider` and delete button JSX; when `remaining.length === 0`, clear `selectedProviderId`, `activeProviderId`, `activeModelId`, `activeModelUid`, `activeReasoningLevel`, cancel any pending auto-fetch timer, and still queue deletable `AI_PROVIDER_KEY_*` secrets for cleanup upon save.
3. Update `validateAllProviders()` & `handleSubmit()`:
   - Remove the `if (provider.models.length === 0)` validation error so empty model catalogs (and empty `providers: []`) save cleanly.
   - In `handleSubmit()`, when `plainProviders.length === 0`, save `buildAiConfigUpdate([], "", "", null)` cleanly and run queued orphan `AI_PROVIDER_KEY_*` secret deletions after `saveSettings` succeeds.
4. Update the Model section UI (matching user reference):
   - Remove `handleRestoreDefaultModels` and the `恢复默认模型` button.
   - Header: left shows `aiSettings.catalogTitle` + count; right shows `获取可用模型` button (`handleFetchModels`).
   - When `selectedProvider.models.length === 0`: render a dashed-border empty-state card (`border-dashed`) with `emptyModelsLoopbackHint` (for loopback) or `emptyModelsHint` (otherwise).
   - Allow deleting the last model in `handleDeleteModel` (remove `selectedProvider.models.length <= 1` guard and `disabled` on delete button; keep Pointer Events drag handle disabled when `models.length <= 1`).
   - Move the `+ 添加模型` button below the model list / empty-state box.
   - When adding the first model manually (`handleAddModel`) on the active provider and `!activeModelUid`, bind `activeModelUid = starter._uid` so typing its ID immediately keeps active model synced.
5. Implement debounced auto-fetch (600ms) + instant-toggle live picker (Review Focus #3 & #4):
   - Add `autoFetchTimerRef` and `lastAutoFetchSignatureRef` (cleared on unmount, `resetToken`, provider delete).
   - Trigger debounced (600ms) `fetchProviderModels` via `useEffect` whenever:
     - user enters/pastes a non-empty draft key for `selectedProvider` (or changes `baseUrl` while `shouldAutoFetchModels` is true), OR
     - user switches to / creates a provider with `models.length === 0` where `shouldAutoFetchModels` is true (e.g., Ollama loopback or already-saved key).
   - Deduplicate by a signature `${provider.id}|${protocol}|${baseUrl}|${draftKey}|${hasSavedKey}` so toggling models in the picker does NOT re-trigger network fetches!
   - Guard all async state updates with `mountedRef.current && seq === fetchSeqRef.current` AND cancel `autoFetchTimerRef` in `handleSelectProvider`, `handleConfirmDeleteProvider`, `resetToken` effect, manual `handleFetchModels`, and unmount.
   - Replace the old two-step checkbox + "Import" flow with **instant-toggle**: clicking a checkbox in the fetched models list calls `toggleFetchedModelInCatalog` immediately to add or remove that model in `selectedProvider.models` (preserving `_uid`s and customizations on untouched models; when the active provider had no active model and a model is added, auto-select it as active; when the active model is unchecked/removed, fall back to `remaining[0]` or `""`/`null`). Keep search filter and a clean `收起` (`fetchModelsCollapse`) button.

- [ ] **Step 4: Run Vitest to verify Task 3 tests pass**

Run: `pnpm --dir apps/web-ui exec vitest run src/__tests__/ai_catalog.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add apps/web-ui/src/components/AiProviderForm.tsx apps/web-ui/src/__tests__/ai_catalog.test.ts
git commit -m "feat(ui): 实现零服务商引导、空模型虚线框与填密自动实时拉取即勾即用"
```

---

### Task 4: Downstream null-safety (`StudioAssistantPanel.tsx`, `CompanionPanel.tsx`) & full verification

**Files:**
- Modify: `apps/web-ui/src/components/StudioAssistantPanel.tsx:525-655,875-940`
- Modify: `apps/web-ui/src/pages/CompanionPanel.tsx:540-650,1515-1585`
- Test: `apps/web-ui/src/__tests__/studio_assistant.test.ts`
- Test: `apps/web-ui/src/__tests__/companion.test.ts`

**Interfaces:**
- Consumes: `resolveActiveAiSelection` (`{ provider: AiProviderProfile | null; model: AiModelEntry | null; reasoningLevel: string | null }`) and `normalizeAiConfigForUi` from `../lib/aiCatalog`.
- Produces: Crash-free empty-provider and empty-model UI states in both `StudioAssistantPanel` and `CompanionPanel`.

- [ ] **Step 1: Add null-safety tests in `studio_assistant.test.ts` and `companion.test.ts`**

Add tests confirming:
- `resolveActiveAiSelection` on an empty `AiConfig` (`providers: []`) and on a provider with `models: []` returns `model: null` without throwing, and `hasConfiguredAiKey` returns `false` for both.
- Filtering providers with `p.models.length > 0` yields empty options list cleanly when no models exist.

- [ ] **Step 2: Update `StudioAssistantPanel.tsx` and `CompanionPanel.tsx`**

1. In `StudioAssistantPanel.tsx`:
   - Compute `providersWithModels = normalizedAi.providers.filter((p) => p.models.length > 0)` and `hasSelectableModels = providersWithModels.length > 0`.
   - Null-safe `activeReasoningValue`: guard with `activeModel && activeModel.reasoningEnabled && activeModel.reasoningLevels.length > 0`.
   - Model `<select>`: `disabled={isBusy || savingModel || !hasSelectableModels}`, `value={activeProvider && activeModel ? `${activeProvider.id}::${activeModel.id}` : ""}`; when `!hasSelectableModels`, render `<option value="">{t("studioAssistant.modelSwitcher.emptyOption")}</option>`; otherwise render `<optgroup>` only for `providersWithModels`.
   - In `handleModelSelectionChange`: ignore empty value or missing `::` separator.
   - In `handleReasoningLevelChange`: return early if `!currentNormalized.activeProviderId || !currentNormalized.activeModelId`.
2. In `CompanionPanel.tsx`:
   - Apply the exact same `providersWithModels` / `hasSelectableModels` handling to the model `<select>` using `t("companion.modelSwitcher.emptyOption")`.
   - Null-safe `visionBlocked = Boolean(activeModel && !activeModel.inputs.image && hasAttachedScreenshot)` and `activeModel?.displayName || activeModel?.id || ""`.
   - Null-safe `activeReasoningValue` and reasoning `<select>` guard (`activeModel && activeModel.reasoningEnabled && activeModel.reasoningLevels.length > 0`).
   - Guard `handleModelSelectionChange` and `handleReasoningLevelChange` identically.

- [ ] **Step 3: Run full test & build verification across frontend and Rust**

Run:
```powershell
pnpm --dir apps/web-ui test; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
pnpm --dir apps/web-ui build; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo test --workspace; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo build --bin appkilnd --bin appkiln-runner --bin appkiln-studio
```
Expected: All Vitest suites PASS, `tsc --noEmit && vite build` exits 0, all Rust workspace tests PASS, and all 3 binaries build with 0 warnings.

- [ ] **Step 4: Commit**

```bash
git add apps/web-ui/src/components/StudioAssistantPanel.tsx apps/web-ui/src/pages/CompanionPanel.tsx apps/web-ui/src/__tests__/studio_assistant.test.ts apps/web-ui/src/__tests__/companion.test.ts
git commit -m "fix(ui): 兼容主页 AI 助手与伴生面板的无服务商及无模型空态"
```
