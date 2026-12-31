# AppKiln Studio 主页与设置中心重构实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 AppKiln Studio 主窗口重构为「极简无框顶栏 + 单屏消费级启动台（全能命令框、真实图标应用卡、常驻精选工坊）+ 独立全屏 5 分组设置中心」，彻底移除开发期 M0/M1 工程面板痕迹并与 M5 动态柔光玻璃体系统一。

**Architecture:** 复用既有守护进程 RPC（通过 `getPillSummary` 获取应用真实图标、后台活跃装配任务与待审批条目，零后端协议破坏），将原 2,346 行的 `StudioDashboard.tsx` 拆分为纯逻辑层 `lib/homeView.ts` 与四个独立视图组件（`OmniCommandBar`、`AppCard`、`CuratedGallery`、`SettingsView`），并精简 `App.tsx` 无框顶栏，保留 `#kiln-stage-overlay`、独立伴生窗与灵动胶囊的所有既有契约。

**Tech Stack:** React 19, TypeScript 5.7, Tailwind CSS v4, Vitest 3, i18next, Tauri 2 WebView2, Modern Web Guidance (`popover="auto"` + CSS Anchor Positioning `@supports (position-area: block-end)`).

**Spec:** `docs/superpowers/specs/2027-01-01-studio-home-redesign-design.md`

## Global Constraints

- 所有 Git 提交必须遵循 `AGENTS.md` 规定的 **Conventional Commits + 中文主题** 格式（如 `feat(ui): ...`、`refactor(ui): ...`）。
- 严格保持 `apps/web-ui/src/i18n/locales/zh-CN.json` 与 `en.json` 键完全对齐、无空值。
- 零新增第三方 UI/图标依赖，所有图标由 `apps/web-ui/src/components/Icons.tsx` 内联 SVG 提供。
- 保持 Windows 10 1903+ / Windows 11 x64 Edge WebView2 完整兼容（含浅色/深色、`wallpaper_dynamic` / `warm_clay`、`prefers-reduced-motion` 与 `forced-colors`）。
- 不修改后端 Rust RPC 协议或 SQLite 表结构；保留 `/pill`、`/companion?standalone=true`、`OnboardingWizard` 与全部既有 `<StageOverlay>` 弹窗/抽屉契约。
- 主页任何显眼位置禁止残留 `M0`、`M1`、原始 `PID`、原始 `:port` 或卡片上的原始 `应用 ID: xxxxxxxx`。
- 所有命令在工作树 `D:\projects\Antigravity\AppKiln\.worktrees\m5-pill-tray-dynamic-glass` 下运行（Windows PowerShell 5.1 语法，用 `;` 而非 `&&`）。

## Review Focus

- **伴生审批无 `job_id`**：`getPillSummary().pending_approvals` 中 `source === "companion"` 的条目 `job_id` 为 `null`，点击主页待处理条必须调用 `openCompanionWindow(app_id)` 聚焦独立伴生窗，绝不可尝试打开无 `jobId` 的 `OnboardingDrawer`。
- **草稿应用筛选归属**：新装配完成但未点「固化安装」的应用处于 `state === "draft"`，必须归入 `ready`（已就绪）筛选分组而非被归类为 `pending`（待完成）或消失。
- **`.zip` 路径直导识别**：在全能命令框粘贴本地 `.zip` 路径（如 `C:\Downloads\demo.zip`）时必须识别为 `zip` 来源并用 `validateImportSource("zip", ...)` 校验，而不能误当 `local_dir`；同时恶意 Git 标志与非法路径必须内联拦截。
- **精选工坊失败/装配中配方不误标「已在库中」**：若配方匹配到库内 `state === "importing"` 的应用，有活跃任务时状态为 `assembling`（点击打开进度抽屉），无活跃任务时状态为 `incomplete`（点击原地重试），仅匹配 `draft | installed` 时才显示绿色「已在库中」。
- **首次初始化前无死锁**：`status?.kiln_root` 为 `null`（`OnboardingWizard` 或加载报错）时，不得展示需要 `KilnRoot` 的「⚙ 设置」入口，且顶栏必须保留临时语言切换器，同时不得调用 `listSecretKeys()`。

---

### Task 1: Pure Home View Helpers (`lib/homeView.ts`), Icons & Fluent Glass Styles

