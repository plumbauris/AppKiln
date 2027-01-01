# `fictil.manifest.json` v1 字段规范与配方投稿指南 / Manifest Schema Reference

本文档与 `crates/fictil-core/src/manifest.rs` 及 `crates/fictil-core/src/permissions.rs` 保持严格一致，描述 Fictil（软陶）应用蓝图清单 `fictil.manifest.json`（v1）的完整结构、可选扩展字段、蓝图/本机态边界、环境变量安全限制及精选配方提交流程。

This document mirrors `crates/fictil-core/src/manifest.rs` and `crates/fictil-core/src/permissions.rs`, describing the `fictil.manifest.json` v1 blueprint format, optional v0.4+ extension fields, blueprint vs. machine-local state separation, protected environment keys, and curated recipe submission workflow.

- **Schema URL**：`https://fictil.dev/schemas/manifest-v1.json`
- **Schema Version**：`1`（`MANIFEST_SCHEMA_VERSION`）
- **编码要求 / Encoding**：UTF-8。`FictilManifest::load` 在解析前会自动剥离可选前导 UTF-8 BOM（`\u{feff}`），兼容 Windows PowerShell 5.1 等工具生成的文件。
- **向后兼容 / Compatibility**：所有 M8-A 新增扩展字段均为可选并带有稳定默认值；既有 v0.1–v0.3 清单无需任何修改即可直接通过校验与运行。

---

## 1. 顶层字段参考 / Top-Level Fields

JSON 顶层使用 `camelCase` 键名（枚举值如 `kind`、`appMode`、`readiness.type`、`isolationLevel`、`networkPolicy`、`triggers[*].input.kind` 使用 `snake_case`）：

| 字段 / Field | 类型 / Type | 必填 / Required | 说明 / Description |
| :--- | :--- | :---: | :--- |
| `$schema` | `string` | 是 / Yes | 固定推荐值 `"https://fictil.dev/schemas/manifest-v1.json"` |
| `schemaVersion` | `number` (`u32`) | 是 / Yes | 必须等于 `1` |
| `id` | `string` | 是 / Yes | 应用唯一标识。长度 `1..=64`，以 ASCII 字母或数字开头，仅允许 ASCII 字母、数字、`-`、`_`（确保 `Fictil.App.<id>` 远低于 Windows AUMID 128 字符上限） |
| `name` | `string` | 是 / Yes | 展示名称（`trim()` 后不可为空） |
| `kind` | `"web" \| "native_gui" \| "cli" \| "service"` | 是 / Yes | `"web"`：Web 界面与本地网关托管；`"native_gui"`：原生桌面 GUI；`"cli"`：命令行工具（可搭配 CLI-to-Web 包装或终端窗口）；`"service"`：后台本地服务 |
| `appMode` | `"source" \| "prebuilt_exe"` | 否（默认 `"source"`） | `"source"`：源码导入与构建运行（默认，序列化时省略）；`"prebuilt_exe"`：便携 `.exe`/ZIP 二进制托管 |
| `runtimes` | `RuntimeSpec` | 是 / Yes | 便携运行时与数据驱动工具链声明：`{ "node"?: string, "python"?: string, "toolchains"?: Record<string, string> }` |
| `requiredSecrets` | `SecretRequirement[]` | 否（默认 `[]`） | 声明应用运行所需密钥（见下文） |
| `setup` | `ManifestCommand[]` | 否（默认 `[]`） | 首次装配时顺序执行的安装命令列表 |
| `start` | `ManifestCommand` | 是 / Yes | 主启动命令；当 `services` 为空时 `start.cmd`（`trim()` 后）不可为空 |
| `build` | `BuildSpec \| null` | 否（省略或 `null`） | 可选构建配置；存在时 `build.cmd` 不可为空，且 `staticDist` 与 `outputBinary` 至少指定其一 |
| `services` | `ServiceSpec[]` | 否（默认 `[]`） | 可选多进程服务编排列表（如前后端分离或本地微服务组合） |
| `routes` | `RouteRule[]` | 否（默认 `[]`） | 可选多前缀网关路由表（与 `services` 或静态目录联动） |
| `readiness` | `ReadinessSpec` | 是 / Yes | 启动探活配置（按 `type` 区分 `"http"` 与 `"window"`） |
| `window` | `WindowSpec` | 是 / Yes | 初始窗口规格：`{ "width": u32, "height": u32, "title": string }` |
| `widget` | `WidgetSpec \| null` | 否（省略或 `null`） | 可选桌面小组件尺寸、透明背景与默认层级配置 |
| `declaredPermissions` | `DeclaredPermissions \| null` | 否（省略或 `null`） | 可选蓝图权限声明（隔离级别、网络策略、允许域名、能力集、文件关联与 OAuth Scheme） |
| `triggers` | `TriggerRule[]` | 否（默认 `[]`） | 可选上下文触发规则（按文件后缀、剪贴板文本/图片或正则呼起应用） |
| `shutdown` | `ShutdownSpec \| null` | 否（省略或 `null`） | 可选优雅退出配置（如原生/系统工具 `WM_CLOSE` 超时时间） |
| `userdataPaths` | `string[]` | 否（默认 `[]`） | 需要纳入三桶运行数据冷备与回滚保护的相对路径/通配模式（如 `["data", "*.sqlite", "*.db"]`） |
| `source` | `SourceMeta` | 是 / Yes | 导入来源元数据：`{ "type": string, "url"?: string, "importedAt": string }` |

