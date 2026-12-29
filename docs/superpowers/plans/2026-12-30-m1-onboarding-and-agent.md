# AppKiln M1: Source Onboarding, Secrets/BYOK Proxy & AI Zero-Config Runner Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver AppKiln's M1 end-to-end "Source -> Sandbox -> Zero-Config Launch" pipeline: verified portable runtimes, per-app DPAPI secret storage with log redaction and a local revocable-token BYOK proxy, three native Rust streaming multimodal LLM providers (OpenAI-Compatible, Anthropic, Gemini), a deterministic 3-tier `ToolPolicyGate`, a multi-source importer (Git URL, local folder, ZIP, and 2 built-in blank templates) with Tier 1/1.5/2+ compatibility pre-screening, a self-healing Onboarding Agent (up to 5 auto-repair rounds), daemon job orchestration in `appkilnd`, and the bilingual Studio Import / Secret / Approval / App Library UI.

**Architecture:** A new `crates/kiln-agent` crate owns all AI orchestration (`LlmProvider`, `AgentBackend`, `ToolPolicyGate`, `SecretRedactor`, `SourceImporter`, `CompatibilityScanner`, and `OnboardingOrchestrator`) in-process inside `appkilnd`, guaranteeing every AI file edit and command passes through deterministic Rust policy enforcement before touching `WinUserlandSandbox` or `SnapshotEngine`. `kiln-gateway` upgrades its M0 `/v1/byok/{app_id}/*` stub into a live streaming OpenAI-compatible proxy backed by per-app revocable tokens so imported open-source AI apps can reuse the user's BYOK credentials without ever seeing the real API key.

**Tech Stack:** Rust 1.100 (`x86_64-pc-windows-msvc`, Tokio, Reqwest `native-tls`, Hyper/Axum, Rusqlite, Win32 DPAPI & Job Objects), Tauri v2, React 19 + TypeScript + Vite + Tailwind CSS v4 + `i18next`, pnpm 12, Windows 10 1903+ / Windows 11 Home Edition.

**Spec:** `docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md`

## Global Constraints