**Files:**
- Create: `apps/web-ui/src/lib/homeView.ts`
- Create: `apps/web-ui/src/__tests__/home_redesign.test.ts`
- Modify: `apps/web-ui/src/components/Icons.tsx`
- Modify: `apps/web-ui/src/index.css`

**Interfaces:**
- Consumes:
  - `apps/web-ui/src/lib/kilnApi.ts`: `AppRecord`, `CuratedRecipeInfo`, `ImportValidationError`, `OnboardingJobSnapshot`, `PillPendingApproval`, `RecipeCategory`, `Settings`, `AI_PROVIDER_SECRET_KEYS`, `validateImportSource`
  - `apps/web-ui/src/lib/theme.ts`: `classifyOmniInput`
- Produces:
  - `apps/web-ui/src/lib/homeView.ts`:
    - `export type AppFilterTab = "all" | "running" | "ready" | "pending";`
    - `export type SettingsSection = "general" | "ai" | "appearance" | "runtimes" | "advanced";`
    - `export type HomeOmniAction = { kind: "empty" } | { kind: "search"; query: string } | { kind: "git"; url: string; error: ImportValidationError } | { kind: "local_dir"; path: string; error: ImportValidationError } | { kind: "zip"; path: string; error: ImportValidationError };`
    - `export type RecipeLibraryMatch = { status: "available" } | { status: "in_library"; app: AppRecord } | { status: "assembling"; app: AppRecord; jobId: string } | { status: "incomplete"; app: AppRecord };`
    - `export interface PendingBannerItem { id: string; kind: "onboarding_approval" | "companion_approval" | "onboarding_job"; appId: string; appName: string; jobId: string | null; label: string; }`
    - `export interface AppFilterCounts { all: number; running: number; ready: number; pending: number; }`
    - `export function classifyHomeOmniAction(raw: string): HomeOmniAction`
    - `export function computeAppFilterCounts(apps: readonly AppRecord[], runningSet: ReadonlySet<string>): AppFilterCounts`
    - `export function filterAppsByTabAndQuery(apps: readonly AppRecord[], runningSet: ReadonlySet<string>, filter: AppFilterTab, query: string): AppRecord[]`
    - `export function filterRecipesByCategoryAndQuery(recipes: readonly CuratedRecipeInfo[], category: RecipeCategory | "all", query: string): CuratedRecipeInfo[]`
    - `export function matchRecipeToLibrary(recipe: CuratedRecipeInfo, apps: readonly AppRecord[], activeJobsByApp: Readonly<Record<string, string>>): RecipeLibraryMatch`
    - `export function buildPendingBannerItems(approvals: readonly PillPendingApproval[], activeJobs: readonly OnboardingJobSnapshot[], apps: readonly AppRecord[]): PendingBannerItem[]`
    - `export function hasConfiguredAiKey(settings: Settings | null, configuredKeys: readonly string[]): boolean`
  - `apps/web-ui/src/components/Icons.tsx`: `SearchIcon`, `MoreHorizontalIcon`, `ArrowLeftIcon`, `PaletteIcon`, `SlidersIcon`, `CpuIcon`, `ActivityIcon`
  - `apps/web-ui/src/index.css`: `.kiln-surface-elevated`, `.kiln-omni-shell`, `.kiln-app-icon-frame`, `.kiln-overflow-panel`, `.kiln-card-pulse`

- [ ] **Step 1: Write failing unit tests in `apps/web-ui/src/__tests__/home_redesign.test.ts`**

