# 贡献指南 / Contributing Guide

感谢关注并参与 **Fictil（软陶）**！提交 Issue 或 PR 前请先阅读本指南。

Thank you for contributing to **Fictil**! Please review these guidelines before opening an issue or pull request.

---

## 简体中文

### 1. 开发环境要求

- **操作系统**：Windows 10 1903+ 或 Windows 11 x64（完整兼容家庭版，零管理员权限、无内核驱动、无 DLL 注入）
- **工具链**：Rust（stable，`x86_64-pc-windows-msvc`）、Node.js + pnpm（管理 `apps/web-ui` 与 `@tauri-apps/cli`）
- **运行时**：Microsoft Edge WebView2 Evergreen Runtime（Windows 11 默认内置）
- **Git 仓库注意**：本地 Git 仓库使用 **SHA-256** 对象格式，请确保 Git 版本支持 SHA-256 仓库。

### 2. 工程约定

- **PowerShell 5.1 兼容**：脚本与命令需兼容 Windows PowerShell 5.1（勿使用 `&&` / `||`，改用 `;` 并显式检查 `$LASTEXITCODE`；脚本内启用 `$ErrorActionPreference = 'Stop'`）。
- **UTF-8 BOM 容错**：读取用户或外部仓库的 JSON 文件（如 `fictil.manifest.json`、`package.json`、`settings.json`、`bootstrap.json`）时，必须先剥离可选前导 UTF-8 BOM（`\u{feff}`）。
- **i18n 严格键对齐**：`apps/web-ui/src/i18n/locales/zh-CN.json` 与 `en.json` 必须保持完全一致的键集合。
- **保持 `cargo check --workspace` 干净**：`bundle.externalBin` 仅放在 `apps/fictil-studio/tauri.bundle.conf.json`，不要写入 `apps/fictil-studio/tauri.conf.json`；`apps/fictil-studio/bin/` 已加入 `.gitignore`，仅在 NSIS 打包期间临时暂存。
- **不要绕过安全边界**：AI 工具调用必须经过 `ToolPolicyGate`；严禁将第三方应用密钥明文写入沙盒或跳过日志脱敏。

### 3. Git 提交规范

所有提交必须遵循 **Conventional Commits + 中文主题** 格式：

```text
<type>(<scope>): <中文简明描述>
```

- 常用 `<type>`：`feat`、`fix`、`docs`、`chore`、`refactor`、`test`、`perf`、`style`、`ci`。
- 专有名词、类型名、命令名或标识符（如 `UTF-8 BOM`、`DPAPI`、`BYOK`、`NSIS`、`Cargo.lock`）保留英文。
- 示例：
  - `feat(release): 新增 NSIS 安装包构建链路、静默停服钩子与 v0.1 双语发布文档`
  - `fix(m4): 消除模板回归测试外网下载竞态并补齐沙盒全环境变量防泄露校验`

### 4. 本地验证命令

```powershell
# 前端单元测试与构建
pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build

# Rust 工作区检查与测试（无需预先暂存 apps/fictil-studio/bin/）
cargo check --workspace; cargo test --workspace

# 打包 Tauri v2 NSIS 安装包并生成 SHA256SUMS.txt
pnpm run bundle:nsis
```

### 5. 提交新精选配方或模板

1. 阅读 [fictil.manifest.json v1 字段规范](./docs/manifest-schema.md)。
2. 在 `recipes/curated/<id>/fictil.manifest.json` 添加清单文件（如需空白坯子则放在 `recipes/templates/<id>/`）。
3. 在 `recipes/curated/catalog.json` 补充中英双语名称、描述、分类、技术栈、上游仓库地址、许可证、`requires_secrets`、`supports_byok_proxy` 与 `supports_static_build`，并满足 `crates/fictil-agent/src/recipes.rs` 强制校验的白名单：
   - `ALLOWED_LICENSES`：`MIT`、`Apache-2.0`、`BSD-2-Clause`、`BSD-3-Clause`、`ISC`
   - `ALLOWED_CATEGORIES`：`frontend_tool`、`local_fullstack`、`ai_web`、`python_gui`
   - `TRUSTED_CMD_STEMS`（`setup[*].cmd`、`start.cmd`、`build.cmd`）：`pnpm`、`npm`、`node`、`uv`、`python`
   - `repo_url` 必须以 `https://github.com/` 开头