---

## 2. 子结构定义 / Nested Objects

### `RuntimeSpec`

保留原有 `node` / `python` 字段以 100% 兼容旧清单，同时支持数据驱动扩展 `toolchains`（通过 `effective_toolchains()` 合并，`toolchains` 同名键优先）：

```json
{
  "node": "22",
  "python": null,
  "toolchains": {
    "go": "1.24",
    "rust": "stable"
  }
}
```

- `toolchains` 键名长度 `1..=32`，仅允许 ASCII 字母、数字、`-`、`_`，版本号不可为空。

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
| `env` | `Record<string, string>` | 否 | `{}` | 额外环境变量（**禁止覆盖受保护键**，见第 4 节） |

### `BuildSpec`

| 字段 / Field | 类型 / Type | 必填 | 说明 / Description |
| :--- | :--- | :---: | :--- |
| `cmd` | `string` | 是 | 构建命令（如 `"pnpm"`、`"go"`、`"cargo"`） |
| `args` | `string[]` | 否（默认 `[]`） | 构建参数（如 `["build"]`） |
| `staticDist` | `string` | 否* | 静态产物目录（相对 `workspace/`，如 `"dist"`、`"build"`）；固化后优先走内置静态托管秒启 |
| `outputBinary` | `string` | 否* | 编译输出二进制路径（相对 `workspace/`，如 `"bin/app.exe"`） |

> \* 当 `build` 存在时，`staticDist` 与 `outputBinary` **至少需提供一个非空安全相对路径**，禁止绝对路径、`..` 逃逸以及 `.fictil` / `.git` 元数据目录。

### `ServiceSpec` 与 `RouteRule`

用于多进程服务（如前后端分离、后端 API + 静态前端）与网关多前缀路由：

```json
{
  "services": [
    {
      "name": "api",
      "cmd": "go",
      "args": ["run", "./cmd/server", "--port", "{{PORT}}"],
      "cwd": "backend",
      "readiness": { "type": "http", "url": "http://127.0.0.1:{{PORT}}/health", "timeoutSec": 30 },
      "dependsOn": []
    }
  ],
  "routes": [
    { "pathPrefix": "/api", "service": "api", "stripPrefix": false },
    { "pathPrefix": "/", "staticDist": "frontend/dist", "stripPrefix": false }
  ]
}
```

- `ServiceSpec`：`name`（`1..=32` 唯一标识符）、`cmd`、`args`、`cwd`、`env`（遵守受保护键校验）、`readiness`、`dependsOn`（必须引用已声明服务且不可自依赖）。
- `RouteRule`：`pathPrefix`（必须以 `/` 开头）、`service` 与 `staticDist` 二选一（互斥），以及可选 `stripPrefix`（默认 `false`）。

### `DeclaredPermissions`

表达应用蓝图**声明申请**的权限范围（**绝不包含本机路径或本机 SID**）：