Cover all 7 exported helpers and every Review Focus case:
- `classifyHomeOmniAction`: empty, search term, valid HTTPS Git URL, malicious `--upload-pack` Git flag error, valid Windows folder (`D:\projects\demo` -> `local_dir`), Windows `.zip` path (`C:\Downloads\app.ZIP` -> `zip` with `error: null`), invalid `.zip` path with illegal chars (`C:\bad<dir>\a.zip` -> `zip` with error).
- `computeAppFilterCounts` & `filterAppsByTabAndQuery`: verifies `draft` + `installed` belong to `ready`, `importing` + `uninstalling` belong to `pending`, `running` matches `runningSet`, and case-insensitive substring matching on `app.name` and `app.id`.
- `filterRecipesByCategoryAndQuery`: matches `name_zh`, `name_en`, `description_zh`, `description_en`, and `stack` entries alongside category filter.
- `matchRecipeToLibrary`: `draft` / `installed` match -> `in_library`; `importing` with active job -> `assembling`; `importing` without active job -> `incomplete`; `uninstalling` ignored -> `available`.
- `buildPendingBannerItems`: sorts approvals before jobs, maps `source: "companion"` (`job_id: null`) to `kind: "companion_approval"` with `jobId: null`, maps `source: "onboarding"` to `kind: "onboarding_approval"` with `jobId`, and deduplicates active jobs that already have a pending onboarding approval.
- `hasConfiguredAiKey`: checks `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY` matching `settings.ai.provider`, returns `false` when `settings` is `null` or key absent.

- [ ] **Step 2: Run tests to verify they fail**

Run: `pnpm --dir apps/web-ui test -- src/__tests__/home_redesign.test.ts`
Expected: FAIL because `../lib/homeView` does not exist yet.

- [ ] **Step 3: Implement `apps/web-ui/src/lib/homeView.ts`**

Implement the exact exported types and functions listed in Interfaces, reusing `classifyOmniInput`, `validateImportSource`, and `AI_PROVIDER_SECRET_KEYS`. Normalize names by trimming + lowercasing when matching recipes (`recipe.name_en` or `recipe.name_zh` against `app.name`), preferring `installed` > `draft` > `importing` if multiple sandboxes share a name.

- [ ] **Step 4: Add minimal SVG icons in `apps/web-ui/src/components/Icons.tsx` and Fluent Glass surface classes in `apps/web-ui/src/index.css`**

- In `Icons.tsx`: append `SearchIcon`, `MoreHorizontalIcon`, `ArrowLeftIcon`, `PaletteIcon`, `SlidersIcon`, `CpuIcon`, `ActivityIcon` matching existing `viewBox="0 0 20 20"`, `aria-hidden="true"`, `stroke="currentColor"` style.
- In `index.css`: add `.kiln-surface-elevated`, `.kiln-omni-shell`, `.kiln-app-icon-frame`, `.kiln-card-pulse` highlight keyframe, and `.kiln-overflow-panel` using `popover="auto"` styling + `@supports (position-area: block-end)` (`inset: auto; margin: 0; position-area: block-end span-inline-start; position-try-fallbacks: flip-block, flip-inline, flip-block flip-inline;`) with `@media (prefers-reduced-motion: no-preference)` transitions and `@media (forced-colors: active)` overrides.

- [ ] **Step 5: Run tests and typecheck to verify Task 1 passes**

Run: `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui typecheck`
Expected: All unit tests pass (53 existing + new `home_redesign.test.ts` tests), `tsc --noEmit` exits 0.

- [ ] **Step 6: Commit Task 1**

```powershell
git add apps/web-ui/src/lib/homeView.ts apps/web-ui/src/__tests__/home_redesign.test.ts apps/web-ui/src/components/Icons.tsx apps/web-ui/src/index.css
git commit -m "feat(ui): 新增主页视图纯逻辑模块、图标与柔光玻璃样式类"
```

---

### Task 2: Bilingual Copy Cleanup & Home Components (`OmniCommandBar`, `AppCard`, `CuratedGallery`)

**Files:**
- Modify: `apps/web-ui/src/i18n/locales/zh-CN.json`
- Modify: `apps/web-ui/src/i18n/locales/en.json`
- Create: `apps/web-ui/src/components/OmniCommandBar.tsx`
- Create: `apps/web-ui/src/components/AppCard.tsx`
- Create: `apps/web-ui/src/components/CuratedGallery.tsx`

**Interfaces:**
- Consumes:
  - Task 1 `apps/web-ui/src/lib/homeView.ts` (`AppFilterTab`, `HomeOmniAction`, `RecipeLibraryMatch`, `classifyHomeOmniAction`)
  - Task 1 `Icons.tsx` & `index.css` classes
  - `apps/web-ui/src/lib/kilnApi.ts`: `AppRecord`, `CuratedRecipeInfo`, `RecipeCategory`, `formatBytes`