- Target OS: Windows 10 1903+ / Windows 11 x64, full Windows Home Edition compatibility, zero administrator privileges required.
- No kernel drivers, no DLL injection, no global API hooks.
- License: `Apache-2.0`; UI i18n maintains strict `zh-CN` / `en` key parity from day 1.
- Never fabricate SHA-256 digests: `RuntimeCatalog::default_windows_x64()` pins only checksums fetched and verified from official upstream release checksum files (Node `SHASUMS256.txt`, Astral `uv` `.sha256`, pnpm release digest, Git for Windows release checksums).
- Per-app secrets live exclusively in `<sandbox>/.kiln/secrets.dpapi` (global BYOK secrets in `<KilnRoot>/config/secrets.dpapi`); keys are never passed through AI chat messages, never read from `.env*` by AI tools (except `.env.example`/`.env.template`/`.env.sample`), and always scrubbed via `SecretRedactor` (`[REDACTED_SECRET]`) before reaching LLM prompts or UI logs.
- Local BYOK proxy (`/v1/byok/<app_id>/*`) uses revocable per-app bearer tokens (`kiln-tok-<random>`) verified with constant-time comparison and bound to `app_id`; real upstream API keys never enter sandbox env or disk; revoking/uninstalling invalidates tokens immediately.
- `ToolPolicyGate` enforces hard write boundaries inside `<sandbox>/workspace/` (blocking symlinks and Windows NTFS junctions via `FILE_ATTRIBUTE_REPARSE_POINT`), blocks writes to `.kiln/`, and classifies commands into Green (allow), Yellow (pause for human-language approval card: `allow_once` / `trust_session` / `deny`), and Red (hard deny).
- Pre-flight compatibility scanner rejects Tier 2+ unsupported repos (pure Rust/C++/C#/Go compiled repos, Docker/Postgres/Redis hard dependencies, heavy native `node-gyp`) with a bilingual explanation BEFORE consuming LLM tokens.
- Self-healing Onboarding Agent caps automatic repair rounds at `5` by default and commits a Shadow Git snapshot on import and on first working run.
- Built-in blank templates (`blank-web-vite`, `blank-python-gui`) and pre-manifested repos support a deterministic fast-path so users can launch them even without configuring an AI API key.

## Review Focus

1. **Shell metacharacter / flag smuggling past Green command allowlist** (pinned in Task 4): AI attempts `pnpm install && powershell -c ...`, `node -e "require('fs').readFileSync('C:\\Users\\...\\.ssh\\id_rsa')"`, `vite --host 0.0.0.0`, or `git clone --upload-pack=...` -> `ToolPolicyGate` never green-lights shell chaining, `0.0.0.0` binding, arbitrary inline `-e`/`-c` outside safe forms, or `.ssh`/system paths (classified Yellow or Red with deterministic tests).
2. **NTFS junction & `.env` read bypass in AI file tools** (pinned in Task 4): An NTFS junction (`mklink /J`) inside `workspace/escape` pointing outside the sandbox, or an AI tool call requesting `.env`, `.env.local`, `../.kiln/secrets.dpapi`, or `sub/.env.production` -> hard-rejected while `.env.example` remains readable.
3. **BYOK proxy cross-app token replay & SSE streaming without key leak** (pinned in Task 2): Token issued for `app-a` sent to `/v1/byok/app-b/chat/completions` returns `403`, revoked token returns `401`, SSE chunks stream incrementally without buffering the whole response, and upstream error bodies echoing the real API key are scrubbed before returning to the sandboxed app.
4. **Zip Slip / symlink escape & dangerous git URL flags during import** (pinned in Task 5): Importing a `.zip` with `../../evil.txt` or symlink entries, a local directory containing an escaping NTFS junction, or a git URL starting with `-` / `--upload-pack=` / `ext::` -> rejected cleanly before copying/cloning.
5. **Onboarding cancellation & daemon shutdown process cleanup** (pinned in Task 6 & Task 7): Cancelling an in-flight onboarding job (or shutting down `appkilnd` while an app is running) kills all child processes via `WinUserlandSandbox::terminate_tree()`, clears gateway routes, and leaves zero orphan processes or stale `running_apps`.

---

## File Map

```text
AppKiln/
├── crates/
│   ├── kiln-core/src/
│   │   ├── settings.rs                    # + AiProviderKind, AiConfig on Settings (serde default)
│   │   ├── root.rs                        # + KilnRoot::try_app_secrets_path(app_id)
│   │   └── redactor.rs                    # SecretRedactor (longest-first + URL-encoded scrubbing)
│   ├── kiln-sandbox/src/
│   │   └── runtime.rs                     # Pinned verified Windows x64 SHA-256s, .version check in resolve_installed, github_proxy_prefix
│   ├── kiln-gateway/src/
│   │   ├── byok.rs                        # ByokProxyTable, constant-time token check, OpenAI-compat SSE forwarder
│   │   ├── proxy.rs                       # Wire /v1/byok/{app_id}/* to byok.rs
│   │   └── server.rs                      # Expose register_byok_token / revoke_byok_token
│   └── kiln-agent/
│       ├── Cargo.toml
│       └── src/
│           ├── lib.rs
│           ├── error.rs                   # AgentError
│           ├── backend.rs                 # AgentBackend trait (reserved for future external CLI engines)
│           ├── provider/
│           │   ├── mod.rs                 # LlmProvider trait, ChatMessage, ContentPart, ToolDefinition, LlmStreamEvent
│           │   ├── sse.rs                 # Incremental UTF-8-safe SSE frame parser
│           │   ├── openai.rs              # OpenAI-compatible streaming provider
│           │   ├── anthropic.rs           # Anthropic Messages streaming + prompt caching provider
│           │   └── gemini.rs              # Google Gemini SSE streaming provider
│           ├── policy.rs                  # ToolPolicyGate (path anti-escape, .env block, 3-tier classifier, ApprovalPrompter)
│           ├── tools.rs                   # Sandboxed workspace tools (read/write/patch/list/search/run_cmd/write_manifest)
│           ├── scanner.rs                 # Tier 1 / 1.5 / 2+ CompatibilityScanner + .env.example secret detector
│           ├── importer.rs                # Git URL / Local Dir / ZIP / Built-in Template importer
│           └── onboarding.rs              # OnboardingOrchestrator (fast-path + LLM self-healing loop <= 5 rounds)
├── recipes/templates/
│   ├── blank-web-vite/                    # Minimal self-contained React/Vite/Tailwind + kiln.manifest.json starter
│   └── blank-python-gui/                  # Minimal Tkinter/CustomTkinter + kiln.manifest.json starter
├── apps/
│   ├── appkilnd/src/
│   │   ├── daemon.rs                      # Wire M1 RPCs, BYOK proxy, runtime install, clean sandbox shutdown
│   │   ├── jobs.rs                        # OnboardingJobManager (async job state, log ring buffer, approval/secret gates)
│   │   └── app_runner.rs                  # ManagedAppSupervisor (launch_app/stop_app, WebView2 runner + native GUI)
│   ├── appkiln-studio/src/
│   │   ├── main.rs                        # Register M1 Tauri commands
│   │   └── commands.rs                    # M1 Tauri command bridges (import, onboarding poll/approval/secrets, launch/stop, AI settings)
│   └── web-ui/src/
│       ├── lib/kilnApi.ts                 # Typed M1 command wrappers & models
│       ├── i18n/locales/{zh-CN,en}.json   # Full M1 bilingual strings (strict key parity)
│       ├── components/
│       │   ├── ImportModal.tsx            # 4-tab importer (Git URL / Local Dir / ZIP / Blank Templates)
│       │   ├── OnboardingDrawer.tsx       # Live phases, redacted logs, compatibility card, cancel
│       │   ├── ApprovalCard.tsx           # Human-language Yellow approval card (allow once / trust session / deny)
│       │   ├── AppSecretsModal.tsx        # Native DPAPI secret inputs + BYOK local proxy opt-in
│       │   └── AiSettingsModal.tsx        # Provider (OpenAI/Anthropic/Gemini), base URL, model ID, DPAPI key
│       └── pages/StudioDashboard.tsx      # Upgraded with App Library, Import CTA, AI Settings & runtime download triggers
```

---

### Task 1: `kiln-core` AI Config, Per-App Secret Paths & `SecretRedactor` + `kiln-sandbox` Verified Runtime Checksums

**Files:**
- Create: `crates/kiln-core/src/redactor.rs`
- Modify: `crates/kiln-core/src/{lib.rs,settings.rs,root.rs}`
- Modify: `crates/kiln-sandbox/src/runtime.rs`
- Test: `crates/kiln-core/tests/core_primitives.rs`
- Test: `crates/kiln-sandbox/tests/runtime_manager.rs`

**Interfaces:**
- Consumes: existing `kiln-core`, `kiln-sandbox`
- Produces:
  - `kiln_core::AiProviderKind::{OpenAiCompatible, Anthropic, Gemini}`
  - `kiln_core::AiConfig { provider: AiProviderKind, model: String, base_url: Option<String> }` (added to `Settings` with `#[serde(default)]`)
  - `KilnRoot::try_app_secrets_path(&self, app_id: &str) -> Result<PathBuf, KilnCoreError>` (`<sandbox>/.kiln/secrets.dpapi`)
  - `KilnRoot::try_app_logs_dir(&self, app_id: &str) -> Result<PathBuf, KilnCoreError>` (`<sandbox>/.kiln/logs`)
  - `kiln_core::SecretRedactor::new(secrets: impl IntoIterator<Item = String>) -> Self`
  - `SecretRedactor::redact(&self, input: &str) -> String` (replaces any secret `len >= 4` and its percent-encoded form, longest-first, with `"[REDACTED_SECRET]"`)
  - `RuntimeCatalog::default_windows_x64()` populated with real, upstream-verified 64-hex SHA-256 checksums for `uv`, `node`, `pnpm`, `MinGit`
  - `RuntimeManager::resolve_installed(&self, kind: RuntimeKind) -> Option<PathBuf>` verifying `.version` marker parity
  - `RuntimeManager::ensure_runtime_with_config(&self, kind: RuntimeKind, mirror: MirrorPreset, mirror_config: &MirrorConfig, progress: Option<ProgressSink>) -> Result<PathBuf, SandboxError>` supporting `github_proxy_prefix` for `MirrorPreset::Custom`

- [ ] **Step 1: Write failing tests in `crates/kiln-core/tests/core_primitives.rs` and `crates/kiln-sandbox/tests/runtime_manager.rs`**

Assert:
- `Settings` deserializes older M0 JSON (without `ai` field) using sensible defaults (`OpenAiCompatible`, empty/default model), and round-trips `AiConfig` with `Anthropic`/`Gemini`/`baseUrl`.
- `KilnRoot::try_app_secrets_path("demo1")` returns `<root>\sandboxes\demo1\.kiln\secrets.dpapi` and rejects `"../evil"`.
- `SecretRedactor::new(["sk-1234567890", "sk-1234", "abc", "tok+a/b=c"])` redacts `"Authorization: Bearer sk-1234567890 key=tok%2Ba%2Fb%3Dc abc"` to `"Authorization: Bearer [REDACTED_SECRET] key=[REDACTED_SECRET] abc"` (longest-first, URL-encoded variant scrubbed, short `< 4`-char strings ignored).
- Every asset in `RuntimeCatalog::default_windows_x64()` has a valid non-empty 64-char hex `sha256`.
- `RuntimeManager::resolve_installed` returns `None` if `.version` marker is missing or mismatched, and `Some(path)` only when `.version` matches the catalog version.
- `MirrorPreset::Custom` with `github_proxy_prefix = Some("https://proxy.example/")` rewrites `https://github.com/...` URLs before trying raw URLs.

- [ ] **Step 2: Run tests to confirm RED**

Run: `cargo test -p kiln-core; cargo test -p kiln-sandbox`
Expected: FAIL with missing types/methods and empty `sha256` assertion failure.

- [ ] **Step 3: Fetch & verify real upstream SHA-256 digests and implement changes**

Verify official checksums from upstream release endpoints (`nodejs.org/dist/v22.14.0/SHASUMS256.txt`, GitHub release checksums/API digests for `uv`, `pnpm`, `MinGit`), record the verified source URLs in code comments, and implement `redactor.rs`, `Settings.ai`, `KilnRoot` helpers, `resolve_installed` version check, and `github_proxy_prefix` URL rewriting.

- [ ] **Step 4: Run tests to confirm GREEN with zero warnings**

Run: `cargo test -p kiln-core; cargo test -p kiln-sandbox`
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add crates/kiln-core crates/kiln-sandbox
git commit -m "feat(core,sandbox): add AiConfig, SecretRedactor, per-app secret paths, and verified runtime checksums"
```

---

### Task 2: Local BYOK Temporary-Token Streaming Proxy (`kiln-gateway::byok`)

**Files:**
- Create: `crates/kiln-gateway/src/byok.rs`
- Modify: `crates/kiln-gateway/Cargo.toml`
- Modify: `crates/kiln-gateway/src/{lib.rs,proxy.rs,server.rs}`
- Test: `crates/kiln-gateway/tests/byok_proxy.rs`

**Interfaces:**
- Consumes: `kiln_core::{validate_app_id, AiProviderKind, SecretRedactor}`
- Produces:
  - `ByokUpstreamConfig { provider: AiProviderKind, base_url: String, api_key: String, default_model: Option<String> }`
  - `ByokLease { app_id: String, token: String, base_url: String }` (`token` format `kiln-tok-<32-hex>`, `base_url` format `http://127.0.0.1:<port>/v1/byok/<app_id>`)
  - `GatewayServer::issue_byok_token(&self, app_id: &str, upstream: ByokUpstreamConfig) -> Result<ByokLease, GatewayError>`
  - `GatewayServer::revoke_byok_token(&self, app_id: &str)`
  - `GatewayServer::has_byok_token(&self, app_id: &str) -> bool`

- [ ] **Step 1: Write failing tests in `crates/kiln-gateway/tests/byok_proxy.rs`**

Spin up a local `axum` mock OpenAI-compatible upstream supporting `/chat/completions` (both JSON and `text/event-stream` SSE streaming) and `/models`, verifying:
1. Valid `kiln-tok-*` issued for `app-a` calling `POST http://127.0.0.1:<gw>/v1/byok/app-a/chat/completions` replaces `Authorization` with `Bearer <real_upstream_key>`, streams SSE chunks incrementally, and returns `200 OK`.
2. Replaying `app-a`'s token against `/v1/byok/app-b/chat/completions` returns `403 Forbidden`.
3. Missing/wrong token returns `401 Unauthorized`; revoking via `revoke_byok_token("app-a")` immediately causes `401 Unauthorized`.
4. If the mock upstream returns a `400`/`500` error body echoing `<real_upstream_key>`, the gateway scrubs it via `SecretRedactor` so `<real_upstream_key>` never reaches the sandboxed client!

- [ ] **Step 2: Run test to verify RED**

Run: `cargo test -p kiln-gateway --test byok_proxy`
Expected: FAIL with missing `ByokUpstreamConfig` / `issue_byok_token`.

- [ ] **Step 3: Implement `crates/kiln-gateway/src/byok.rs` and wire `/v1/byok/{app_id}/*` in `proxy.rs` & `server.rs`**

Key mechanics:
- Use constant-time byte comparison (`subtle` or XOR-fold equal-length comparison) when verifying `Authorization: Bearer <token>`.
- Enforce loopback-only access (already enforced by `handle_direct_request`), reject path traversal in subpath, strip hop-by-hop headers, stream request & response bodies (chunked SSE pass-through via `reqwest` stream -> `http_body_util::StreamBody`), and scrub error responses (`status >= 400`) through `SecretRedactor`.
- Support OpenAI-compatible upstream forwarding directly; if user's global provider is `OpenAiCompatible`, forward verbatim to `<base_url>/<subpath>` with `Authorization: Bearer <api_key>`. (If upstream `base_url` ends with `/v1`, avoid duplicating `/v1/v1`.)

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p kiln-gateway`
Expected: PASS (all unit + gateway_proxy + byok_proxy tests, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add crates/kiln-gateway Cargo.lock
git commit -m "feat(gateway): implement local revocable-token BYOK streaming proxy with error redaction"
```

---

### Task 3: `kiln-agent` Core Traits & Three Native Streaming Multimodal LLM Providers (`OpenAI`, `Anthropic`, `Gemini`)

**Files:**
- Create: `crates/kiln-agent/Cargo.toml`
- Create: `crates/kiln-agent/src/{lib.rs,error.rs,backend.rs}`
- Create: `crates/kiln-agent/src/provider/{mod.rs,sse.rs,openai.rs,anthropic.rs,gemini.rs}`
- Modify: `Cargo.toml` (add `crates/kiln-agent`)
- Test: `crates/kiln-agent/tests/llm_providers.rs`

**Interfaces:**
- Consumes: `kiln_core::{AiConfig, AiProviderKind}`
- Produces:
  - `AgentBackend` trait (`id`, `supports_policy_gate`) — extension point for future CLI bridges
  - `LlmProvider` trait (`provider_kind(&self) -> AiProviderKind`, `async fn stream_chat(&self, req: LlmRequest, sink: StreamSink, cancel: CancellationToken) -> Result<LlmResponse, AgentError>`)
  - `build_provider(config: &AiConfig, api_key: String) -> Result<Arc<dyn LlmProvider>, AgentError>`
  - Data model: `ChatMessage`, `Role::{System, User, Assistant, Tool}`, `ContentPart::{Text(String), ImagePngBase64 { data: String }, ToolCall(ToolCall), ToolResult(ToolResult)}`, `ToolDefinition { name, description, parameters_schema }`, `LlmStreamEvent::{TextDelta(String), ToolCallReady(ToolCall), Usage(TokenUsage), Done}`, `LlmResponse { text, tool_calls, usage, stop_reason }`

- [ ] **Step 1: Add `crates/kiln-agent` to workspace `Cargo.toml` and write failing tests in `crates/kiln-agent/tests/llm_providers.rs`**

Spin up local `axum` SSE mock servers for all 3 wire protocols:
1. **OpenAI Compatible** (`POST /v1/chat/completions`): verifies `Authorization: Bearer`, multimodal `image_url` (`data:image/png;base64,...`), streamed text deltas + multi-chunk tool-call argument assembly, and usage.
2. **Anthropic Messages** (`POST /v1/messages`): verifies `x-api-key`, `anthropic-version: 2023-06-01`, `cache_control: {"type": "ephemeral"}` on system block, base64 `image` source block, `content_block_start`/`input_json_delta` tool-call assembly.
3. **Google Gemini** (`POST /v1beta/models/{model}:streamGenerateContent?alt=sse`): verifies `x-goog-api-key` header (NOT in URL query!), `inlineData` image part, `functionCall` + `text` SSE parsing.
4. **Error & Cancellation**: verifies HTTP `401`/`429` return typed `AgentError::Auth`/`AgentError::RateLimited` (never echoing API key), and cancelling `CancellationToken` mid-stream aborts cleanly within 500ms.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p kiln-agent`
Expected: FAIL with missing `kiln_agent` items.

- [ ] **Step 3: Implement `sse.rs`, `provider/{mod,openai,anthropic,gemini}.rs`, `backend.rs`, `error.rs`, `lib.rs`**

Key notes:
- `sse.rs` handles multi-byte UTF-8 chunks split across TCP packets cleanly (accumulate raw bytes until `\n\n` / `\r\n\r\n` frame boundary before UTF-8 decoding).
- Never include raw API keys in any `AgentError` string or request URL.
- Support custom `base_url` cleanly for Ollama (`http://127.0.0.1:11434/v1` with optional empty API key on loopback Ollama!).

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p kiln-agent`
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/kiln-agent
git commit -m "feat(agent): add LlmProvider trait and native SSE streaming for OpenAI, Anthropic, and Gemini"
```

---

### Task 4: Deterministic `ToolPolicyGate` & Sandboxed Workspace Tools (`kiln-agent::policy` & `tools`)

**Files:**
- Create: `crates/kiln-agent/src/{policy.rs,tools.rs}`
- Modify: `crates/kiln-agent/src/lib.rs`
- Test: `crates/kiln-agent/tests/policy_and_tools.rs`

**Interfaces:**
- Consumes: `kiln_core::SecretRedactor`, `kiln_sandbox::{CommandSpec, SandboxContext, SandboxDriver}`
- Produces:
  - `PolicyDecision::{Allow, RequireApproval(ApprovalRequest), Deny { reason: String }}`
  - `ApprovalRequest { id: String, app_id: String, action_kind: String, title_zh: String, title_en: String, summary_zh: String, summary_en: String, impact_zh: String, impact_en: String, raw_command: String }`
  - `ApprovalDecision::{AllowOnce, TrustSession, Deny}`
  - `#[async_trait] pub trait ApprovalPrompter: Send + Sync { async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError>; }`
  - `ToolPolicyGate::new(sandbox_dir: PathBuf, app_id: String, prompter: Arc<dyn ApprovalPrompter>) -> Self`
  - `ToolPolicyGate::check_read_path(&self, rel_path: &str) -> Result<PathBuf, AgentError>`
  - `ToolPolicyGate::check_write_path(&self, rel_path: &str) -> Result<PathBuf, AgentError>`
  - `ToolPolicyGate::classify_command(&self, cmd: &str, args: &[String]) -> PolicyDecision`
  - `ToolPolicyGate::authorize_command(&self, cmd: &str, args: &[String]) -> Result<(), AgentError>`
  - `WorkspaceToolbox` exposing tool definitions & `execute(name, args_json) -> Result<String, AgentError>` for: `list_files`, `read_file`, `search_text`, `write_file`, `patch_file`, `delete_file`, `run_command`, `write_manifest` (with automatic `SecretRedactor` output scrubbing and tracking of created file paths for safe rollback!).

- [ ] **Step 1: Write failing tests in `crates/kiln-agent/tests/policy_and_tools.rs`**

Assert every critical security boundary:
1. **Path guard**:
   - Blocks `../.kiln/secrets.dpapi`, `.kiln/history.git/HEAD`, `C:\Windows\System32\drivers\etc\hosts`, and a real Windows NTFS junction (`mklink /J workspace\escape <outside_dir>`) on both read and write.
   - Blocks reading `.env`, `.env.local`, `sub/.env.production`, `secrets.dpapi` — while ALLOWING reading `.env.example`, `.env.template`, `.env.sample`.
2. **3-tier command classifier**:
   - **Green**: `pnpm install --frozen-lockfile`, `uv sync`, `uv pip install -r requirements.txt`, `python -m py_compile app.py`, `node --version`.
   - **Yellow**: `pnpm dev --host 0.0.0.0`, `powershell -File setup.ps1`, `curl https://example.com/tool.exe -o tool.exe`, `pnpm install && whoami` (shell chaining never Green!), `node -e "console.log(1)"`, bulk delete.
   - **Red**: `runas /user:admin cmd`, `reg add HKCU\Software\...`, `netsh advfirewall ...`, `schtasks /create ...`, reading `%USERPROFILE%\.ssh\id_rsa` or `C:\Windows\...`.
3. **Approval flow**:
   - Yellow command invokes `ApprovalPrompter`; `Deny` aborts command execution; `AllowOnce` allows once and re-prompts next time; `TrustSession` caches session trust for that `app_id` and skips subsequent Yellow prompts (while Red remains HARD DENIED!).
4. **Output redaction**:
   - `run_command` echoing a loaded secret returns `[REDACTED_SECRET]` to the agent.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p kiln-agent --test policy_and_tools`
Expected: FAIL with missing `ToolPolicyGate` / `WorkspaceToolbox`.

- [ ] **Step 3: Implement `crates/kiln-agent/src/policy.rs` and `crates/kiln-agent/src/tools.rs`**

Key notes:
- Check `FILE_ATTRIBUTE_REPARSE_POINT` (`0x0000_0400`) on every path ancestor between `workspace_dir` and target file/dir so NTFS junctions can never escape!
- On `write_file` / `patch_file`, enforce a reasonable max file read/write size cap (e.g., 1 MiB for LLM reads with line-range pagination `start_line`/`end_line`).
- Ensure `delete_file` inside `WorkspaceToolbox` rejects deleting `manifest.userdata_paths` or `.git/` and triggers Yellow approval for directory/batch deletion.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p kiln-agent`
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add crates/kiln-agent
git commit -m "feat(agent): add deterministic 3-tier ToolPolicyGate, NTFS-junction guard, and sandboxed tools"
```

---

### Task 5: Source Importer, Built-in Blank Templates & Compatibility Scanner (`kiln-agent::importer` & `scanner`)

**Files:**
- Create: `crates/kiln-agent/src/{importer.rs,scanner.rs}`
- Create: `recipes/templates/blank-web-vite/{kiln.manifest.json,package.json,index.html,vite.config.ts,src/main.tsx,src/App.tsx}` (or pure zero-build/Vite minimal starter)
- Create: `recipes/templates/blank-python-gui/{kiln.manifest.json,pyproject.toml,main.py}`
- Modify: `crates/kiln-agent/src/lib.rs`
- Test: `crates/kiln-agent/tests/importer_and_scanner.rs`

**Interfaces:**
- Consumes: `kiln_core::{AppKind, KilnManifest, KilnRoot, MirrorConfig, SecretRequirement}`
- Produces:
  - `ImportSource::{GitUrl { url: String }, LocalDir { path: PathBuf }, ZipFile { path: PathBuf }, Template { template_id: String }}`
  - `BuiltinTemplateInfo { id: String, name_zh: String, name_en: String, description_zh: String, description_en: String, kind: AppKind }`
  - `list_builtin_templates() -> Vec<BuiltinTemplateInfo>`
  - `ImportResult { app_id: String, name: String, sandbox_dir: PathBuf, workspace_dir: PathBuf, source_meta: SourceMeta }`
  - `async fn import_source(root: &KilnRoot, source: &ImportSource, preferred_name: Option<&str>, git_exe: &Path, mirror_config: &MirrorConfig) -> Result<ImportResult, AgentError>`
  - `CompatibilityVerdict::{Supported { tier: SupportTier, detected_stack: Vec<String>, suggested_kind: AppKind, has_existing_manifest: bool }, Unsupported { reason_zh: String, reason_en: String, detected_blockers: Vec<String> }}`
  - `ScanReport { verdict: CompatibilityVerdict, detected_secrets: Vec<SecretRequirement>, key_files: Vec<String> }`
  - `scan_workspace(workspace_dir: &Path) -> Result<ScanReport, AgentError>`

- [ ] **Step 1: Write failing tests in `crates/kiln-agent/tests/importer_and_scanner.rs`**

Assert:
1. Importing from a local bare git repo (`file://...` allowed in test/local clone helper, rejecting `--upload-pack=` / `ext::` / leading `-` URLs) clones cleanly into `<KilnRoot>/sandboxes/<id>/workspace`.
2. Importing a local directory skips `node_modules/`/`.venv/`/`__pycache__/` and rejects an escaping NTFS junction.
3. Importing a `.zip` flattens a single top-level wrapper folder (e.g. `my-tool-main/package.json` -> `workspace/package.json`) and rejects Zip Slip (`../../evil.txt`).
4. Importing both built-in templates (`blank-web-vite`, `blank-python-gui`) produces valid workspaces with valid `kiln.manifest.json`.
5. `scan_workspace`:
   - Classifies Vite/React, Express+SQLite, Streamlit/Gradio, and Tkinter/PySide6 as `Supported` (Tier 1 / Tier 1.5).
   - Classifies pure `Cargo.toml` (Rust), `CMakeLists.txt` (C++), `*.csproj` (C#), and `docker-compose.yml` requiring Postgres/Redis as `Unsupported` with clear bilingual reasons.
   - Extracts `OPENAI_API_KEY` (with `supports_byok_proxy = true`) and `TAVILY_API_KEY` (with `supports_byok_proxy = false`) from `.env.example`.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p kiln-agent --test importer_and_scanner`
Expected: FAIL with missing `importer` / `scanner`.

- [ ] **Step 3: Create built-in blank templates under `recipes/templates/` (embedded via `include_str!` or loaded cleanly alongside binary) and implement `importer.rs` & `scanner.rs`**

Key notes:
- Embed both blank template file maps into `kiln-agent` (generated from/kept in sync with `recipes/templates/` via `include_str!`) so release binaries work from ANY install directory without needing relative repo paths!
- Generate short 8-char lowercase alphanumeric `app_id`s (e.g., first 8 hex chars of `Uuid::new_v4()` validated by `validate_app_id`, regenerating if colliding on disk).
- Validate Git URL strictly: must start with `https://` (or `http://127.0.0.1` / `file://` for local repos/tests), must never start with `-`, must not contain whitespace/control chars; always pass `--` before the URL in `git clone --depth 1 -- <url> <dest>`!

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p kiln-agent`
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add crates/kiln-agent recipes/templates
git commit -m "feat(agent): add multi-source importer, built-in blank templates, and Tier 1/1.5/2+ compatibility scanner"
```

---

### Task 6: `OnboardingOrchestrator` — Fast-Path + AI Zero-Config Self-Healing Loop (`kiln-agent::onboarding`)

**Files:**
- Create: `crates/kiln-agent/src/onboarding.rs`
- Modify: `crates/kiln-agent/src/lib.rs`
- Test: `crates/kiln-agent/tests/onboarding_flow.rs`

**Interfaces:**
- Consumes: Tasks 1–5 (`KilnRoot`, `KilnManifest`, `SecretRedactor`, `SandboxDriver`, `SnapshotEngine`, `LlmProvider`, `ToolPolicyGate`, `WorkspaceToolbox`, `import_source`, `scan_workspace`)
- Produces:
  - `OnboardingPhase::{Importing, Scanning, Unsupported, AwaitingSecrets, ProvisioningRuntimes, ConfiguringWithAi, InstallingDeps, Launching, SelfHealing { round: u32, max_rounds: u32 }, Ready, Failed, Cancelled}`
  - `OnboardingEvent` (phase changes, redacted log lines, approval requests, secret prompts, completion summary)
  - `#[async_trait] pub trait SecretPrompter: Send + Sync { async fn request_secrets(&self, app_id: &str, reqs: Vec<SecretRequirement>) -> Result<SecretSubmission, AgentError>; }`
  - `SecretSubmission { env_values: HashMap<String, String>, enable_byok_proxy: bool }`
  - `OnboardingConfig { max_repair_rounds: u32 /* default 5 */, max_agent_turns: u32 /* default 20 */, auto_install_runtimes: bool }`
  - `OnboardingOutcome { app_id: String, manifest: KilnManifest, running_handle: RunningSandboxHandle, origin: Option<String>, repair_rounds_used: u32 }`
  - `OnboardingOrchestrator::run(...) -> Result<OnboardingOutcome, AgentError>`

- [ ] **Step 1: Write failing tests in `crates/kiln-agent/tests/onboarding_flow.rs`**

Cover 5 realistic end-to-end flows using real `WinUserlandSandbox` + real `SnapshotEngine` + local mock `LlmProvider`:
1. **Unsupported Tier 2+ repo**: Importing a pure Rust `Cargo.toml` repo transitions straight to `Unsupported` with **0 LLM calls**.
2. **Deterministic Fast-Path (zero AI key needed)**: Importing a tiny local Python HTTP server fixture (with `kiln.manifest.json` using `python -m http.server {{PORT}}`) boots cleanly on `127.0.0.1:{{PORT}}`, passes `PortBroker::wait_http_ready`, creates Shadow Git snapshots, and terminates cleanly when stopped — with `provider = None`!
3. **Self-Healing Repair Loop**: Importing a broken Python web fixture (`syntax error` / missing port binding on launch) triggers `OnboardingAgent` with a scripted mock `LlmProvider` that receives the redacted stderr tail (<= 120 lines), patches the broken file via `patch_file`, re-launches, passes HTTP readiness on round 2, and commits `"Initial working setup"`!
4. **Secret Prompt & BYOK Proxy Gate**: Importing a fixture with `.env.example` containing `OPENAI_API_KEY` pauses at `AwaitingSecrets`, receives submitted secret via `SecretPrompter` (never passed to LLM!), writes `<sandbox>/.kiln/secrets.dpapi`, injects into sandbox env, and redacts the secret from all emitted `OnboardingEvent` logs.
5. **Cancellation Cleanup**: Cancelling `CancellationToken` mid-onboarding terminates any active sandbox Job Object cleanly and returns `AgentError::Cancelled`.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p kiln-agent --test onboarding_flow`
Expected: FAIL with missing `OnboardingOrchestrator`.

- [ ] **Step 3: Implement `crates/kiln-agent/src/onboarding.rs`**

Key notes:
- Always call `SnapshotEngine::init_or_sync` + `commit_snapshot("Imported source")` before any AI modification, and `commit_snapshot("Initial working setup")` once readiness succeeds.
- In the self-healing loop, cap stdout/stderr fed to the LLM to the last `120` lines, always scrubbed through `SecretRedactor`.
- Enforce `max_repair_rounds` (default `5`) and `max_agent_turns` so a confused model can never burn infinite tokens.
- For `kind: "native_gui"` readiness (`ReadinessSpec::Window`), poll `driver.list_pids(&handle.id)` + Win32 `EnumWindows` / `IsWindowVisible` until a visible top-level window belonging to any sandbox PID appears (or timeout expires)!

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p kiln-agent`
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add crates/kiln-agent
git commit -m "feat(agent): add OnboardingOrchestrator with fast-path, secret gate, and 5-round self-healing loop"
```

---

### Task 7: `appkilnd` M1 Orchestration — Async Onboarding Jobs, App Supervisor & BYOK/Secret RPCs

**Files:**
- Create: `apps/appkilnd/src/{jobs.rs,app_runner.rs}`
- Modify: `apps/appkilnd/{Cargo.toml,src/daemon.rs}`
- Test: `apps/appkilnd/tests/m1_onboarding_rpc.rs`

**Interfaces:**
- Consumes: `kiln-core`, `kiln-ipc`, `kiln-gateway`, `kiln-sandbox`, `kiln-snapshot`, `kiln-agent`
- Produces new `appkilnd` JSON-RPC methods:
  - `list_templates` -> `{ templates: Vec<BuiltinTemplateInfo> }`
  - `import_source` (`source_type`, `url`/`path`/`template_id`, `name?`) -> `{ job_id, app_id }`
  - `get_onboarding_job` (`job_id`) -> `{ job_id, app_id, phase, logs, compatibility?, pending_approval?, pending_secrets?, error?, origin? }`
  - `respond_approval` (`job_id`, `approval_id`, `decision`) -> `{ ok: true }`
  - `submit_app_secrets` (`app_id`, `job_id?`, `secrets`, `enable_byok_proxy`) -> `{ ok: true, byok_proxy_enabled: bool }`
  - `cancel_onboarding` (`job_id`) -> `{ ok: true }`
  - `launch_app` (`app_id`) -> `{ app_id, kind, origin?, runner_pid?, root_pid }`
  - `stop_app` (`app_id`) -> `{ ok: true }`
  - `get_app_logs` (`app_id`, `tail?`) -> `{ lines: Vec<String> }`
  - `get_app_secret_status` (`app_id`) -> `{ configured_keys: Vec<String>, byok_proxy_enabled: bool, required: Vec<SecretRequirement> }`
  - `revoke_byok_proxy` (`app_id`) -> `{ ok: true }`
  - `delete_app` (`app_id`) -> `{ ok: true }` (stops process tree, revokes BYOK token, removes gateway route, deletes sandbox dir + `registry.db` row)
  - `ensure_runtime` (`kind`) -> `{ ok: true, kind, binary_path }`

- [ ] **Step 1: Add `kiln-agent` & `kiln-snapshot` deps to `apps/appkilnd/Cargo.toml` and write failing integration test `apps/appkilnd/tests/m1_onboarding_rpc.rs`**

Test against a live spawned `appkilnd` process over Named Pipe:
1. `list_templates` returns `blank-web-vite` and `blank-python-gui`.
2. `import_source` on a local runnable Python HTTP fixture runs asynchronously to `Ready`, registers the app as `Draft` in `list_apps`, serves live HTTP at `http://<app_id>.kiln.local/` via `kiln-gateway`, keeps `appkilnd` alive while running, and returns redacted logs via `get_app_logs`.
3. `submit_app_secrets` with `enable_byok_proxy: true` persists per-app secrets in `<sandbox>/.kiln/secrets.dpapi`, enables `/v1/byok/<app_id>/*`, and `revoke_byok_proxy` immediately returns `401`.
4. `stop_app` kills the sandbox process tree via `WinUserlandSandbox::terminate_tree()`, and `delete_app` removes `<sandbox>` and `registry.db` row with zero residue.
5. Daemon `shutdown` terminates any still-running managed sandbox trees cleanly.

- [ ] **Step 2: Run test to verify RED**

Run: `cargo test -p appkilnd --test m1_onboarding_rpc`
Expected: FAIL with method-not-found / compile errors.

- [ ] **Step 3: Implement `apps/appkilnd/src/{jobs.rs,app_runner.rs}` and wire into `daemon.rs`**

Key notes:
- Keep `appkilnd` idle-exit paused while any onboarding job is active OR any managed app handle is running!
- In `apps/appkilnd/src/app_runner.rs`: `launch_app(app_id)` starts the sandbox backend via `WinUserlandSandbox::launch_app`, waits for readiness (`PortBroker::wait_http_ready` for `Web`, or visible `HWND` for `NativeGui`), registers the route in `kiln-gateway` for `Web` apps, and spawns sibling `appkiln-runner.exe` (`--mode web --app-id <id> ...`) when `open_window != false` (default `true`, letting headless tests pass `open_window: false` while Studio/Launcher open the real WebView2 window). Track both backend `SandboxHandleId` and optional `runner_pid`; when the runner window closes, terminate the backend tree too so closing an app window cleanly stops its server!
- On daemon shutdown (after `ipc_server.serve` exits), iterate all active `ManagedAppSupervisor` handles and onboarding jobs, cancelling tokens and calling `terminate_tree` so zero child processes ever outlive `appkilnd`!
- Keep a per-app bounded ring buffer (e.g., last 500 redacted log lines) persisted to `<sandbox>/.kiln/logs/app.log`.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p appkilnd`
Expected: PASS (all existing `daemon_lifecycle` + new `m1_onboarding_rpc` tests, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkilnd Cargo.lock
git commit -m "feat(daemon): wire M1 onboarding jobs, managed app supervisor, per-app secrets and BYOK proxy RPCs"
```

---

### Task 8: Studio M1 UI — App Library, 4-Mode Importer, Secret Modal, Human-Language Approval Card & AI Settings (`apps/appkiln-studio` + `apps/web-ui`)

**Files:**
- Modify: `apps/appkiln-studio/src/{main.rs,commands.rs}`
- Modify: `apps/web-ui/src/lib/kilnApi.ts`
- Modify: `apps/web-ui/src/i18n/locales/{zh-CN,en}.json`
- Create: `apps/web-ui/src/components/{ImportModal.tsx,OnboardingDrawer.tsx,ApprovalCard.tsx,AppSecretsModal.tsx,AiSettingsModal.tsx}`
- Modify: `apps/web-ui/src/pages/StudioDashboard.tsx`
- Modify: `apps/web-ui/src/__tests__/i18n_and_validation.test.ts`

**Interfaces:**
- Consumes: Task 7 `appkilnd` RPCs
- Produces:
  - Tauri commands in `appkiln-studio`: `list_templates`, `import_source`, `get_onboarding_job`, `respond_approval`, `submit_app_secrets`, `cancel_onboarding`, `list_apps`, `launch_app`, `stop_app`, `get_app_logs`, `get_app_secret_status`, `revoke_byok_proxy`, `delete_app`, `ensure_runtime`, `list_secret_keys`
  - Bilingual React components wired cleanly into `StudioDashboard`:
    - **App Library section** (primary workspace focus): app cards with status badge (`Importing` / `Draft` / `Installed`), stack badge (`Web` / `Native GUI`), Launch (opens standalone `appkiln-runner` window for `Web` or focuses/launches native app), Stop, Logs, Secrets/BYOK settings, Delete Draft.
    - **Import Modal (`+ 导入源码 / Import Source`)**: 4 tabs — GitHub URL, Local Folder Path, ZIP Archive Path, Blank Templates (`blank-web-vite`, `blank-python-gui`).
    - **Onboarding Live Drawer**: step progress bar, redacted log stream, Unsupported Tier 2+ friendly card, inline **ApprovalCard** (human-language risk explanation + collapsible raw command + `仅允许本次` / `本次会话信任` / `拒绝`), inline **AppSecretsModal** trigger, Cancel button.
    - **AI Model Settings Modal**: choose OpenAI-Compatible (with Base URL + Model ID, quick presets for OpenAI / DeepSeek / OpenRouter / Ollama) / Anthropic / Gemini, save DPAPI API key, display configured key badges (never plaintext!).
    - Keep M0 Diagnostics & Verification collapsible/secondary below App Library so the Studio feels like a real product while keeping M0 diagnostics accessible.

- [ ] **Step 1: Add failing frontend unit tests in `apps/web-ui/src/__tests__/i18n_and_validation.test.ts`**

Add tests for:
- Strict `zh-CN` / `en` key parity across all new M1 keys (`import.*`, `onboarding.*`, `approval.*`, `secrets.*`, `aiSettings.*`, `apps.*`).
- Client-side Git URL / template validation helper (`validateImportSource`).

- [ ] **Step 2: Run frontend test to verify RED**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL on missing `validateImportSource` / locale keys.

- [ ] **Step 3: Implement Tauri command bridges in `apps/appkiln-studio` and all M1 UI components in `apps/web-ui`**

Key notes:
- Follow accessibility & visual polish lessons from M0 live testing: reserve height on inline validation rows (zero `onBlur` layout shift), no focus rings on `tabindex="-1"` headings, scroll-to-top on modal/drawer opens, and auto-refresh app list/status when launching or stopping apps.
- Keep zero `node_modules/` or `dist/` tracked in git.

- [ ] **Step 4: Run FULL M1 verification gate**

Run:
```powershell
pnpm --dir apps/web-ui test
pnpm --dir apps/web-ui build
cargo build -p appkiln-launcher
cargo test --workspace
cargo build --workspace
```
Expected: All Vitest tests PASS, Vite production build succeeds, ALL Rust workspace tests PASS (0 warnings), and all 4 binaries compile cleanly!

- [ ] **Step 5: Commit**

```powershell
git add apps/appkiln-studio apps/web-ui
git commit -m "feat(studio): add M1 app library, 4-mode importer, secret/BYOK modal, approval card, and AI settings UI"
```

---

## M1 Completion Gate

M1 is complete only when all of the following pass on this Windows machine:
1. `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build` -> exit 0
2. `cargo test --workspace` -> all unit & integration tests pass with 0 warnings (including real upstream-verified runtime SHA-256 format checks, BYOK proxy token isolation + SSE streaming + error redaction, all 3 native SSE LLM providers, 3-tier `ToolPolicyGate` + NTFS junction & `.env` read blocking, importer Zip Slip / git-flag rejection, Tier 2+ pre-screening, deterministic fast-path + 5-round self-healing onboarding loop, and `appkilnd` M1 RPC lifecycle)
3. `cargo build --release --workspace` -> builds all 4 release binaries cleanly with zero warnings
4. Live smoke test on this Windows 11 host: import a local runnable fixture via Studio UI -> verify live onboarding progress, secret modal / BYOK proxy toggle, standalone `appkiln-runner` launch at `http://<app_id>.kiln.local/`, and clean stop/delete with zero orphan processes.