| 字段 / Field | 类型 / Type | 默认值 | 说明 / Description |
| :--- | :--- | :---: | :--- |
| `isolationLevel` | `"appcontainer" \| "userland_compat" \| "host_user" \| "host_admin"` | `"appcontainer"` | 期望隔离级别（旧清单省略 `declaredPermissions` 时按兼容策略回落至 `userland_compat`） |
| `networkPolicy` | `"offline" \| "allowlist" \| "full"` | `"offline"` | 期望网络出站策略 |
| `allowedDomains` | `string[]` | `[]` | `allowlist` 模式下的域名白名单（支持 `*.example.com`，禁止协议头、端口与路径） |
| `capabilities` | `CapabilitySet` | 全 `false` | `{ "gpu", "audio", "camera", "microphone", "clipboard", "interAppScopes": string[] }` |
| `fileAssociations` | `string[]` | `[]` | 支持打开的文件扩展名（须以 `.` 开头，如 `[".md", ".json"]`） |
| `oauthSchemes` | `string[]` | `[]` | 可选自定义 URI Scheme 回调（禁止抢占 `http`、`https`、`file`、`ms-settings`、`cmd`、`powershell`、`javascript`、`data` 等系统保留协议） |

### `TriggerRule`

声明上下文触发规则（支持文件后缀、剪贴板内容或正则匹配）：

```json
{
  "triggers": [
    {
      "id": "open-markdown",
      "label": "编辑 Markdown",
      "input": { "kind": "file_extensions", "extensions": [".md", ".markdown"] }
    },
    {
      "id": "format-json",
      "label": "格式化 JSON",
      "input": { "kind": "clipboard_text" }
    }
  ]
}
```

- `id`：`1..=64` 字符（ASCII 字母、数字、`-`、`_`），清单内不可重复。
- `input.kind`：
  - `"file_extensions"`：附带非空 `extensions: string[]`（每项以 `.` 开头）
  - `"clipboard_text"`：匹配剪贴板文本
  - `"clipboard_image"`：匹配剪贴板图片
  - `"regex"`：附带 `pattern: string`（`1..=256` 字符，不含 NUL）

### `ShutdownSpec`

| 字段 / Field | 类型 / Type | 说明 / Description |
| :--- | :--- | :--- |
| `gracefulCloseTimeoutSec` | `number` (`u32`) | 停止应用时先发送优雅退出信号（如 `WM_CLOSE`）并等待的秒数（范围 `1..=60`），超时后再执行进程树强杀 |

### `WidgetSpec`

| 字段 / Field | 类型 / Type | 默认值 | 说明 / Description |
| :--- | :--- | :---: | :--- |
| `defaultWidth` / `defaultHeight` | `u32` | `320` / `240` | 桌面小组件默认宽高（须在 `minWidth..=3840`、`minHeight..=2160` 内） |
| `minWidth` / `minHeight` | `u32` | `220` / `140` | 最小宽高（下限 `120` × `80`） |
| `transparent` | `boolean` | `true` | 是否允许透明无边框背景 |
| `defaultLayer` | `"desktop" \| "top"` | `"desktop"` | 默认贴附桌面底层或置顶悬浮 |

### `ReadinessSpec`

两种标签形态（`tag = "type"`）：

1. **HTTP 探活（Web / Service 应用）**：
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

## 3. 蓝图与本机态分离规范 / Blueprint vs. Machine-Local State Boundary

为支持未来的配方分享、跨设备同步与安全审计，Fictil 严格拆分**可移植应用蓝图**与**本机运行态**：