- Produces:
  - `OmniCommandBar`:
    ```ts
    export interface OmniCommandBarProps {
      value: string;
      onChange: (next: string) => void;
      submitting: boolean;
      elapsedSec: number;
      error: string | null;
      onSubmitImport: (action: Extract<HomeOmniAction, { kind: "git" | "local_dir" | "zip" }>) => void;
      onOpenImportModal: () => void;
    }
    ```
  - `AppCard`:
    ```ts
    export interface AppCardProps {
      app: AppRecord;
      iconDataUrl?: string | null;
      sizeBytes?: number | null;
      isRunning: boolean;
      isBusy: boolean;
      highlighted?: boolean;
      activeJobId?: string;
      viewJobId?: string;
      lastPhase?: OnboardingPhase["phase"];
      onLaunch: (app: AppRecord) => void;
      onStop: (app: AppRecord) => void;
      onCustomize: (app: AppRecord) => void;
      onLaunchAndCustomize: (app: AppRecord) => void;
      onInstall: (app: AppRecord) => void;
      onManageShortcuts: (app: AppRecord) => void;
      onOpenProgress: (jobId: string, appId: string) => void;
      onRetryOnboarding: (appId: string) => void;
      onOpenLogs: (app: AppRecord) => void;
      onOpenSecrets: (app: AppRecord) => void;
      onUninstall: (app: AppRecord) => void;
    }
    ```
  - `CuratedGallery`:
    ```ts
    export interface CuratedGalleryProps {
      recipes: readonly CuratedRecipeInfo[];
      loading: boolean;
      error: string | null;
      category: RecipeCategory | "all";
      query: string;
      installingRecipeId: string | null;
      apps: readonly AppRecord[];
      activeJobsByApp: Readonly<Record<string, string>>;
      onCategoryChange: (next: RecipeCategory | "all") => void;
      onRetryLoad: () => void;
      onInstallRecipe: (recipe: CuratedRecipeInfo) => void;
      onFocusLibraryApp: (app: AppRecord) => void;
      onOpenProgress: (jobId: string, appId: string) => void;
      onRetryOnboarding: (appId: string) => void;
    }
    ```

- [ ] **Step 1: Update `zh-CN.json` and `en.json` with strictly aligned `home.*` and `settings.*` keys and remove M0/M1 jargon**

- Keep all existing keys that tests or preserved components (`OnboardingWizard`, `ImportModal`, `OnboardingDrawer`, `DiskSaverPanel`, `PillView`, `CompanionPanel`, `InstallAppModal`, `UninstallAppDialog`, `AppSecretsModal`, `AiSettingsModal`) rely on.
- Update `dashboard.verifyCard` badge/title copy to remove `M0` (`沙盒环境自检` / `Sandbox Self-Check`).
- Add complete `home.*` keys (omni bar placeholder/actions/status, filter tabs `all`/`running`/`ready`/`pending`, pending banner labels, card overflow menu items including `launchAndCustomize` and `copyAppId` / `copiedAppId`, curated gallery header & status buttons `inLibrary`/`assembling`/`resumeSetup`/`oneClickInstall`, empty & no-match states) and `settings.*` keys (page title, back button, 5 nav section titles & subtitles, AI unconfigured dot aria label) identically in both `zh-CN.json` and `en.json`.

- [ ] **Step 2: Run i18n parity test suite to confirm zero missing or mismatched keys**

Run: `pnpm --dir apps/web-ui test -- src/__tests__/i18n_and_validation.test.ts src/__tests__/m5_pill_and_theme.test.ts`
Expected: PASS (0 key mismatches).

- [ ] **Step 3: Create `apps/web-ui/src/components/OmniCommandBar.tsx`**

Render the `.kiln-omni-shell` bar with adaptive leading icon (`SearchIcon` / `GlobeIcon` / `FolderIcon` / `ArchiveIcon`), clear `×` button when non-empty, inline primary "直导装配 / Import" button when classified as `git` / `local_dir` / `zip` (Enter triggers `onSubmitImport` if `error === null`), elapsed-seconds spinner banner while `submitting`, inline validation/submit error slot below the bar, and adjacent `+ 导入源码` button opening `ImportModal`.

- [ ] **Step 4: Create `apps/web-ui/src/components/AppCard.tsx`**