4. 在 `crates/fictil-agent/src/recipes.rs` 的编译期数组 `EMBEDDED_RECIPE_MANIFESTS` 中注册该配方（否则 `find_curated_recipe()` 无法加载新配方）。
5. 确认清单遵循受保护环境变量限制且能通过 `FictilManifest::load` 校验，并运行 `cargo test -p fictil-agent --test curated_recipes`。

### 6. 协议

提交贡献即表示你同意以 [Apache-2.0](./LICENSE) 协议许可你的代码贡献。

---

## English

### 1. Development Setup

- **OS**: Windows 10 1903+ or Windows 11 x64 (Home edition supported; no admin privileges, no kernel drivers, no DLL injection).
- **Toolchains**: Rust (stable, `x86_64-pc-windows-msvc`), Node.js + pnpm (for `apps/web-ui` and `@tauri-apps/cli`).
- **Runtime**: Microsoft Edge WebView2 Evergreen Runtime (preinstalled on Windows 11).
- **Git note**: The local repository uses the **SHA-256** object format.

### 2. Engineering Conventions

- **PowerShell 5.1 compatibility**: Scripts and command snippets must work in Windows PowerShell 5.1 (avoid `&&`/`||`; use `;` with explicit `$LASTEXITCODE` checks and `$ErrorActionPreference = 'Stop'`).
- **UTF-8 BOM tolerance**: Strip an optional leading UTF-8 BOM (`\u{feff}`) whenever reading user or external JSON files (`fictil.manifest.json`, `package.json`, `settings.json`, `bootstrap.json`).
- **Strict i18n key parity**: `apps/web-ui/src/i18n/locales/zh-CN.json` and `en.json` must share the exact same key set.
- **Keep `cargo check --workspace` green**: Keep `bundle.externalBin` exclusively in `apps/fictil-studio/tauri.bundle.conf.json` (never in `tauri.conf.json`). `apps/fictil-studio/bin/` is gitignored and only populated temporarily during NSIS bundling.
- **Respect security boundaries**: Route AI tool calls through `ToolPolicyGate`, never persist plaintext secrets into third-party sandboxes, and preserve log redaction.

### 3. Git Commit Convention

Per repository policy (`AGENTS.md`), commit messages use **Conventional Commits with a concise Chinese subject**:

```text
<type>(<scope>): <中文简明描述>
```

Common `<type>` values: `feat`, `fix`, `docs`, `chore`, `refactor`, `test`, `perf`, `style`, `ci`. Keep technical terms, types, commands, and identifiers (e.g., `UTF-8 BOM`, `DPAPI`, `BYOK`, `NSIS`, `Cargo.lock`) in English.

### 4. Local Verification Commands

```powershell
# Frontend unit tests & production build
pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build

# Rust workspace check & tests (works with no staged apps/fictil-studio/bin/)
cargo check --workspace; cargo test --workspace

# Build Tauri v2 NSIS installer and SHA256SUMS.txt
pnpm run bundle:nsis
```

### 5. Adding Curated Recipes or Templates

1. Read the [fictil.manifest.json v1 Schema Reference](./docs/manifest-schema.md).
2. Add `recipes/curated/<id>/fictil.manifest.json` (or `recipes/templates/<id>/` for blank starter templates).
3. Register the bilingual metadata entry in `recipes/curated/catalog.json` (`id`, `name_zh`/`name_en`, `description_zh`/`description_en`, `category`, `kind`, `stack`, `license`, `repo_url`, `requires_secrets`, `supports_byok_proxy`, `supports_static_build`), adhering to the allowlists enforced by `crates/fictil-agent/src/recipes.rs`:
   - `ALLOWED_LICENSES`: `MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`
   - `ALLOWED_CATEGORIES`: `frontend_tool`, `local_fullstack`, `ai_web`, `python_gui`
   - `TRUSTED_CMD_STEMS` (`setup[*].cmd`, `start.cmd`, `build.cmd`): `pnpm`, `npm`, `node`, `uv`, `python`
   - `repo_url` must start with `https://github.com/`
4. Register the manifest in the compile-time `EMBEDDED_RECIPE_MANIFESTS` array in `crates/fictil-agent/src/recipes.rs` (required for `find_curated_recipe()` to load it).
5. Ensure no protected environment variables are overridden, validate via `FictilManifest::load`, and run `cargo test -p fictil-agent --test curated_recipes`.

### 6. License

By contributing, you agree that your contributions will be licensed under the [Apache License 2.0](./LICENSE).
