# `fictil.manifest.json` v1 字段规范与配方投稿指南 / Manifest Schema Reference

本文档与 `crates/fictil-core/src/manifest.rs` 保持严格一致，描述 Fictil（软陶）应用清单 `fictil.manifest.json`（v1）的完整结构、校验规则、环境变量边界及精选配方提交流程。

This document mirrors `crates/fictil-core/src/manifest.rs` and describes the `fictil.manifest.json` v1 format, validation rules, protected environment keys, and curated recipe submission workflow.

- **Schema URL**：`https://fictil.dev/schemas/manifest-v1.json`
- **Schema Version**：`1`（`MANIFEST_SCHEMA_VERSION`）
- **编码要求 / Encoding**：UTF-8。`FictilManifest::load` 在解析前会自动剥离可选前导 UTF-8 BOM（`\u{feff}`），兼容 Windows PowerShell 5.1 等工具生成的文件。

---

## 1. 顶层字段参考 / Top-Level Fields

JSON 顶层使用 `camelCase` 键名（`kind` 与 `readiness.type` 枚举值使用 `snake_case`）：

| 字段 / Field | 类型 / Type | 必填 / Required | 说明 / Description |
| :--- | :--- | :---: | :--- |
| `$schema` | `string` | 是 / Yes | 固定推荐值 `"https://fictil.dev/schemas/manifest-v1.json"` |
| `schemaVersion` | `number` (`u32`) | 是 / Yes | 必须等于 `1` |
| `id` | `string` | 是 / Yes | 应用唯一标识。长度 `1..=64`，以 ASCII 字母或数字开头，仅允许 ASCII 字母、数字、`-`、`_`（确保 `Fictil.App.<id>` 远低于 Windows AUMID 128 字符上限） |
| `name` | `string` | 是 / Yes | 展示名称（`trim()` 后不可为空） |
| `kind` | `"web" \| "native_gui"` | 是 / Yes | `"web"`：由独立 WebView2 窗口与本地网关托管；`"native_gui"`：原生桌面 GUI（如 Tkinter / CustomTkinter），无 Web 端口 |
| `runtimes` | `RuntimeSpec` | 是 / Yes | `{ "node": string \| null, "python": string \| null }`，声明所需的便携运行时版本 |
| `requiredSecrets` | `SecretRequirement[]` | 否（默认 `[]`） | 声明应用运行所需密钥（见下文） |
| `setup` | `ManifestCommand[]` | 否（默认 `[]`） | 首次装配时顺序执行的安装命令列表 |
| `start` | `ManifestCommand` | 是 / Yes | 启动命令，`start.cmd`（`trim()` 后）不可为空 |
| `build` | `BuildSpec \| null` | 否（省略或 `null`） | 可选静态构建配置。存在时 `build.cmd` 与 `build.staticDist` 均不可为空 |
| `readiness` | `ReadinessSpec` | 是 / Yes | 启动探活配置（按 `type` 区分 `"http"` 与 `"window"`） |
| `window` | `WindowSpec` | 是 / Yes | 初始窗口规格：`{ "width": u32, "height": u32, "title": string }` |
| `userdataPaths` | `string[]` | 否（默认 `[]`） | 需要纳入三桶运行数据冷备与回滚保护的相对路径/通配模式（如 `["data", "*.sqlite", "*.db"]`） |
| `source` | `SourceMeta` | 是 / Yes | 导入来源元数据：`{ "type": string, "url"?: string, "importedAt": string }` |

---

## 2. 子结构定义 / Nested Objects

### `RuntimeSpec`

```json
{
  "node": "22",
  "python": null
}
```

### `SecretRequirement`

| 字段 / Field | 类型 / Type | 必填 | 默认值 | 说明 / Description |
| :--- | :--- | :---: | :---: | :--- |
| `env` | `string` | 是 | — | 环境变量名（如 `"OPENAI_API_KEY"`） |
| `label` | `string` | 是 | — | 弹窗展示给用户的友好名称 |
| `optional` | `boolean` | 否 | `false` | 是否允许跳过配置 |
| `supportsByokProxy` | `boolean` | 否 | `false` | 是否支持通过 Fictil 本地可撤销令牌 BYOK 代理复用用户模型配置 |
| `byokBaseUrlEnv` | `string` | 否 | 省略 | 可选额外环境变量名（如 NextChat 使用的 `"BASE_URL"`）；启用 BYOK 代理时除 `OPENAI_BASE_URL` 外同时注入本地代理地址（禁止覆盖受保护系统/运行时键） |