Render the elevated Fluent card (`data-app-card-id={app.id}`):
- Top row: 48×48px `.kiln-app-icon-frame` rendering `<img>` when `iconDataUrl` exists or crisp initial-letter fallback badge, with green breathing indicator dot when `isRunning`; app name (`truncate` + `title`) and compact single-line metadata (kind + state badge + storage size; NO raw App ID or proxy URL); right-aligned `⋯` trigger button with `popovertarget={menuId}` (no `aria-haspopup` / `role="menu"` per Modern Web Guidance button-group popover distinction) + immediately following `<div id={menuId} popover="auto" className="kiln-overflow-panel">`.
- Overflow panel actions (clicking any item closes the popover via `hidePopover()`):
  - Stopped ready (`draft | installed`): `启动并 AI 改造`
  - `installed`: `管理快捷方式`; `draft`: `固化安装到桌面`
  - Always (unless uninstalling): `查看日志`, `密钥 / BYOK`
  - Info row: click to copy `app.id` (shows `已复制` feedback briefly)
  - `<hr aria-hidden="true">` + danger button `彻底卸载（零残留）`
- Bottom action row (max 2 primary buttons + optional compact stop icon button):
  - Running: primary `打开窗口 / 聚焦窗口`, accent-soft `AI 改造`, compact icon-only `■ 停止` button (`aria-label` + `title`)
  - Installed & stopped: primary `启动`
  - Draft & stopped: primary `启动` + accent-outline `固化安装`
  - Active importing: primary `查看进度`
  - Incomplete importing: primary `重试装配` + optional secondary `查看进度`
  - Uninstalling: disabled status button

- [ ] **Step 5: Create `apps/web-ui/src/components/CuratedGallery.tsx`**

Render category filter pills (`all`, `frontend_tool`, `local_fullstack`, `ai_web`, `python_gui`), recipe grid using `filterRecipesByCategoryAndQuery` + `matchRecipeToLibrary`, displaying localized name, kind + license badge, 2-line description, compact capability badges (`staticBuild` / `byok` / `apiKeyRequired`), and contextual CTA (`✓ 已在库中` -> `onFocusLibraryApp`, `装配中…` -> `onOpenProgress`, `继续装配` -> `onRetryOnboarding`, `＋ 一键装配` -> `onInstallRecipe`).

- [ ] **Step 6: Run tests and typecheck**

Run: `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui typecheck`
Expected: PASS, 0 TypeScript errors.

- [ ] **Step 7: Commit Task 2**

```powershell
git add apps/web-ui/src/i18n/locales/zh-CN.json apps/web-ui/src/i18n/locales/en.json apps/web-ui/src/components/OmniCommandBar.tsx apps/web-ui/src/components/AppCard.tsx apps/web-ui/src/components/CuratedGallery.tsx
git commit -m "feat(ui): 新增全能命令框、真实图标应用卡片与精选工坊组件"
```

---

### Task 3: Full-Screen Split Settings Center (`SettingsView.tsx`)

**Files:**
- Create: `apps/web-ui/src/components/SettingsView.tsx`

**Interfaces:**
- Consumes:
  - Task 1 `SettingsSection`, `hasConfiguredAiKey`
  - `apps/web-ui/src/components/DiskSaverPanel.tsx`
  - `apps/web-ui/src/lib/kilnApi.ts`: `DaemonStatus`, `LaunchDemoResult`, `MirrorPreset`, `PillStateSnapshot`, `RuntimeKind`, `RuntimeStatus`, `Settings`, `StorageBreakdown`, `ThemeMode`, `ThemeTokensResponse`, `AI_OPENAI_PRESETS`, `AI_PROVIDER_DEFAULT_BASE_URLS`, `AI_PROVIDER_SECRET_KEYS`, `getDefaultModelForProvider`, `listSecretKeys`, `saveByokSecret`, `saveSettings`, `pickFolder`, `setAutostart`, `refreshWallpaperTheme`, `ensureRuntime`, `launchM0DemoWindow`
  - `apps/web-ui/src/lib/theme.ts`: `PILL_HOTKEY_PRESETS`
  - `apps/web-ui/src/i18n`: `SupportedLocale`
