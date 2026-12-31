# AppKiln M4: 标杆配方回归、双语文档完善与 v0.1 NSIS 安装包构建 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver AppKiln v0.1's release-ready M4 milestone: a curated catalog of 7 permissive-licensed open-source app recipes (`recipes/curated/`) with `ImportSource::Recipe` and bilingual Studio UI gallery; a deterministic full-matrix M4 benchmark regression suite covering all 8 archetypes plus Chinese-username `bootstrap.json`, 125%/150% DPI scaling, cross-restart `localStorage`, BYOK proxy isolation, and China mirror/offline resilience; graceful `appkiln-launcher --shutdown-daemon` + zero-admin Tauri v2 NSIS installer packaging (`scripts/build-nsis.ps1` + `tauri.bundle.conf.json` + `nsis/hooks.nsh`); complete bilingual v0.1 documentation and Apache-2.0 release notices; and live Windows 11 NSIS build, silent install, smoke-test, and uninstall verification.

**Architecture:** Curated recipes are stored as declarative metadata (`recipes/curated/catalog.json`) plus verified per-recipe `kiln.manifest.json` overlays embedded in `crates/kiln-agent` (zero runtime filesystem drift), exposed via `list_recipes` and `import_source(source_type="recipe")` across `appkilnd`, `appkiln-studio`, and `apps/web-ui` (`ImportModal.tsx`). Automated M4 benchmark regression lives in `apps/appkilnd/tests/m4_release_regression.rs` using local deterministic fixtures (zero live GitHub dependency) so every Spec §7 acceptance requirement runs cleanly in CI and offline environments. NSIS packaging keeps `bundle.externalBin` strictly inside `apps/appkiln-studio/tauri.bundle.conf.json` (so everyday `cargo check`/`cargo test` never break when sidecars aren't staged), while `apps/appkiln-studio/nsis/hooks.nsh` invokes `$INSTDIR\appkiln-launcher.exe --shutdown-daemon --no-ui` during install/upgrade/uninstall so `appkilnd.exe` releases file handles and SQLite WAL cleanly.

**Tech Stack:** Rust (`x86_64-pc-windows-msvc`, Tokio, Rusqlite, `kiln-*` workspace crates), Tauri v2 + `@tauri-apps/cli` 2.13 (NSIS `currentUser` LZMA bundler), React 19 + TypeScript + Vite + Tailwind CSS v4 + `i18next`, PowerShell 5.1 packaging scripts, Windows 10 1903+ / Windows 11 Home Edition.

**Spec:** `docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md`

## Global Constraints

- Target OS: Windows 10 1903+ / Windows 11 x64, full Windows Home Edition compatibility, zero administrator privileges required (`bundle.windows.nsis.installMode = "currentUser"`, never `perMachine`).
- Zero kernel drivers, zero DLL injection, zero global API hooks.
- License: `Apache-2.0`; every curated open-source recipe MUST carry a permissive license (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, or `ISC`) and require zero local C/C++/Rust/MSVC/`node-gyp` compilation and zero Docker services.
- UI i18n in `apps/web-ui/src/i18n/locales/{zh-CN,en}.json` MUST maintain strict key parity; all documentation and installer language support (`SimpChinese`, `English`) must be bilingual.
- Strip optional leading UTF-8 BOM (`\u{feff}`) whenever reading external or user JSON files (`catalog.json`, `kiln.manifest.json`, `settings.json`, `bootstrap.json`).
- Keep everyday `cargo check --workspace` and `cargo test --workspace` green on a clean checkout without pre-staging sidecars (`externalBin` lives ONLY in `apps/appkiln-studio/tauri.bundle.conf.json`, and `apps/appkiln-studio/bin/` is gitignored).
- Never pollute the host's real Desktop, Start Menu, `%LOCALAPPDATA%\AppKiln`, or `%LOCALAPPDATA%\AppKiln Studio` during automated tests or E2E verification — always use isolated temp directories and silent `/D=<temp>` install targets, cleaning them up on completion.
- Git commits (main agent and all subagents) MUST follow Conventional Commits + Chinese subject per `AGENTS.md`: `<type>(<scope>): <中文简明描述>` (technical nouns/identifiers may remain English).

## Review Focus

1. **Curated recipe manifest security, permissive-license integrity & BOM/symlink defense** (pinned in Task 1): Every embedded recipe in `recipes/curated/` must validate against `KilnManifest`, contain zero `PROTECTED_MANIFEST_ENV_KEYS` in `setup`/`start.env`, use an approved permissive SPDX license and `https://github.com/...` URL, parse cleanly even with leading UTF-8 BOM, and still enforce `ensure_no_reparse_or_escape` on cloned repositories before seeding `kiln.manifest.json`.
2. **Chinese-character Windows username `%LOCALAPPDATA%` vs pure-ASCII `KilnRoot`** (pinned in Task 3): When `%LOCALAPPDATA%` contains Chinese characters (e.g. `...\测试用户\AppData\Local\AppKiln\bootstrap.json`) pointing to a valid pure-ASCII `KilnRoot`, `appkilnd` MUST load `bootstrap.json` and run apps cleanly; meanwhile `set_kiln_root` and `KilnRoot::validate_path` MUST reject non-ASCII/Chinese `KilnRoot` paths without corrupting daemon state.
3. **Cross-restart `localStorage` persistence, BYOK proxy zero-leakage & China mirror/offline resilience** (pinned in Task 3): WebView2 on `http://<app-id>.kiln.local/` must preserve `localStorage` across a full gateway/daemon restart onto a different port; BYOK-enabled AI apps must authenticate via revocable `kiln-tok-*` tokens without ever exposing the global API key in sandbox files, env, or logs (and receive `401` after revocation); `MirrorPreset::China` must inject all mirror env vars + `github_proxy_prefix`, and offline/unreachable downloads or clones must fail cleanly with zero partial runtime installs or orphan sandboxes.
4. **Zero-lock NSIS upgrade/uninstall (`--shutdown-daemon`) & non-breaking dev builds** (pinned in Task 4): `appkiln-launcher.exe --shutdown-daemon --no-ui` MUST connect without ever spawning `appkilnd.exe`, cleanly invoke `shutdown` RPC and wait briefly for exit when a daemon is running, and exit `0` when no daemon is running; `bundle.externalBin` MUST live only in `tauri.bundle.conf.json` so `cargo check`/`cargo test` stay green without staged binaries.
5. **NSIS per-user non-admin layout & installed-binary smoke test** (pinned in Task 5): Building with `scripts/build-nsis.ps1` produces a verified `*-setup.exe` + `SHA256SUMS.txt`; silent non-admin install (`/S /D=<temp>`) places `appkiln-studio.exe`, `appkilnd.exe`, `appkiln-runner.exe`, `appkiln-launcher.exe`, `shims\python\sitecustomize.py`, and `uninstall.exe` together so installed `appkiln-launcher.exe` cold-spawns installed `appkilnd.exe`, copies bundled `sitecustomize.py` into `KilnRoot`, shuts down cleanly via `--shutdown-daemon`, and uninstalls cleanly via `uninstall.exe /S` with zero lingering processes.

---

## File Map

```text
AppKiln/
├── .gitignore                                           # Ignore apps/appkiln-studio/bin/ (staged NSIS sidecars)
├── package.json                                         # Add "bundle:nsis" script invoking scripts/build-nsis.ps1
├── LICENSE                                              # Apache-2.0 (existing, verified)
├── NOTICE                                               # New Apache-2.0 attribution notice
├── CHANGELOG.md                                         # New v0.1.0 release notes (M0–M4)
├── CONTRIBUTING.md                                      # New bilingual (ZH/EN) contributor & recipe guide
├── README.md                                            # Updated ZH README for v0.1 release (Quick Start, Recipes, NSIS, Docs)
├── README.en.md                                         # Updated EN README aligned with README.md
├── docs/
│   └── manifest-schema.md                               # Bilingual kiln.manifest.json v1 schema & curated recipe authoring guide
├── recipes/
│   └── curated/
│       ├── catalog.json                                 # 7 verified permissive-licensed open-source recipes metadata
│       ├── omni-tools/kiln.manifest.json                # MIT — Vite + React + TS utility suite (static build supported)
│       ├── mermaid-live-editor/kiln.manifest.json       # MIT — Svelte + Vite diagram editor (static build supported)
│       ├── excalidraw/kiln.manifest.json                # MIT — React + Vite whiteboard (local browser persistence)
│       ├── flatnotes/kiln.manifest.json                 # MIT — FastAPI + Vue local Markdown notes (userdataPaths)
│       ├── nextchat/kiln.manifest.json                  # MIT — Next.js AI chat (OPENAI_API_KEY + supportsByokProxy)
│       ├── streamlit-llm-examples/kiln.manifest.json    # Apache-2.0 — Streamlit AI demos (OPENAI_API_KEY + supportsByokProxy)
│       └── customtkinter-showcase/kiln.manifest.json    # MIT — Python CustomTkinter desktop GUI (Tier 1.5 Native GUI)
├── scripts/
│   └── build-nsis.ps1                                   # Reproducible Windows NSIS release build + sidecar staging + SHA256SUMS.txt
├── crates/
│   └── kiln-agent/
│       ├── src/
│       │   ├── lib.rs                                   # Export CuratedRecipeInfo, list_curated_recipes, find_curated_recipe
│       │   ├── recipes.rs                               # Embedded catalog loader, BOM strip, manifest/license/env validation
│       │   └── importer.rs                              # + ImportSource::Recipe { recipe_id }, clone + recipe manifest overlay seeding
│       └── tests/
│           └── curated_recipes.rs                       # Catalog integrity, permissive license, protected-env, BOM & local-git recipe import tests
├── apps/
│   ├── appkiln-launcher/
│   │   ├── src/main.rs                                  # + LaunchMode::ShutdownDaemon (`--shutdown-daemon`), never spawns daemon, exits 0 if absent
│   │   └── tests/launcher_dispatch.rs                   # + Tests for --shutdown-daemon (stops running daemon cleanly; exits 0 when absent)
│   ├── appkilnd/
│   │   ├── src/daemon.rs                                # + `list_recipes` RPC & `source_type == "recipe"` in `parse_import_source`
│   │   └── tests/
│   │       └── m4_release_regression.rs                 # Full M4 Spec §7 benchmark matrix (8 archetypes, ZH username, DPI, localStorage, BYOK, China mirrors)
│   ├── appkiln-studio/
│   │   ├── tauri.conf.json                              # NSIS target, currentUser, SimpChinese+English, LICENSE, sitecustomize.py resource, hooks.nsh
│   │   ├── tauri.bundle.conf.json                       # Bundling-only overlay declaring externalBin sidecars
│   │   ├── nsis/hooks.nsh                               # NSIS_HOOK_PREINSTALL & NSIS_HOOK_PREUNINSTALL calling appkiln-launcher --shutdown-daemon
│   │   ├── src/
│   │   │   ├── main.rs                                  # Register `list_recipes` Tauri command
│   │   │   └── commands.rs                              # + `list_recipes` & extend `import_source` / `build_import_params` with `recipe_id`
│   └── web-ui/
│       └── src/
│           ├── lib/kilnApi.ts                           # + CuratedRecipeInfo, listRecipes(), ImportSourceType "recipe", validateImportSource("recipe")
│           ├── components/ImportModal.tsx               # Add "精选配方 / Curated Recipes" tab with stack/license/BYOK badges
│           ├── i18n/locales/{zh-CN,en}.json             # Bilingual recipe gallery copy (strict key parity)
│           └── __tests__/recipes_ui.test.ts             # Unit tests for recipe validation, sorting/filtering helpers & i18n parity
```

---

### Task 1: Curated Open-Source Recipe Catalog (`recipes/curated/`), `kiln-agent` Recipe Loader & `appkilnd`/`appkiln-studio` Recipe Plumbing

**Files:**
- Create: `recipes/curated/catalog.json`
- Create: `recipes/curated/{omni-tools,mermaid-live-editor,excalidraw,flatnotes,nextchat,streamlit-llm-examples,customtkinter-showcase}/kiln.manifest.json`
- Create: `crates/kiln-agent/src/recipes.rs`
- Modify: `crates/kiln-agent/src/lib.rs`
- Modify: `crates/kiln-agent/src/importer.rs`
- Create: `crates/kiln-agent/tests/curated_recipes.rs`
- Modify: `apps/appkilnd/src/daemon.rs`
- Modify: `apps/appkiln-studio/src/{commands.rs,main.rs}`

**Interfaces:**
- Consumes: `kiln_core::{AppKind, KilnManifest, SourceMeta, is_protected_manifest_env_key, validate_app_id}`, `kiln_agent::importer::{clone_git_repo, ensure_no_reparse_or_escape, resolve_git_clone_url, validate_git_url}`.
- Produces:
  - `kiln_agent::CuratedRecipeInfo` (JSON `snake_case`):
    ```rust
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CuratedRecipeInfo {
        pub id: String,
        pub name_zh: String,
        pub name_en: String,
        pub description_zh: String,
        pub description_en: String,
        pub category: String, // "frontend_tool" | "local_fullstack" | "ai_web" | "python_gui"
        pub kind: AppKind,
        pub stack: Vec<String>,
        pub license: String, // SPDX: "MIT" | "Apache-2.0" | "BSD-2-Clause" | "BSD-3-Clause" | "ISC"
        pub repo_url: String,
        pub requires_secrets: bool,
        pub supports_byok_proxy: bool,
        pub supports_static_build: bool,
    }
    ```
  - `kiln_agent::list_curated_recipes() -> Vec<CuratedRecipeInfo>`
  - `kiln_agent::find_curated_recipe(recipe_id: &str) -> Result<(CuratedRecipeInfo, KilnManifest), AgentError>`
  - `kiln_agent::ImportSource::Recipe { recipe_id: String }` (JSON tag `"type": "recipe"`)
  - `kiln_agent::import_source(...)` handles `ImportSource::Recipe`: clones `recipe.repo_url` (with `mirror_config.github_proxy_prefix`), audits clone via `ensure_no_reparse_or_escape`, and writes the recipe's normalized `KilnManifest` (`id = app_id`, `name`, `window.title`, `source = SourceMeta { source_type: "recipe", url: Some(repo_url), imported_at }`) to `<workspace>/kiln.manifest.json` if upstream does not already ship a valid manifest. (Expose an internal/test helper `import_recipe_from_url_override(...)` or test hook so tests exercise full clone + symlink audit + manifest seeding against a local git repo with zero internet access!)
  - `appkilnd` JSON-RPC:
    - `list_recipes({}) -> { "recipes": Vec<CuratedRecipeInfo> }`
    - `import_source({ "source_type": "recipe", "recipe_id": String, "name"?: String })`
  - `appkiln-studio` Tauri commands:
    - `list_recipes() -> Value` (extracts `"recipes"` array, mirroring `list_templates`)
    - `import_source(..., recipe_id: Option<String>, ...)` extended cleanly (all existing callers omitting `recipe_id` remain 100% compatible)

- [ ] **Step 1: Author `recipes/curated/catalog.json` + all 7 recipe `kiln.manifest.json` files and write failing tests in `crates/kiln-agent/tests/curated_recipes.rs` & `apps/appkiln-studio/src/commands.rs`**

Pin Review Focus #1:
- `all_curated_recipes_have_valid_manifests_permissive_licenses_and_safe_env`: asserts `list_curated_recipes().len() == 7`, covers all 4 categories (`frontend_tool`, `local_fullstack`, `ai_web`, `python_gui`) and both `AppKind::Web` & `AppKind::NativeGui`, every recipe's `license` is in `["MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC"]`, every `repo_url` starts with `https://github.com/` and passes `validate_git_url`, every recipe's `KilnManifest` parses cleanly, uses only trusted runtime command stems (`pnpm`, `npm`, `node`, `uv`, `python`) in `setup`/`start`/`build` (never `yarn`/`bash`), has zero `is_protected_manifest_env_key` entries in `setup`/`start.env`, matches `kind`/`requires_secrets`/`supports_byok_proxy`/`supports_static_build`, and has non-empty bilingual names/descriptions.
- `catalog_parser_strips_leading_utf8_bom_and_rejects_disallowed_licenses`: feeds a UTF-8 BOM-prefixed catalog JSON string and a GPL-3.0 catalog entry into `parse_catalog_json`, verifying BOM succeeds and copyleft license fails cleanly.
- `import_recipe_clones_local_mirror_seeds_manifest_and_blocks_symlink_escape`: uses a local temporary Git repository (offline, deterministic!) to prove (a) cloning a clean repo seeds `<workspace>/kiln.manifest.json` with the allocated `app_id`, `source.source_type == "recipe"`, and recipe's manifest fields, and (b) `scan_workspace` classifies it as `Supported` with `has_existing_manifest == true`.
- In `apps/appkiln-studio/src/commands.rs`: unit test verifying `build_import_params("recipe", ..., Some("omni-tools"), Some("My Tools"))` builds `{ "source_type": "recipe", "recipe_id": "omni-tools", "name": "My Tools" }` and rejects empty `recipe_id`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kiln-agent --test curated_recipes; cargo test -p appkiln-studio`
Expected: FAIL because `recipes.rs`, `list_curated_recipes`, and `ImportSource::Recipe` do not exist yet.

- [ ] **Step 3: Implement `crates/kiln-agent/src/recipes.rs`, extend `importer.rs`, wire `appkilnd` & `appkiln-studio`**

Key details:
- Embed `recipes/curated/catalog.json` and the 7 `recipes/curated/<id>/kiln.manifest.json` files via `include_str!` in `crates/kiln-agent/src/recipes.rs` (stripping optional leading `\u{feff}` before `serde_json::from_str`).
- For `ImportSource::Recipe` in `apps/appkilnd/src/daemon.rs::handle_import_source`, ensure MinGit is resolved identically to `ImportSource::GitUrl` (since recipes clone from GitHub via `clone_git_repo` with `mirror_config.github_proxy_prefix`).
- Verify `apps/appkilnd/src/daemon.rs` registers `"list_recipes"` and handles `"recipe"` in `parse_import_source`, and `apps/appkiln-studio/src/main.rs` registers `list_recipes`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p kiln-agent; cargo test -p appkilnd; cargo test -p appkiln-studio`
Expected: PASS (0 failures, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add recipes/curated/ crates/kiln-agent/ apps/appkilnd/ apps/appkiln-studio/
git commit -m "feat(recipes): 新增 7 个开源精选配方目录与 recipe 导入全链路支持"
```

---

### Task 2: `apps/web-ui` Bilingual Curated Recipes Gallery in `ImportModal`

**Files:**
- Modify: `apps/web-ui/src/lib/kilnApi.ts`
- Modify: `apps/web-ui/src/components/ImportModal.tsx`
- Modify: `apps/web-ui/src/i18n/locales/zh-CN.json`
- Modify: `apps/web-ui/src/i18n/locales/en.json`
- Create: `apps/web-ui/src/__tests__/recipes_ui.test.ts`

**Interfaces:**
- Consumes: Task 1 Tauri commands `list_recipes()` and `import_source({ sourceType: "recipe", recipeId, name })`.
- Produces:
  - In `apps/web-ui/src/lib/kilnApi.ts`:
    - `RecipeCategory = "frontend_tool" | "local_fullstack" | "ai_web" | "python_gui"`
    - `CuratedRecipeInfo` matching Task 1's exact `snake_case` Rust fields (`id`, `name_zh`, `name_en`, `description_zh`, `description_en`, `category`, `kind`, `stack`, `license`, `repo_url`, `requires_secrets`, `supports_byok_proxy`, `supports_static_build`)
    - Extend `ImportSourceType` with `"recipe"`, extend `ImportValidationError` with `"empty_recipe"`, extend `validateImportSource("recipe", rawValue)`, extend `importSource` union with `{ sourceType: "recipe"; recipeId: string; name?: string }`
    - `listRecipes(): Promise<CuratedRecipeInfo[]>`
    - Pure helper `filterRecipesByCategory(recipes: readonly CuratedRecipeInfo[], category: RecipeCategory | "all"): CuratedRecipeInfo[]`
  - In `apps/web-ui/src/components/ImportModal.tsx`:
    - Add `"recipe"` tab (`TAB_ORDER = ["recipe", "git", "local_dir", "zip", "template"]`, default tab `"recipe"` or `"git"`? Keep `"recipe"` first so everyday users immediately discover curated recipes, while preserving full arrow-key tablist navigation!)
    - Category filter pills (`All`, `Frontend Tools`, `Local Full-Stack`, `AI Web`, `Python GUI`), bilingual recipe cards displaying name, description, `kind` badge, `license` badge, stack tags, and `BYOK` / `API Key` badge when `requires_secrets` is true.
    - Clean `onCloseRef` & request-sequence stale-response guard when fetching recipes/templates.

- [ ] **Step 1: Write failing unit tests in `apps/web-ui/src/__tests__/recipes_ui.test.ts`**

Tests covering:
- `validateImportSource("recipe", "omni-tools")` -> `null`; `validateImportSource("recipe", "   ")` -> `"empty_recipe"`.
- `filterRecipesByCategory`: `"all"` returns all recipes; `"ai_web"` returns only `ai_web` recipes; preserves original order.
- Bilingual `zh-CN.json` and `en.json` contain all new `import.tabs.recipe`, `import.fields.recipe*`, `import.categories.*`, `import.badges.*`, and `import.errors.empty_recipe` keys with non-empty strings (plus `i18n_and_validation.test.ts` verifies strict global parity).

- [ ] **Step 2: Run Vitest to verify new tests fail**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL because `filterRecipesByCategory`, `"recipe"` validation, and new i18n keys are not implemented yet.

- [ ] **Step 3: Implement `kilnApi.ts` additions, `ImportModal.tsx` Curated Recipes tab & bilingual locale updates following `modern-web-guidance`**

- Use existing warm terracotta/clay CSS tokens across light and dark modes; zero `dangerouslySetInnerHTML`; keep `<dialog>` `closedby` and keyboard `ArrowLeft`/`ArrowRight`/`Home`/`End` tab navigation intact.

- [ ] **Step 4: Run frontend unit tests and production build**

Run: `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build`
Expected: PASS (0 failures, 0 errors, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/web-ui/
git commit -m "feat(ui): 在导入弹窗新增精选开源配方画廊与分类筛选"
```

---

### Task 3: M4 Full-Matrix Benchmark Regression Suite (`apps/appkilnd/tests/m4_release_regression.rs`)

**Files:**
- Create: `apps/appkilnd/tests/m4_release_regression.rs`
- *(If any subtle edge bug surfaces in `kiln-core`, `kiln-sandbox`, `kiln-window`, `kiln-agent`, or `appkilnd` while writing/running the M4 matrix — e.g. Chinese `%LOCALAPPDATA%` bootstrap handling or mirror env propagation — fix it cleanly in the owning crate with its regression test!)*

**Interfaces:**
- Consumes: `appkilnd.exe`, `appkiln-launcher.exe`, `appkiln-runner.exe`, `kiln-core`, `kiln-sandbox`, `kiln-snapshot`, `kiln-window`, `kiln-agent`, `kiln-host`, `shims/python/sitecustomize.py`.
- Produces: Comprehensive deterministic automated M4 acceptance suite (`apps/appkilnd/tests/m4_release_regression.rs`) validating EVERY item in Spec §7 M4 without depending on live external internet access:
  1. `m4_blank_templates_import_scan_and_python_gui_shim_isolation`:
     - Imports both built-in templates (`blank-web-vite` and `blank-python-gui`) via real `appkilnd` `import_source(source_type="template")`.
     - Verifies `blank-web-vite` manifest/files/scanner (`Tier1`) and `blank-python-gui` manifest/files/scanner (`Tier1NativeGui`).
     - Launches a Python GUI/script inside the sandbox with `shims/python/sitecustomize.py` copied into `<KilnRoot>/shims/python/sitecustomize.py` and verifies `APPKILN_DATA_DIR`, `HOME`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, and `platformdirs` redirection stay strictly inside `<sandbox>/userdata/` (zero writes to host `%APPDATA%`).
  2. `m4_static_frontend_cross_restart_localstorage_and_hybrid_lifecycle`:
     - Seeds a Vite-like static+dev Web app -> `install_app` (static build + `v1` tag + `.lnk`) -> launches `appkilnd` route (`launch_app(..., open_window: false)`) and runs real `appkiln-runner.exe --mode web` against `appkilnd`'s `pac_url` and `<sandbox>/webview2` using `--smoke-script` / `--smoke-output` to write a `localStorage` marker on `http://<app-id>.kiln.local/` -> stops & restarts `appkilnd` (obtaining a NEW random `gateway_port`) -> re-launches and verifies via `--smoke-script` that `localStorage` persisted 100% intact across the gateway/port restart!
  3. `m4_local_fullstack_data_safe_rollback_and_byok_ai_web_zero_leak`:
     - Tests Archetype 2 (Node HTTP full-stack with `userdataPaths: ["data"]` + unlisted runtime user file): edits code -> commits v2 -> rolls back to v1 -> proves code reverted while BOTH `data/notes.json` and unlisted user file survive untouched.
     - Tests Archetype 3 (AI Web app requiring `OPENAI_API_KEY` with `supportsByokProxy: true`): configures global BYOK secret against a local mock OpenAI HTTP server -> enables BYOK proxy -> proves the sandboxed app calls `/v1/byok/<app-id>/chat/completions` with `kiln-tok-*` and gets `200`, the real global key NEVER appears in sandbox files/env/logs (`[REDACTED_SECRET]`), and revoking/uninstalling immediately returns `401`.
  4. `m4_chinese_username_bootstrap_and_non_ascii_root_rejection`:
     - Pin Review Focus #2: spawns `appkilnd.exe` with `LOCALAPPDATA=<tmp>\测试用户\AppData\Local` (Chinese characters!) and NO `--kiln-root` flag.
     - Calls `set_kiln_root` with a Chinese path (`<tmp>\测试软陶`) -> verifies rejection (`-32602`/`-32600`) leaving daemon unconfigured.
     - Calls `set_kiln_root` with a valid short ASCII path (`<tmp>\KilnAsc`) -> verifies `bootstrap.json` is written cleanly inside `<tmp>\测试用户\AppData\Local\AppKiln\bootstrap.json`.
     - Restarts `appkilnd.exe` with the SAME Chinese `LOCALAPPDATA` and NO `--kiln-root` -> verifies `appkilnd` automatically loads `bootstrap.json` and restores `kiln_root == <tmp>\KilnAsc`!
  5. `m4_high_dpi_125_150_docking_and_tier2_unsupported_guard`:
     - Pin Review Focus (DPI + Tier 2 guard): verifies `kiln_window::compute_dock_rect` at 96 DPI (100%), 120 DPI (125%), and 144 DPI (150%) across right-dock, left-flip, narrow-screen float, and negative multi-monitor coordinates.
     - Verifies `scan_workspace` rejects Tier 2+ blockers (`binding.gyp` / `docker-compose.yml` with `postgres` / `Cargo.toml`) with non-empty bilingual `reason_zh` & `reason_en`.
  6. `m4_china_mirror_preset_and_offline_graceful_failure`:
     - Pin Review Focus #3: switches `settings.mirrorPreset = "china"` via `save_settings` -> verifies `EnvBuilder` injects `UV_INDEX_URL`, `PIP_INDEX_URL`, `NPM_CONFIG_REGISTRY`, `UV_PYTHON_INSTALL_MIRROR` and `resolve_git_clone_url` applies `github_proxy_prefix`; verifies offline/unreachable runtime download & git clone (to closed loopback port) return crisp errors without leaving partial runtime installs or orphan sandbox directories!

- [ ] **Step 1: Write `apps/appkilnd/tests/m4_release_regression.rs` covering all 6 M4 matrix tests**

Ensure all shortcut tests pass `--shortcut-desktop-dir` / `--shortcut-start-menu-dir` temp directories and clean up all spawned daemons via a `Drop` guard (`DaemonGuard`).

- [ ] **Step 2: Run the M4 regression suite (and fix any real edge defect exposed)**

Run: `cargo build --bins; cargo test -p appkilnd --test m4_release_regression`
Expected: PASS (6/6 passing, 0 warnings). If any real defect in `kiln-core`/`kiln-sandbox`/`appkilnd` is exposed during this run, fix it cleanly and re-run until all 6 pass with 0 warnings.

- [ ] **Step 3: Commit**

```powershell
git add apps/appkilnd/tests/m4_release_regression.rs
# (plus any edge-case fix files if touched)
git commit -m "test(m4): 新增标杆配方、中文用户名、高分屏、BYOK 与镜像离线回归套件"
```

---

### Task 4: `appkiln-launcher --shutdown-daemon`, Tauri v2 NSIS Installer Packaging & Bilingual v0.1 Documentation

**Files:**
- Modify: `apps/appkiln-launcher/src/main.rs`
- Modify: `apps/appkiln-launcher/tests/launcher_dispatch.rs`
- Modify: `.gitignore`
- Modify: `package.json`
- Modify: `apps/appkiln-studio/tauri.conf.json`
- Create: `apps/appkiln-studio/tauri.bundle.conf.json`
- Create: `apps/appkiln-studio/nsis/hooks.nsh`
- Create: `scripts/build-nsis.ps1`
- Create: `NOTICE`
- Create: `CHANGELOG.md`
- Create: `CONTRIBUTING.md`
- Create: `docs/manifest-schema.md`
- Modify: `README.md`
- Modify: `README.en.md`

**Interfaces:**
- Consumes: Release binaries `appkilnd.exe`, `appkiln-runner.exe`, `appkiln-launcher.exe`, `appkiln-studio.exe`, `shims/python/sitecustomize.py`, `LICENSE`, `@tauri-apps/cli` (`apps/web-ui/node_modules`).
- Produces:
  - `appkiln-launcher.exe --shutdown-daemon [--pipe <name>] [--no-ui]`:
    - Pin Review Focus #4: connects once to `<pipe>` (NEVER spawns `appkilnd.exe` on `ERROR_FILE_NOT_FOUND` or disconnect!); if connected, invokes `"shutdown"` RPC with a 3s timeout and polls up to 3s for the pipe to disappear; if no daemon is listening, exits `0` immediately!
  - `apps/appkiln-studio/tauri.conf.json`:
    - `bundle.targets: ["nsis"]`
    - `bundle.copyright: "Copyright (c) 2026 AppKiln Contributors"`
    - `bundle.license: "Apache-2.0"`
    - `bundle.licenseFile: "../../LICENSE"`
    - `bundle.resources: { "../../shims/python/sitecustomize.py": "shims/python/sitecustomize.py" }`
    - `bundle.windows.webviewInstallMode: { "type": "downloadBootstrapper" }`
    - `bundle.windows.nsis`: `{ "installMode": "currentUser", "languages": ["SimpChinese", "English"], "displayLanguageSelector": true, "compression": "lzma", "installerHooks": "./nsis/hooks.nsh" }`
  - `apps/appkiln-studio/tauri.bundle.conf.json`:
    - `{ "bundle": { "externalBin": ["bin/appkilnd", "bin/appkiln-runner", "bin/appkiln-launcher"] } }`
  - `apps/appkiln-studio/nsis/hooks.nsh`:
    - Defines `!macro NSIS_HOOK_PREINSTALL` and `!macro NSIS_HOOK_PREUNINSTALL` checking `IfFileExists "$INSTDIR\appkiln-launcher.exe"` and invoking `nsExec::ExecToLog '"$INSTDIR\appkiln-launcher.exe" --shutdown-daemon --no-ui'` so upgrades/uninstalls release `appkilnd.exe` cleanly!
  - `scripts/build-nsis.ps1` (and root `package.json` `"bundle:nsis": "powershell -ExecutionPolicy Bypass -File scripts/build-nsis.ps1"`):
    1. Builds `apps/web-ui` (`pnpm --dir apps/web-ui build`);
    2. Builds `--release` binaries (`cargo build --release -p appkilnd -p appkiln-runner -p appkiln-launcher`);
    3. Stages fresh copies into `apps/appkiln-studio/bin/{appkilnd,appkiln-runner,appkiln-launcher}-x86_64-pc-windows-msvc.exe` (overwriting timestamps so Tauri never caches stale sidecars);
    4. Runs Tauri v2 CLI inside `Push-Location apps/appkiln-studio`: `..\web-ui\node_modules\.bin\tauri.cmd build --bundles nsis --config tauri.bundle.conf.json --ci` (using `try`/`finally` so `Pop-Location` and staged sidecar cleanup always run even on failure);
    5. Locates the generated `target/release/bundle/nsis/*-setup.exe`, computes SHA-256 into `target/release/bundle/nsis/SHA256SUMS.txt`, cleans up staged copies in `apps/appkiln-studio/bin/` (unless `-KeepStaged` is passed), and prints installer path, size (MB), and SHA-256!
  - Bilingual v0.1 Release Docs & Notices:
    - `NOTICE` (Apache-2.0 copyright & notice)
    - `CHANGELOG.md` (v0.1.0 summary covering M0–M4)
    - `CONTRIBUTING.md` (ZH + EN dev setup, Windows PowerShell rules, Chinese Conventional Commits, adding recipes)
    - `docs/manifest-schema.md` (ZH + EN `kiln.manifest.json` v1 field reference & recipe submission guide)
    - `README.md` & `README.en.md` (updated for v0.1: NSIS Quick Start, 7 Curated Recipes + 2 Blank Templates table, Keyboard Shortcuts, Build-from-Source & NSIS packaging instructions, links to new docs).

- [ ] **Step 1: Write failing tests for `--shutdown-daemon` in `apps/appkiln-launcher/tests/launcher_dispatch.rs`**

Pin Review Focus #4:
- `launcher_shutdown_daemon_exits_zero_when_absent_without_spawning`: runs `appkiln-launcher.exe --shutdown-daemon --pipe <unused_pipe> --daemon-bin <nonexistent> --no-ui` -> asserts exit code `0` immediately.
- `launcher_shutdown_daemon_sends_shutdown_rpc_to_running_daemon`: starts a mock `IpcServer` recording methods and shutting down upon `"shutdown"` -> runs `appkiln-launcher.exe --shutdown-daemon --pipe <pipe> --no-ui` -> asserts exit code `0` and mock server received `method == "shutdown"`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p appkiln-launcher --test launcher_dispatch`
Expected: FAIL (`unknown argument: --shutdown-daemon`).

- [ ] **Step 3: Implement `--shutdown-daemon`, NSIS config/hooks/script, `.gitignore`, and bilingual v0.1 docs**

- Verify `cargo check --workspace` passes WITHOUT any files in `apps/appkiln-studio/bin/`!
- Verify all `Cargo.toml` workspace packages carry `license.workspace = true` (`Apache-2.0`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo build --bins; cargo test -p appkiln-launcher; cargo check --workspace`
Expected: PASS (0 failures, 0 warnings; `cargo check --workspace` green with no staged `apps/appkiln-studio/bin/`).

- [ ] **Step 5: Commit**

```powershell
git add .gitignore package.json NOTICE CHANGELOG.md CONTRIBUTING.md README.md README.en.md docs/manifest-schema.md scripts/build-nsis.ps1 apps/appkiln-launcher/ apps/appkiln-studio/
git commit -m "feat(release): 新增 NSIS 安装包构建链路、静默停服钩子与 v0.1 双语发布文档"
```

---

### Task 5: M4 Whole-Workspace Verification Gate & Real Windows 11 NSIS Installer Build + Silent Install/Smoke/Uninstall E2E

**Files:**
- Verification gate only (any packaging/NSIS/runtime defect discovered during real build & install testing is fixed with dedicated commits).

**Interfaces:**
- Consumes: `scripts/build-nsis.ps1`, full Rust workspace, `apps/web-ui`, NSIS output `target/release/bundle/nsis/*-setup.exe`.
- Produces: Verified passing full workspace test suite, real Windows 11 NSIS installer (`*-setup.exe` + `SHA256SUMS.txt`), and end-to-end proof of non-admin silent install, installed-binary execution, `sitecustomize.py` bundling, graceful `--shutdown-daemon`, and clean silent uninstall.

- [ ] **Step 1: Run full workspace unit, integration, frontend, and M4 regression verification**

Run:
```powershell
pnpm --dir apps/web-ui test
pnpm --dir apps/web-ui build
cargo build --bins
cargo test --workspace
```
Expected: All frontend tests pass (0 warnings), all Rust test suites including `m4_release_regression` pass (0 failed, 0 ignored, 0 warnings).

- [ ] **Step 2: Build real Windows 11 NSIS installer via `scripts/build-nsis.ps1` and execute Silent Install + Smoke + Uninstall E2E**

Pin Review Focus #5:
1. Run `powershell -ExecutionPolicy Bypass -File scripts/build-nsis.ps1` -> verify exit `0`, installer `target/release/bundle/nsis/*-setup.exe` exists (check size in MB — expected ~10–20 MB), and `SHA256SUMS.txt` matches `Get-FileHash`.
2. Silently install into an isolated non-admin directory `C:\Temp\AppKilnNsisVerify`:
   `Start-Process -FilePath <setup.exe> -ArgumentList "/S", "/D=C:\Temp\AppKilnNsisVerify" -Wait`
3. Verify zero admin elevation required and ALL required files exist inside `C:\Temp\AppKilnNsisVerify`:
   - `appkiln-studio.exe`
   - `appkilnd.exe`
   - `appkiln-runner.exe`
   - `appkiln-launcher.exe`
   - `shims\python\sitecustomize.py`
   - `uninstall.exe`
4. Run installed binaries directly against an isolated temp pipe & `C:\Temp\AppKilnNsisKilnRoot`:
   - `C:\Temp\AppKilnNsisVerify\appkiln-launcher.exe --ping-only --pipe \\.\pipe\appkiln-m4-nsis-e2e --kiln-root C:\Temp\AppKilnNsisKilnRoot --idle-secs 30 --no-ui` -> exit `0`, cold-spawns installed `appkilnd.exe`, and `C:\Temp\AppKilnNsisKilnRoot\shims\python\sitecustomize.py` is automatically copied from `$INSTDIR\shims\python\sitecustomize.py`!
   - `C:\Temp\AppKilnNsisVerify\appkiln-launcher.exe --shutdown-daemon --pipe \\.\pipe\appkiln-m4-nsis-e2e --no-ui` -> exit `0`, installed `appkilnd.exe` shuts down cleanly!
5. Run installed NSIS uninstaller silently:
   `Start-Process -FilePath "C:\Temp\AppKilnNsisVerify\uninstall.exe" -ArgumentList "/S" -Wait`
6. Clean up `C:\Temp\AppKilnNsisKilnRoot` (and verify `C:\Temp\AppKilnNsisVerify` was removed by uninstaller), verify `0` lingering `appkiln*` processes and clean `git status` (no untracked staged sidecars or installer artifacts inside the repo working tree).