### `ManifestCommand`（用于 `setup[*]` 与 `start`）

| 字段 / Field | 类型 / Type | 必填 | 默认值 | 说明 / Description |
| :--- | :--- | :---: | :---: | :--- |
| `cmd` | `string` | 是 | — | 可执行命令名（如 `"pnpm"`、`"uv"`、`"python"`） |
| `args` | `string[]` | 否 | `[]` | 参数数组；Web 应用可使用 `{{PORT}}` 占位符接收分配端口 |
| `cwd` | `string` | 否 | 省略 | 相对应用源码根目录的工作目录（如 `"."`、`"client"`） |
| `env` | `Record<string, string>` | 否 | `{}` | 额外环境变量（**禁止覆盖受保护键**，见第 3 节） |

### `BuildSpec`

| 字段 / Field | 类型 / Type | 必填 | 说明 / Description |
| :--- | :--- | :---: | :--- |
| `cmd` | `string` | 是 | 静态构建命令（如 `"pnpm"`） |
| `args` | `string[]` | 否（默认 `[]`） | 构建参数（如 `["build"]`） |
| `staticDist` | `string` | 是 | 静态产物目录（如 `"dist"`、`"build"`）；固化后优先走内置静态托管秒启 |

### `ReadinessSpec`

两种标签形态（`tag = "type"`）：

1. **HTTP 探活（Web 应用）**：
   ```json
   {
     "type": "http",
     "url": "http://127.0.0.1:{{PORT}}/",
     "timeoutSec": 60
   }
   ```
2. **窗口探活（原生 GUI 应用）**：
   ```json
   {
     "type": "window",
     "timeoutSec": 30
   }
   ```

### `SourceMeta`

| 字段 / Field | 类型 / Type | 必填 | 说明 / Description |
| :--- | :--- | :---: | :--- |
| `type` | `string` | 是 | 常见值：`"recipe"`、`"template"`、`"git"`、`"local_dir"`、`"zip"` |
| `url` | `string` | 否 | 上游仓库地址（存在时写入） |
| `importedAt` | `string` | 是 | ISO-8601 时间戳（如 `"2026-12-31T00:00:00Z"`） |

---

## 3. 受保护的环境变量 / Protected Manifest Environment Keys

清单中的 `setup[*].env` 与 `start.env` **禁止设置或覆盖**以下键（ASCII 不区分大小写匹配，定义于 `PROTECTED_MANIFEST_ENV_KEYS`）。Fictil 的密钥库与 BYOK 代理会通过受信任层单独注入：