| 维度 | 可移植蓝图（Portable Blueprint） | 本机运行态（Machine-Local State） |
| :--- | :--- | :--- |
| **存储位置** | `<sandbox>/fictil.manifest.json`（及 `workspace/` 源码、`refs/fictil/upstream` 上游基线轨道） | `<sandbox>/.fictil/local-state.json`、`registry.db`（`app_permissions` / `network_audit_events`）、DPAPI 密钥库 |
| **包含内容** | 应用元数据、`runtimes`、`setup`/`build`/`start`/`services`/`routes`、`declaredPermissions`、`triggers`、`userdataPaths` | `driverId` 覆盖、`appcontainerSid`、用户明确授权的本机目录 `grantedFolders`、`permissionsOverride`、`localDownloadDir`、`pinnedUpstreamRev`、`approvedStartHash` |
| **绝对路径与密钥** | **严禁出现**宿主机绝对路径、本机 SID、本机用户名或明文密钥 | 允许保存经用户授权的本机路径与本机 SID，写入前自动校验并拒绝符号链接/NTFS 重解析点 |
| **同步与导出策略** | 可打包为配方或通过 `apps.sync_id`（UUID）跨设备同步；本地无云端强制依赖（Local-First） | **永不导出、永不随配方分享、永不上传云端**；重装或换机后按本机安全策略重新审批 |

---

## 4. 受保护的环境变量 / Protected Manifest Environment Keys

清单中的 `setup[*].env`、`start.env` 与 `services[*].env` **禁止设置或覆盖**以下键（ASCII 不区分大小写匹配，定义于 `PROTECTED_MANIFEST_ENV_KEYS`）。Fictil 的密钥库与 BYOK 代理会通过受信任层单独注入：

- **系统与路径**：`PATH`, `PATHEXT`, `COMSPEC`, `SYSTEMROOT`, `WINDIR`, `PROGRAMDATA`, `HOME`, `USERPROFILE`, `HOMEDRIVE`, `HOMEPATH`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, `TMP`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`, `XDG_STATE_HOME`, `FICTIL_DATA_DIR`
- **包管理器缓存与镜像**：`UV_CACHE_DIR`, `UV_PYTHON_INSTALL_DIR`, `UV_INDEX_URL`, `UV_PYTHON_INSTALL_MIRROR`, `PIP_CACHE_DIR`, `PIP_INDEX_URL`, `NPM_CONFIG_CACHE`, `NPM_CONFIG_REGISTRY`, `PNPM_HOME`, `PNPM_STORE_DIR`, `PNPM_STORE_PATH`, `PNPM_CONFIG_STORE_DIR`, `PNPM_CONFIG_CACHE_DIR`, `PNPM_CONFIG_REGISTRY`, `PNPM_CONFIG_BLOCK_EXOTIC_SUBDEPS`, `PNPM_CONFIG_STRICT_DEP_BUILDS`, `PNPM_CONFIG_VERIFY_DEPS_BEFORE_RUN`, `PNPM_CONFIG_DANGEROUSLY_ALLOW_ALL_BUILDS`, `PNPM_CONFIG_PM_ON_FAIL`, `COREPACK_HOME`
- **网络代理与 TLS 根证书**：`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`
- **运行时注入与动态加载**：`NODE_OPTIONS`, `NODE_PATH`, `NODE_EXTRA_CA_CERTS`, `NODE_TLS_REJECT_UNAUTHORIZED`, `PYTHONSTARTUP`, `PYTHONHOME`, `PYTHONPATH`, `PYTHONUSERBASE`, `PYTHONNOUSERSITE`, `LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`
- **Git 行为覆盖**：`GIT_SSH_COMMAND`, `GIT_EXEC_PATH`, `GIT_TEMPLATE_DIR`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT`
- **模型端点与 API 密钥**：`OPENAI_BASE_URL`, `OPENAI_API_BASE`, `ANTHROPIC_BASE_URL`, `GEMINI_API_BASE`, `GOOGLE_GEMINI_BASE_URL`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`

---

## 5. 完整示例 / Worked Examples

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

## 6. 精选配方投稿流程 / Recipe Submission Guide

1. **确认兼容边界 / Check compatibility**：精选配方须与当前稳定里程碑支持的运行时和沙盒能力匹配（当前支持免编译 Web / 全栈与预编译 Wheel Python GUI；后续随 M9/M10 逐步开放 Go / Rust / C++ 与便携 `.exe` 配方）。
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
   - `setup[*].env`、`start.env` 与 `services[*].env` 不得包含第 4 节列出的 `PROTECTED_MANIFEST_ENV_KEYS`
6. **运行验证 / Verify**：运行 `cargo test -p fictil-agent --test curated_recipes` 与 `cargo test --workspace`，确保目录校验、编译期嵌入清单解析与离线回归测试全部通过。