- Produces:
  - `SettingsView`:
    ```ts
    export interface SettingsViewProps {
      activeSection: SettingsSection;
      onSelectSection: (section: SettingsSection) => void;
      status: DaemonStatus;
      settings: Settings;
      runtimes: RuntimeStatus[];
      storageUsage: StorageBreakdown | null;
      storageLoading: boolean;
      storageError: string | null;
      themePreview: ThemeTokensResponse | null;
      pillState: PillStateSnapshot | null;
      configuredSecretKeys: readonly string[];
      currentLocale: SupportedLocale;
      onLanguageSwitch: (nextLang: SupportedLocale) => Promise<void>;
      onSettingsChange: (next: Settings) => void;
      onSecretKeysChange: (keys: string[]) => void;
      onThemePreviewChange: (next: ThemeTokensResponse) => void;
      onRefreshAll: () => void;
      onRefreshStorage: () => void;
    }
    ```

- [ ] **Step 1: Create `apps/web-ui/src/components/SettingsView.tsx`**

Implement a full-height two-pane desktop settings shell (`flex h-full min-h-0`) fitting cleanly inside `#kiln-main-content` without double scrollbars:
- Left navigation rail (`w-52 sm:w-56 shrink-0 border-r p-3`) with 5 `<button aria-current={active ? "page" : undefined}>` entries (`general`, `ai`, `appearance`, `runtimes`, `advanced`), showing a warm amber dot on `ai` whenever `!hasConfiguredAiKey(settings, configuredSecretKeys)`.
- Right scrollable content pane (`.kiln-scroll min-h-0 flex-1 overflow-y-auto px-6 py-6 sm:px-8`) containing clean `.kiln-surface-elevated` cards for the selected section:
  1. `general`: Interface language segmented buttons (`zh-CN` / `en`), App download directory (`pickFolder` + save + reset), Mirror preset (`global` / `china` / `custom`) + system proxy inheritance toggle.
  2. `ai`: Full inline AI provider radio cards (`openai_compatible`, `anthropic`, `gemini`), OpenAI-compatible presets, Base URL, Model, DPAPI API Key input with visibility toggle, security hint, save feedback, and calling `onSecretKeysChange` on save.
  3. `appearance`: Theme mode (`wallpaper_dynamic` / `warm_clay`), wallpaper resample button + color swatches + Win11/Win10 backdrop badge, Pill enabled / auto-hide / global hotkey presets + conflict alert, sandbox micro-border switch & `1px`/`2px` toggle, autostart switch, auto-tile companion switch.
  4. `runtimes`: 4 portable runtime cards (`uv`, `node`, `pnpm`, `min_git`) with one-click install + embedded `DiskSaverPanel`.
  5. `advanced`: Daemon health KPI card (PID, active clients, running apps, idle policy), Local Gateway & PAC URL with copy button, KilnRoot path with copy button, and renamed "Sandbox Self-Check" verification card (zero `M0` text).

- [ ] **Step 2: Run typecheck and tests**

Run: `pnpm --dir apps/web-ui typecheck; pnpm --dir apps/web-ui test`
Expected: PASS, 0 TypeScript errors.

- [ ] **Step 3: Commit Task 3**

```powershell
git add apps/web-ui/src/components/SettingsView.tsx
git commit -m "feat(ui): 新增五分组全屏设置中心视图"
```

---

### Task 4: Rewire `App.tsx` Minimal Header & Refactored `StudioDashboard.tsx` + Full Verification

**Files:**
- Modify: `apps/web-ui/src/App.tsx`
- Modify: `apps/web-ui/src/pages/StudioDashboard.tsx`

**Interfaces:**
- Consumes:
  - Task 1 `lib/homeView.ts`
  - Task 2 `OmniCommandBar`, `AppCard`, `CuratedGallery`
  - Task 3 `SettingsView`
  - Existing overlays (`ImportModal`, `OnboardingDrawer`, `AppSecretsModal`, `AiSettingsModal`, `InstallAppModal`, `UninstallAppDialog`, `StageOverlay`)
- Produces:
  - Clean `StudioDashboardProps` wiring `viewMode: "home" | "settings"`, `settingsSection`, `onViewModeChange`, `onSettingsSectionChange`, `currentLocale`, `onLanguageSwitch`, `configuredSecretKeys`, `onSecretKeysChange`.

- [ ] **Step 1: Update `apps/web-ui/src/App.tsx`**