- **系统与路径**：`PATH`, `PATHEXT`, `COMSPEC`, `SYSTEMROOT`, `WINDIR`, `HOME`, `USERPROFILE`, `HOMEDRIVE`, `HOMEPATH`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, `TMP`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`, `XDG_STATE_HOME`, `FICTIL_DATA_DIR`
- **包管理器缓存与镜像**：`UV_CACHE_DIR`, `UV_PYTHON_INSTALL_DIR`, `UV_INDEX_URL`, `UV_PYTHON_INSTALL_MIRROR`, `PIP_CACHE_DIR`, `PIP_INDEX_URL`, `NPM_CONFIG_CACHE`, `NPM_CONFIG_REGISTRY`, `PNPM_HOME`, `PNPM_STORE_DIR`, `PNPM_STORE_PATH`, `COREPACK_HOME`
- **网络代理与 TLS 根证书**：`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`
- **运行时注入与动态加载**：`NODE_OPTIONS`, `NODE_PATH`, `NODE_EXTRA_CA_CERTS`, `NODE_TLS_REJECT_UNAUTHORIZED`, `PYTHONSTARTUP`, `PYTHONHOME`, `PYTHONPATH`, `PYTHONUSERBASE`, `PYTHONNOUSERSITE`, `LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`
- **Git 行为覆盖**：`GIT_SSH_COMMAND`, `GIT_EXEC_PATH`, `GIT_TEMPLATE_DIR`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT`
- **模型端点与 API 密钥**：`OPENAI_BASE_URL`, `OPENAI_API_BASE`, `ANTHROPIC_BASE_URL`, `GEMINI_API_BASE`, `GOOGLE_GEMINI_BASE_URL`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`

---

## 4. 完整示例 / Worked Examples

### Web 应用示例（含静态构建）

```json
{
  "$schema": "https://fictil.dev/schemas/manifest-v1.json",
  "schemaVersion": 1,
  "id": "omni-tools",
  "name": "Omni-Tools",
  "kind": "web",
  "runtimes": { "node": "22", "python": null },
  "requiredSecrets": [],
  "setup": [{ "cmd": "pnpm", "args": ["install"] }],
  "start": {
    "cmd": "pnpm",
    "args": ["dev", "--host", "127.0.0.1", "--port", "{{PORT}}"],
    "cwd": "."
  },
  "build": { "cmd": "pnpm", "args": ["build"], "staticDist": "dist" },
  "readiness": {
    "type": "http",
    "url": "http://127.0.0.1:{{PORT}}/",
    "timeoutSec": 60
  },
  "window": { "width": 1240, "height": 820, "title": "Omni-Tools" },
  "userdataPaths": ["data"],
  "source": {
    "type": "recipe",
    "url": "https://github.com/iib0011/omni-tools",
    "importedAt": "2026-12-31T00:00:00Z"
  }
}
```

### Python 原生 GUI 示例（`uv venv` + `uv run`）

```json
{
  "$schema": "https://fictil.dev/schemas/manifest-v1.json",
  "schemaVersion": 1,
  "id": "customtkinter-showcase",
  "name": "CustomTkinter Showcase",
  "kind": "native_gui",
  "runtimes": { "node": null, "python": "3.12" },
  "requiredSecrets": [],
  "setup": [
    { "cmd": "uv", "args": ["venv"] },
    { "cmd": "uv", "args": ["pip", "install", "-e", "."] }
  ],
  "start": {
    "cmd": "uv",
    "args": ["run", "python", "examples/complex_example.py"],
    "cwd": "."
  },
  "readiness": { "type": "window", "timeoutSec": 30 },
  "window": { "width": 1100, "height": 680, "title": "CustomTkinter Showcase" },
  "userdataPaths": ["data"],
  "source": {
    "type": "recipe",
    "url": "https://github.com/TomSchimansky/CustomTkinter",
    "importedAt": "2026-12-31T00:00:00Z"
  }
}
```

---

## 5. 精选配方投稿流程 / Recipe Submission Guide

1. **确认兼容边界 / Check compatibility**：仅提交符合 v0.1 免编译沙盒边界的项目（Web / 全栈或预编译 Wheel Python GUI；不依赖 Docker / Postgres / Redis / MSVC / `node-gyp`）。
2. **创建清单文件 / Add manifest**：新增 `recipes/curated/<id>/fictil.manifest.json`（Python 配方建议在 `setup` 中先执行 `uv venv` 再安装依赖，并用 `uv run` 启动）。
3. **注册配方目录 / Register catalog entry**：在 `recipes/curated/catalog.json` 追加条目：
   - `id`（与清单 `id` 完全一致）
   - `name_zh` / `name_en`
   - `description_zh` / `description_en`
   - `category`（须位于 `ALLOWED_CATEGORIES`：`frontend_tool`、`local_fullstack`、`ai_web`、`python_gui`）
   - `kind`（`web` 或 `native_gui`）
   - `stack`、`license`（须位于 `ALLOWED_LICENSES`：`MIT`、`Apache-2.0`、`BSD-2-Clause`、`BSD-3-Clause`、`ISC`）、`repo_url`（须以 `https://github.com/` 开头）
   - `requires_secrets`、`supports_byok_proxy`、`supports_static_build`
4. **注册编译期清单 / Register compile-time manifest**：在 `crates/fictil-agent/src/recipes.rs` 的 `EMBEDDED_RECIPE_MANIFESTS` 数组中追加 `("<id>", include_str!("../../../recipes/curated/<id>/fictil.manifest.json"))`。仅更新 `catalog.json` 不足以让 `find_curated_recipe()` 加载新配方。
5. **遵守命令与环境变量白名单 / Satisfy enforced allowlists**：`parse_catalog_json` 与 `parse_and_validate_recipe_manifest` 会强制校验：
   - `ALLOWED_LICENSES`：`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`
   - `ALLOWED_CATEGORIES`：`frontend_tool`, `local_fullstack`, `ai_web`, `python_gui`
   - `TRUSTED_CMD_STEMS`（`setup[*].cmd`、`start.cmd`、`build.cmd`）：`pnpm`, `npm`, `node`, `uv`, `python`
   - `repo_url` 前缀：必须以 `https://github.com/` 开头
   - `setup[*].env` 与 `start.env` 不得包含第 3 节列出的 `PROTECTED_MANIFEST_ENV_KEYS`
6. **运行验证 / Verify**：运行 `cargo test -p fictil-agent --test curated_recipes` 与 `cargo test --workspace`，确保目录校验、编译期嵌入清单解析与离线回归测试全部通过。