- Keep `/pill` and `/companion?standalone=true` routes 100% untouched.
- Retire non-standalone `/companion` selector view (normalize to Studio Home).
- Add Studio view state: `studioView: "home" | "settings"` and `settingsSection: SettingsSection`, plus `configuredSecretKeys: string[]` fetched via `listSecretKeys()` ONLY when `inDesktop && Boolean(status?.kiln_root)` (zero pre-init daemon errors!).
- Streamline frameless `<header>`:
  - Home mode: `KilnMark` (28px) + `AppKiln · 软陶` on the left.
  - Settings mode: `← 返回主页` button + vertical divider + `设置中心` title on the left.
  - Right controls:
    - When `!status?.kiln_root` (during `OnboardingWizard` or error state): show compact `中文 / English` switcher and hide `⚙ 设置`.
    - When `status?.kiln_root` and `studioView === "home"`: show sleek `⚙ 设置` button with warm amber dot when `!hasConfiguredAiKey(settings, configuredSecretKeys)`.
    - Always in desktop runtime: separator + `—`, `□`, `×` window controls.
- Support `Escape` key in Settings mode to return to Home when no `#kiln-stage-overlay` overlay is open (`stageOverlayStack.isEmpty()`).
- Ensure `#kiln-main-content` switches between `overflow-y-auto` (Home / Wizard) and `overflow-hidden` (SettingsView, which owns its own right-pane scroll container so the left rail stays pinned!).

- [ ] **Step 2: Refactor `apps/web-ui/src/pages/StudioDashboard.tsx`**

Replace the old 2,346-line monolith with a crisp orchestrator (~500–650 lines):
- Fetch `listApps()`, `getStorageUsage()`, `listRecipes()`, `getPillSummary()` (for real `icon_data_url` map, `active_jobs`, `pending_approvals`), `getThemeTokens()`, and `getPillState()`.
- Keep polling every 2s while any app is running, importing, or has active jobs/approvals (refreshing `getPillSummary()` alongside `listApps()` so icons, running dots, and pending banners update live!).
- Handle Tauri deep-link actions (`kiln://studio-action` & `takePendingStudioAction`):
  - `"open-settings"` → switch to `SettingsView` with `settingsSection = "appearance"`.
  - `"open-recipes"` → switch to Home and smoothly scroll `#curated-gallery` into view.
  - `"open-import"` → switch to Home and open `ImportModal`.
- Render Home stage:
  - `OmniCommandBar` (supports live search + Git URL / local dir / `.zip` direct import opening `OnboardingDrawer`).
  - Conditional Pending Banner (`buildPendingBannerItems`): clicking `onboarding_approval` / `onboarding_job` opens `OnboardingDrawer(jobId, appId)`; clicking `companion_approval` calls `openCompanionWindow(appId)`.
  - App Library section header (`我的应用` + count + `全部 / 运行中 / 已就绪 / 待完成` filter pills + clickable storage badge jumping to `SettingsView("runtimes")` + subtle refresh icon button) + responsive `AppCard` grid.
  - `CuratedGallery` section (`#curated-gallery`) with `onFocusLibraryApp` clearing active filters/search, scrolling to `[data-app-card-id="..."]`, and pulsing highlight for 1.5s.
- Render `SettingsView` when `viewMode === "settings"`.
- Preserve all `<StageOverlay>` modals & drawers (`ImportModal`, `OnboardingDrawer`, `AppSecretsModal`, `AiSettingsModal`, `InstallAppModal`, `UninstallAppDialog`, and Logs modal), updating `configuredSecretKeys` whenever `AiSettingsModal` or `SettingsView` saves.

- [ ] **Step 3: Run full frontend tests, TypeScript/Vite build, and Rust Studio build**

Run:
```powershell
pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build; cargo build --bin appkiln-studio
```
Expected: All Vitest tests pass (0 failures), `tsc --noEmit && vite build` succeeds, `cargo build --bin appkiln-studio` compiles cleanly with 0 warnings.

- [ ] **Step 4: Commit Task 4**

```powershell
git add apps/web-ui/src/App.tsx apps/web-ui/src/pages/StudioDashboard.tsx
git commit -m "feat(studio): 重构消费级主页启动台与极简无框顶栏架构"
```
