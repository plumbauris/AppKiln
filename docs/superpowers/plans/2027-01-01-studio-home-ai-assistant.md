# Studio Home AI Assistant & `pnpm` Phantom-Dependency Compatibility Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix Flatnotes / `package-lock.json` phantom-dependency hoisting under `pnpm` and build AppKiln's collapsible Studio Home AI Assistant ("软陶主页助手") with global diagnostics, host actions, and on-demand per-app sandbox troubleshooting behind strict scoped approvals.

**Architecture:** Fix `recipes/curated/flatnotes/kiln.manifest.json` and inject `pnpm` hoisting compatibility env in `kiln-agent` while allowing user-approved `<sandbox_dir>/kiln.manifest.json` to override `scan_workspace` Tier 2+ blockers. Add an independent `StudioAssistantOrchestrator` + `StudioHostActions` trait in `crates/kiln-agent` paired with `StudioAssistantManager` in `apps/appkilnd` (transient `Arc<DaemonHandler>` per turn, zero `Arc` cycles) that exposes Layer 1 global diagnostics/host actions and Layer 2 dynamically-mounted per-app `ToolPolicyGate` + `WorkspaceToolbox` + Git snapshots, wired through 5 Named Pipe RPCs / Tauri commands into a new collapsible `StudioAssistantPanel` in `apps/web-ui`.

**Tech Stack:** Rust (`tokio`, `serde`, `async-trait`, `kiln-agent`, `appkilnd`, `appkiln-studio` / Tauri 2), React 19 + TypeScript + Tailwind CSS v4 + Vitest (`apps/web-ui`).

**Spec:** `docs/superpowers/specs/2027-01-01-studio-home-ai-assistant-design.md`

## Global Constraints

- Target platform: Windows 10 1903+ / Windows 11 x64 (Home edition compatible, zero admin privileges, no kernel drivers).
- Zero new Rust crates or npm dependencies.
- All Git commits MUST use Conventional Commits with Chinese subject (`<type>(<scope>): <中文简明描述>`).
- UI locales `apps/web-ui/src/i18n/locales/zh-CN.json` and `en.json` MUST remain strictly key-aligned with zero empty leaf values.
- All JSON reads MUST strip optional leading UTF-8 BOM (`\u{feff}`).
- Preserve high-contrast (`forced-colors: active`), reduced-motion (`motion-safe:`), and WCAG keyboard accessibility; never modify `CompanionPanel.tsx` / `apps/appkilnd/src/companion.rs` into a dual-mode component.
- Never let Studio Assistant modify DPAPI secrets, AI keys, `KilnRoot`, or `autostartEnabled`; never introduce an `Arc` reference cycle on `DaemonHandler`.

## Review Focus

1. **Scoped `TrustSession` escalation**: Trusting `sandbox:<appA>:write` must never auto-approve `app_run_command` on `appA`, writes on `appB`, `host:*` actions, or any `allow_trust_session = false` high-risk approval (`uninstall_app`, non-exempt `manifest.start` changes, or high-risk Yellow commands such as `script_or_shell` / `path_escape` / `downloader` / `inline_code` / `network_bind` / `bulk_delete`); Red commands must remain hard-denied (`PolicyDecision::Deny`). (Pinned in Task 1 & Task 2 tests.)
2. **Concurrent sandbox modification conflict**: Calling Layer 2 write/command tools on an app that is currently running, `Uninstalling`, running an active `OnboardingJob`, or running an active `Companion` turn must fail cleanly with a structured tool error rather than mutating locked or in-flight files. (Pinned in Task 2 & Task 3 tests.)
3. **Manifest `start` approval lockout on `Draft`/`Installed` apps**: Updating `manifest.start` to a non-exempt Yellow command via `app_write_manifest` must require an explicit non-trustable approval (`allow_trust_session = false`) and persist `.kiln/approved_start.json` so subsequent `launch_app` succeeds; Red `start` commands must be hard-rejected. (Pinned in Task 2 tests.)
4. **Retrying previously-failed npm repos & rescuing `Unsupported` apps**: When a workspace has both `package-lock.json` and a stale `pnpm-lock.yaml` from an earlier failed run, `inject_pnpm_compat_env` must still enable `shamefully-hoist` (unless `.npmrc` overrides it); when a user-approved valid `<sandbox_dir>/kiln.manifest.json` exists on an `Unsupported` repo, `OnboardingOrchestrator` must proceed instead of immediately re-failing with `Unsupported`. (Pinned in Task 1 tests.)
5. **Missing AI key handoff, IME safety, and hotkey non-collision**: Triggering "AI 排查修复" when `!aiKeyConfigured` must open the side panel with the target app focused and display the Settings CTA without crashing or losing focus context; `Enter` while `isComposing` must not submit; `Ctrl+J` must not fire while typing inside inputs/textareas or recording a hotkey. (Pinned in Task 3 & Task 4 tests.)

---

### Task 1: Flatnotes Recipe, `pnpm` Hoisting Compatibility, Manifest Override, and `ApprovalRequest::allow_trust_session`

**Files:**
- Modify: `recipes/curated/flatnotes/kiln.manifest.json`
- Modify: `crates/kiln-agent/src/policy.rs`
- Modify: `crates/kiln-agent/src/onboarding.rs`
- Modify: `crates/kiln-agent/src/tools.rs`
- Test: `crates/kiln-agent/tests/curated_recipes.rs`
- Test: `crates/kiln-agent/tests/policy_and_tools.rs`

**Interfaces:**
- Consumes: existing `ToolPolicyGate`, `ApprovalRequest`, `OnboardingOrchestrator`, `WorkspaceToolbox`, `load_and_normalize_manifest`
- Produces:
  - `kiln_agent::policy::ApprovalRequest { ..., #[serde(default = "default_true")] pub allow_trust_session: bool }`
  - `kiln_agent::policy::is_trust_session_allowed(action_kind: &str) -> bool`
  - `kiln_agent::onboarding::inject_pnpm_compat_env(cwd: &Path, workspace_dir: &Path, cmd: &str, env: &mut HashMap<String, String>)`
  - `OnboardingOrchestrator::run_imported_inner` bypassing `scan_workspace` Tier 2+ blockers when a valid `<sandbox_dir>/kiln.manifest.json` exists

- [ ] **Step 1: Write failing tests for Flatnotes root `cwd`, `pnpm` hoisting env, `<sandbox_dir>/kiln.manifest.json` override, and `allow_trust_session` enforcement**

Add assertions to:
1. `crates/kiln-agent/tests/curated_recipes.rs`: assert that for `"flatnotes"`, every `pnpm` setup step has `cwd` equal to `None` or `Some(".")`.
2. `crates/kiln-agent/tests/policy_and_tools.rs`:
   - `high_risk_yellow_approvals_disallow_trust_session_and_reject_bypass`: verify `classify_command` sets `allow_trust_session == false` for `script_or_shell` (`powershell -Command "echo 1"`), `downloader` (`curl https://example.com`), `inline_code` (`node -e "1"`), `network_bind` (`vite --host 0.0.0.0`), `path_escape`, `bulk_delete`, `shell_metachar`, and `git_unsafe`; verify `allow_trust_session == true` for ordinary `command_exec`; verify `ToolPolicyGate::request_approval` does NOT record session trust or bypass a second prompt when `allow_trust_session == false` even if the prompter returns `ApprovalDecision::TrustSession`; verify Red commands still return `PolicyDecision::Deny`.
3. `crates/kiln-agent/src/onboarding.rs` (`#[cfg(test)] mod tests`):
   - `inject_pnpm_compat_env_hoists_npm_and_yarn_repos_even_with_stale_pnpm_lock`: test 4 cases (a) `package-lock.json` + stale `pnpm-lock.yaml` -> sets `pnpm_config_shamefully_hoist=true` and `npm_config_shamefully_hoist=true`; (b) `yarn.lock` in workspace root when `cwd` is subdir -> sets both; (c) pure `pnpm-lock.yaml` only -> leaves unset; (d) `.npmrc` containing `shamefully-hoist=false` or `node-linker=isolated` or explicit env override -> leaves unset.
   - `valid_sandbox_manifest_overrides_unsupported_workspace_scan`: verify helper `resolve_pre_scan_manifest_override(sandbox_dir, workspace_dir, app_id)` returns `Some(manifest)` for a valid `<sandbox_dir>/kiln.manifest.json` even when `workspace/` contains a `Cargo.toml` blocker, and `None` when `<sandbox_dir>/kiln.manifest.json` is absent or invalid.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kiln-agent --test curated_recipes --test policy_and_tools` and `cargo test -p kiln-agent --lib onboarding::tests`
Expected: FAIL (missing `allow_trust_session`, `inject_pnpm_compat_env`, `resolve_pre_scan_manifest_override`, and Flatnotes `cwd` mismatch).

- [ ] **Step 3: Implement `allow_trust_session` in `crates/kiln-agent/src/policy.rs`**

1. Add `pub const NON_TRUSTABLE_ACTION_KINDS: &[&str] = &["shell_metachar", "network_bind", "git_unsafe", "inline_code", "downloader", "script_or_shell", "path_escape", "bulk_delete", "uninstall_app", "manifest_start_change"];` and `pub fn is_trust_session_allowed(action_kind: &str) -> bool`.
2. Add `#[serde(default = "default_true")] pub allow_trust_session: bool` to `ApprovalRequest` and populate it in `ToolPolicyGate::new_approval_request` via `is_trust_session_allowed(action_kind)`.
3. In `ToolPolicyGate::request_approval`: only check `self.is_session_trusted()` when `req.allow_trust_session` is `true`, and on `ApprovalDecision::TrustSession` only insert into `self.trusted_sessions` when `req.allow_trust_session` is `true`.

- [ ] **Step 4: Implement Flatnotes recipe fix, `inject_pnpm_compat_env`, and `<sandbox_dir>/kiln.manifest.json` scan override**

1. Update `recipes/curated/flatnotes/kiln.manifest.json`: change the two `pnpm` setup steps' `"cwd"` from `"client"` to `"."`.
2. In `crates/kiln-agent/src/onboarding.rs`:
   - Implement `pub(crate) fn inject_pnpm_compat_env(cwd: &Path, workspace_dir: &Path, cmd: &str, env: &mut HashMap<String, String>)` per Spec §5.2 and call it in `try_prepare_and_launch` right after `inject_streaming_progress_env`.
   - Implement `fn resolve_pre_scan_manifest_override(sandbox_dir: &Path, workspace_dir: &Path, app_id: &str) -> Option<KilnManifest>` (loads `<sandbox_dir>/kiln.manifest.json` via `load_and_normalize_manifest` ONLY if `<sandbox_dir>/kiln.manifest.json` exists on disk). In `run_imported_inner`, if `report.verdict` is `Unsupported` AND `resolve_pre_scan_manifest_override` returns `Some(manifest)`, emit a log note and proceed with `manifest.kind` instead of returning `AgentError::Unsupported`.
3. In `crates/kiln-agent/src/tools.rs`: call `crate::onboarding::inject_pnpm_compat_env(&cwd, self.policy.workspace_dir(), &cmd, &mut cmd_env)` inside `WorkspaceToolbox::run_command` before spawning the sandbox command.

- [ ] **Step 5: Run tests to verify all pass**

Run: `cargo test -p kiln-agent`
Expected: PASS (0 failures).

- [ ] **Step 6: Commit**

```powershell
git add recipes/curated/flatnotes/kiln.manifest.json crates/kiln-agent/src/policy.rs crates/kiln-agent/src/onboarding.rs crates/kiln-agent/src/tools.rs crates/kiln-agent/tests/curated_recipes.rs crates/kiln-agent/tests/policy_and_tools.rs
git commit -m "fix(agent): 修复 Flatnotes 配方与 pnpm 幽灵依赖提升并细化审批信任边界"
```

---

### Task 2: `kiln-agent::studio_assistant` Orchestrator & Two-Layer Scoped Toolbox

**Files:**
- Create: `crates/kiln-agent/src/studio_assistant.rs`
- Modify: `crates/kiln-agent/src/lib.rs`
- Test: `crates/kiln-agent/tests/studio_assistant_loop.rs`

**Interfaces:**
- Consumes:
  - Task 1's `ApprovalRequest { allow_trust_session }`, `is_trust_session_allowed`, `ToolPolicyGate`, `WorkspaceToolbox`, `save_approved_start`, `load_approved_start`, `matches_approved_start`, `is_safe_manifest_start_command`
  - Existing `LlmProvider`, `ChatMessage`, `ContentPart`, `Role`, `ToolCall`, `ToolDefinition`, `ToolResult`, `SnapshotEngine`, `SandboxDriver`, `SecretRedactor`
- Produces (exported from `crates/kiln-agent/src/lib.rs`):
  - `StudioHostActions` (`#[async_trait]`):
    - `async fn list_apps(&self) -> Result<Value, AgentError>`
    - `async fn get_app_diagnostics(&self, app_id: &str, log_lines: usize) -> Result<Value, AgentError>`
    - `async fn get_environment_status(&self) -> Result<Value, AgentError>`
    - `async fn list_curated_recipes(&self) -> Result<Value, AgentError>`
    - `async fn import_app(&self, req: StudioImportAppRequest) -> Result<StudioStartedJobRef, AgentError>`
    - `async fn retry_app_onboarding(&self, app_id: &str) -> Result<StudioStartedJobRef, AgentError>`
    - `async fn launch_app(&self, app_id: &str) -> Result<Value, AgentError>`
    - `async fn stop_app(&self, app_id: &str) -> Result<Value, AgentError>`
    - `async fn rebuild_app(&self, app_id: &str) -> Result<Value, AgentError>`
    - `async fn install_runtime(&self, kind: &str) -> Result<Value, AgentError>`
    - `async fn update_network_settings(&self, mirror_preset: Option<String>, inherit_system_proxy: Option<bool>) -> Result<Value, AgentError>`
    - `async fn uninstall_app(&self, app_id: &str) -> Result<Value, AgentError>`
    - `async fn resolve_app_sandbox(&self, app_id: &str, for_write_or_exec: bool) -> Result<StudioAppSandboxTarget, AgentError>` (returns sandbox_dir, manifest or bootstrap placeholder, app_state, extra_env, redactor, and enforces mutex against running / `Uninstalling` / active onboarding job / active companion turn when `for_write_or_exec == true`)
  - `StudioAppSandboxTarget`, `StudioImportAppRequest`, `StudioStartedJobRef`, `StudioAppSnapshotRef`
  - `StudioScopedApprovalPrompter` (`#[async_trait]`): `async fn request_scoped_approval(&self, scope_key: &str, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError>`
  - `StudioAssistantConfig`, `StudioAssistantDeps`, `StudioAssistantTurnRequest`, `StudioAssistantTurnOutcome`, `StudioAssistantEvent`, `StudioAssistantEventSink`, `StudioAssistantOrchestrator`

- [ ] **Step 1: Write failing integration tests in `crates/kiln-agent/tests/studio_assistant_loop.rs`**

Implement a mock `LlmProvider`, mock `StudioHostActions`, and recording `StudioScopedApprovalPrompter`, and write tests covering:
1. `read_only_tools_run_without_approval_and_redact_secrets`: `list_apps`, `get_app_diagnostics`, `get_environment_status`, `list_curated_recipes`, and `app_read_file` run with zero approval prompts and redact secret tokens before returning to the LLM.
2. `scoped_trust_isolation_blocks_cross_scope_and_high_risk_escalation`:
   - Approving `app_write_file` on `app_a` with `TrustSession` auto-approves a second `app_write_file` on `app_a` (`sandbox:app_a:write`),
   - Does **NOT** auto-approve `app_run_command` on `app_a` (`sandbox:app_a:exec`), `app_write_file` on `app_b` (`sandbox:app_b:write`), or `import_app` (`host:import`),
   - `uninstall_app` and high-risk Yellow command (`powershell -Command "echo 1"`) MUST emit `allow_trust_session == false` and prompt again even if the prompter previously returned `TrustSession`,
   - Red command returns a hard-denied tool error without prompting.
3. `app_write_manifest_updates_approved_start_for_yellow_start_and_rejects_red_start`:
   - Writing a manifest with a Yellow `start` command (`cmd: "node"`, `args: ["-e", "require('./srv')"]`) emits an approval with `action_kind == "manifest_start_change"` and `allow_trust_session == false`, and on `AllowOnce` persists `.kiln/approved_start.json` matching the manifest's `start` command;
   - Writing a manifest with a Red `start` command fails with a tool error without writing the manifest.
4. `sandbox_write_tools_return_error_when_app_running_or_busy`: when `resolve_app_sandbox(app_id, true)` returns a busy/running error, `app_write_file` and `app_run_command` return an error tool result to the LLM (not aborting the turn) so the AI can explain or call `stop_app`.
5. `host_action_tools_emit_state_mutation_and_started_job_and_git_snapshot`: verify `import_app` emits `StateMutated` + `StartedJob`, `update_network_settings` rejects invalid mirror presets, and `app_write_file` commits a Git snapshot in `outcome.snapshots`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kiln-agent --test studio_assistant_loop`
Expected: FAIL (`studio_assistant` module does not exist).

- [ ] **Step 3: Implement `crates/kiln-agent/src/studio_assistant.rs` and export from `crates/kiln-agent/src/lib.rs`**

Implement the exact two-layer tool definitions and orchestration loop per Spec §6.2–§6.3:
- Layer 1 read-only tools: `list_apps`, `get_app_diagnostics`, `get_environment_status`, `list_curated_recipes`.
- Layer 1 host action tools: `import_app`, `retry_app_onboarding`, `launch_app`, `stop_app`, `rebuild_app`, `install_runtime`, `update_network_settings`, `uninstall_app`.
- Layer 2 per-app sandbox tools: `app_list_files`, `app_read_file`, `app_search_files`, `app_write_file`, `app_patch_file`, `app_write_manifest`, `app_run_command`.
- Maintain a per-turn map of instantiated `WorkspaceToolbox` entries keyed by normalized `app_id` so pre-write backups run once per app and Git snapshots commit cleanly for every written `app_id` at turn completion.
- For `app_write_manifest`: validate via `KilnManifest::validate`, verify `manifest.id == app_id`, check `start` command against `ToolPolicyGate::classify_command` (reject Red; if non-exempt Yellow and `!matches_approved_start`, require `manifest_start_change` approval with `allow_trust_session = false` and write `.kiln/approved_start.json` via `save_approved_start` after writing the manifest).
- Include system prompt rules: diagnose genuinely incompatible stacks (Rust/C++/Docker-only) honestly instead of fabricating manifests; remind AI to call `rebuild_app` before `launch_app` after modifying an `Installed` web app with `manifest.build`; never ask for or echo secret values.

- [ ] **Step 4: Run tests to verify all pass**

Run: `cargo test -p kiln-agent --test studio_assistant_loop` and `cargo test -p kiln-agent`
Expected: PASS (0 failures).

- [ ] **Step 5: Commit**

```powershell
git add crates/kiln-agent/src/studio_assistant.rs crates/kiln-agent/src/lib.rs crates/kiln-agent/tests/studio_assistant_loop.rs
git commit -m "feat(agent): 新增主页全局 AI 编排器与分域沙盒工具箱"
```

---

### Task 3: `appkilnd` Studio Assistant Session Manager, HostActions Bridge & 5 JSON-RPC Endpoints

**Files:**
- Create: `apps/appkilnd/src/studio_assistant.rs`
- Modify: `apps/appkilnd/src/main.rs`
- Modify: `apps/appkilnd/src/daemon.rs`
- Test: `apps/appkilnd/tests/studio_assistant_rpc.rs`

**Interfaces:**
- Consumes: Task 2's `StudioAssistantOrchestrator`, `StudioHostActions`, `StudioScopedApprovalPrompter`, `StudioAssistantDeps`, `StudioAssistantEvent`, `StudioStartedJobRef`, `StudioAppSnapshotRef`
- Produces:
  - `apps/appkilnd/src/studio_assistant.rs`: `StudioAssistantManager`, `StudioAssistantStatus`, `StudioAssistantMessage`, `StudioToolActivityEntry`, `StudioAssistantSessionSnapshot`
  - Daemon JSON-RPC methods in `apps/appkilnd/src/daemon.rs`:
    - `get_studio_assistant_session` -> `StudioAssistantSessionSnapshot`
    - `send_studio_assistant_message` (`{ prompt, focused_app_id?, attach_diagnostics?, ui_language? }`) -> `StudioAssistantSessionSnapshot`
    - `respond_studio_assistant_approval` (`{ approval_id, decision }`) -> `{ ok: true }`
    - `cancel_studio_assistant_turn` -> `StudioAssistantSessionSnapshot`
    - `reset_studio_assistant_session` (`{ focused_app_id? }`) -> `StudioAssistantSessionSnapshot`
  - `PillPendingApproval` inclusion with `source: "studio_assistant"` when awaiting approval

- [ ] **Step 1: Write failing daemon integration tests in `apps/appkilnd/tests/studio_assistant_rpc.rs`**

Spin up an isolated `appkilnd` test instance (following `apps/appkilnd/tests/m5_pill_and_theme.rs` harness) + local mock OpenAI HTTP server and verify:
1. `studio_assistant_idle_snapshot_and_missing_api_key_error`: `get_studio_assistant_session` returns clean idle snapshot; calling `send_studio_assistant_message` when no AI secret is configured returns a descriptive error without mutating session to stuck `running`.
2. `studio_assistant_end_to_end_diagnostics_approval_pill_summary_and_reset`:
   - Configure mock OpenAI provider base URL + DPAPI key, seed a test app, send a message with `focused_app_id` + `attach_diagnostics: true`.
   - Mock LLM calls `get_app_diagnostics` (auto-allowed), then calls `update_network_settings` (`mirror_preset: "china"`).
   - Poll `get_studio_assistant_session` -> `status == "awaiting_approval"` with `pending_approval`; verify `get_pill_summary` includes `pending_approvals` entry with `source == "studio_assistant"`.
   - Call `respond_studio_assistant_approval` with `"allow_once"` -> turn completes, `state_mutation_seq >= 1`, `get_settings` reflects `mirrorPreset == "china"`.
   - Call `reset_studio_assistant_session` -> messages, tool activities, pending error, and `trusted_scopes` clear cleanly.
3. `studio_assistant_rejects_uninstall_trust_session_and_cancel_works`: verify `uninstall_app` approval exposes `allow_trust_session == false`, denying it returns cleanly to the LLM without deleting the app, and `cancel_studio_assistant_turn` terminates an in-flight streaming turn promptly.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p appkilnd --test studio_assistant_rpc`
Expected: FAIL (`studio_assistant_rpc` fails to compile / RPC method not found).

- [ ] **Step 3: Implement `apps/appkilnd/src/studio_assistant.rs` and wire into `apps/appkilnd/src/daemon.rs` & `main.rs`**

1. In `apps/appkilnd/src/studio_assistant.rs`:
   - Implement `StudioAssistantManager` with single global session state (`MAX_MESSAGES = 200`, `MAX_TOOL_ACTIVITIES = 100`), `trusted_scopes: HashSet<String>`, active `CancellationToken` + `watch::Receiver<bool>`, `pending_approval` + `oneshot::Sender<ApprovalDecision>`, `state_mutation_seq`, `last_started_job`, `last_snapshots`.
   - Enforce `trusted_scopes` strictly: check `req.allow_trust_session` before bypassing or inserting `scope_key`; clear `trusted_scopes` on `reset_and_wait`.
   - Provide `has_active_turn()`, `pending_approval()`, `snapshot()`, `start_turn(...)`, `respond_approval(...)`, `cancel_turn()`, `cancel_and_wait(timeout)`, `reset_and_wait(focused_app_id, timeout)`.
2. In `apps/appkilnd/src/daemon.rs`:
   - Add `studio_assistant: StudioAssistantManager` to `DaemonHandler` (no `Arc<DaemonHandler>` stored inside it — pass transient `Arc<DaemonHandler>` inside `DaemonHostActions` strictly for the duration of a turn so zero `Arc` cycle exists).
   - Implement `DaemonHostActions` delegating to `DaemonHandler`'s existing handlers (`handle_list_apps`, `handle_get_app_logs`, `handle_list_runtime_status`, `handle_get_storage_usage`, `handle_import_source`, `handle_retry_onboarding`, `handle_launch_app`, `handle_stop_app`, `handle_trigger_app_rebuild`, `handle_ensure_runtime`, `handle_update_settings`, `handle_uninstall_app`).
   - In `DaemonHostActions::resolve_app_sandbox(app_id, for_write_or_exec)`: check `app.state == AppState::Uninstalling`, `self.handler.supervisor.is_running(app_id)`, active non-terminal `OnboardingJob` for `app_id`, and active `Companion` turn for `app_id` before allowing write/exec; construct a bootstrap `KilnManifest` placeholder if `<sandbox_dir>/kiln.manifest.json` does not exist yet; build a fresh `SecretRedactor` containing DPAPI secrets + BYOK tokens.
   - Wire the 5 RPC handlers, include `studio_assistant.has_active_turn()` in daemon idle-exit checks, drain `studio_assistant.cancel_and_wait(CLOSE_COMPANION_WAIT_TIMEOUT)` during shutdown, and append pending studio assistant approval to `handle_get_pill_summary` with `source: "studio_assistant"`.

- [ ] **Step 4: Run tests to verify all pass**

Run: `cargo test -p appkilnd --test studio_assistant_rpc` and `cargo test -p appkilnd --test m5_pill_and_theme`
Expected: PASS (0 failures).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkilnd/src/studio_assistant.rs apps/appkilnd/src/main.rs apps/appkilnd/src/daemon.rs apps/appkilnd/tests/studio_assistant_rpc.rs
git commit -m "feat(daemon): 新增主页 AI 会话管理器、HostActions 桥接与 JSON-RPC 接口"
```

---

### Task 4: Studio Tauri Commands, Frontend API Contract, Pure Helpers, and `ApprovalCard` Hardening

**Files:**
- Modify: `apps/appkiln-studio/src/commands.rs`
- Modify: `apps/appkiln-studio/src/main.rs`
- Modify: `apps/web-ui/src/lib/kilnApi.ts`
- Create: `apps/web-ui/src/lib/studioAssistant.ts`
- Modify: `apps/web-ui/src/components/ApprovalCard.tsx`
- Test: `apps/web-ui/src/__tests__/studio_assistant.test.ts`

**Interfaces:**
- Consumes: Task 3's 5 daemon RPCs & `StudioAssistantSessionSnapshot` wire format
- Produces:
  - Tauri commands in `apps/appkiln-studio/src/commands.rs` & `main.rs`:
    - `get_studio_assistant_session`
    - `send_studio_assistant_message`
    - `respond_studio_assistant_approval`
    - `cancel_studio_assistant_turn`
    - `reset_studio_assistant_session`
  - Frontend wrappers & types in `apps/web-ui/src/lib/kilnApi.ts`:
    - `StudioAssistantStatus`, `StudioAssistantMessage`, `StudioToolActivityEntry`, `StudioStartedJobRef`, `StudioAppSnapshotRef`, `StudioAssistantSessionSnapshot`
    - `ApprovalRequest.allow_trust_session?: boolean`
    - `getStudioAssistantSession`, `sendStudioAssistantMessage`, `respondStudioAssistantApproval`, `cancelStudioAssistantTurn`, `resetStudioAssistantSession`
  - Pure helpers in `apps/web-ui/src/lib/studioAssistant.ts`:
    - `buildStudioQuickPrompts(apps, activeJobs, lastPhases, locale): StudioQuickPrompt[]`
    - `buildTroubleshootPrompt(app, phase, locale): string`
    - `shouldToggleStudioAssistantShortcut(event): boolean`
    - `shouldSubmitAssistantComposer(event): boolean`
    - `isHighRiskApproval(request: ApprovalRequest): boolean`

- [ ] **Step 1: Write failing unit tests in `apps/web-ui/src/__tests__/studio_assistant.test.ts`**

Test:
1. `buildStudioQuickPrompts`: prioritizes failed/incomplete/unsupported apps first (with their app name and `focusedAppId`), and falls back to environment / import / storage prompts when all apps are healthy.
2. `buildTroubleshootPrompt`: generates clear zh-CN / en troubleshooting prompts tailored to `failed`, `cancelled`, `unsupported`, and general inspection.
3. `shouldToggleStudioAssistantShortcut`: returns `true` for `Ctrl+J` (without Alt/Meta/Shift) on non-editable targets; returns `false` when `isComposing` is `true`, when focus is inside `<input>`, `<textarea>`, `<select>`, or `contentEditable`, or when a `data-kiln-hotkey-recording` element is active.
4. `shouldSubmitAssistantComposer`: returns `true` for bare `Enter`, and `false` for `Shift+Enter` or `isComposing === true`.
5. `isHighRiskApproval`: returns `true` ONLY when `request.allow_trust_session === false`; returns `false` when `true` or `undefined` (backward-compatible with legacy onboarding/companion approvals).

- [ ] **Step 2: Run test to verify it fails**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL (`../lib/studioAssistant` not found).

- [ ] **Step 3: Implement Tauri commands, `kilnApi.ts` wrappers, `studioAssistant.ts`, and `ApprovalCard.tsx` update**

1. Add the 5 Tauri commands in `apps/appkiln-studio/src/commands.rs` (forwarding to the 5 daemon RPCs) and register them in `tauri::generate_handler![...]` in `apps/appkiln-studio/src/main.rs`.
2. Add types and wrappers to `apps/web-ui/src/lib/kilnApi.ts` (including `allow_trust_session?: boolean` on `ApprovalRequest`, and `"studio_assistant"` in `PillPendingApproval["source"]`).
3. Create `apps/web-ui/src/lib/studioAssistant.ts` implementing all 5 pure helpers.
4. Update `apps/web-ui/src/components/ApprovalCard.tsx`:
   - Compute `const allowTrust = request.allow_trust_session !== false;`.
   - Hide the `trust_session` button when `!allowTrust`, switch card accent border/badge to `--kiln-danger` / `--kiln-danger-soft` when `!allowTrust`, and render a concise `t("approval.singleConfirmNotice")` line.

- [ ] **Step 4: Run tests to verify all pass**

Run: `pnpm --dir apps/web-ui test` and `cargo test -p appkiln-studio --bin appkiln-studio`
Expected: PASS (0 failures).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkiln-studio/src/commands.rs apps/appkiln-studio/src/main.rs apps/web-ui/src/lib/kilnApi.ts apps/web-ui/src/lib/studioAssistant.ts apps/web-ui/src/components/ApprovalCard.tsx apps/web-ui/src/__tests__/studio_assistant.test.ts
git commit -m "feat(studio): 新增主页 AI Tauri 命令、前端接口与高危单次审批卡支持"
```

---

### Task 5: `StudioAssistantPanel` Collapsible Right Panel Component & Bilingual Locales

**Files:**
- Create: `apps/web-ui/src/components/StudioAssistantPanel.tsx`
- Modify: `apps/web-ui/src/i18n/locales/zh-CN.json`
- Modify: `apps/web-ui/src/i18n/locales/en.json`
- Modify: `apps/web-ui/src/index.css`
- Test: `apps/web-ui/src/__tests__/studio_assistant.test.ts`
- Test: `apps/web-ui/src/__tests__/i18n_and_validation.test.ts`

**Interfaces:**
- Consumes: Task 4's `kilnApi.ts` wrappers, `studioAssistant.ts` pure helpers, `ApprovalCard`, and existing `aiCatalog.ts` (`normalizeAiConfigForUi`, `resolveActiveAiSelection`, `buildAiConfigUpdate`) + `stageOverlayStack`
- Produces:
  - `StudioAssistantPanel` component with props:
    ```ts
    export interface StudioAssistantTroubleshootTrigger {
      seq: number;
      appId: string;
      phase?: OnboardingPhase["phase"];
    }

    export interface StudioAssistantPanelProps {
      open: boolean;
      apps: AppRecord[];
      activeJobs: Record<string, string>;
      lastPhases: Record<string, OnboardingPhase["phase"]>;
      settings: Settings;
      aiKeyConfigured: boolean;
      troubleshootTrigger: StudioAssistantTroubleshootTrigger | null;
      onClose: () => void;
      onOpenAiSettings: () => void;
      onSettingsChange: (next: Settings) => void;
      onStateMutated: (startedJob?: StudioStartedJobRef | null) => void;
      onStatusSummaryChange?: (summary: { running: boolean; pendingApproval: boolean }) => void;
    }
    ```

- [ ] **Step 1: Add bilingual locale assertions to `apps/web-ui/src/__tests__/studio_assistant.test.ts`**

Add a test asserting that `zh-CN.json` and `en.json` both contain non-empty aligned `studioAssistant.*` keys and `approval.singleConfirmNotice`.

- [ ] **Step 2: Run test to verify it fails**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL (`studioAssistant.*` keys missing).

- [ ] **Step 3: Add `studioAssistant.*` & `approval.singleConfirmNotice` keys to `zh-CN.json` and `en.json`, and panel styles to `index.css`**

- Add concise, natural Chinese & English copy for panel header, status badges, model switcher label, focused-app picker (`全部环境` / `Global environment`), missing-key banner & CTA, empty-state quick prompts, tool activity toggle, snapshots summary, composer placeholder, stop/send/clear/close buttons, and `approval.singleConfirmNotice`.
- In `apps/web-ui/src/index.css`: add `.kiln-assistant-pane` (smooth width/surface styling + `@media (forced-colors: active)` crisp borders) for docked wide mode and overlay narrow mode.

- [ ] **Step 4: Implement `apps/web-ui/src/components/StudioAssistantPanel.tsx`**

Implement per Spec §6.5:
- Track viewport breakpoint (`window.matchMedia("(min-width: 1024px)")`) so `>= 1024px` renders as a docked right column (`w-[390px] xl:w-[420px] shrink-0 border-l`) and `< 1024px` renders as a right-side overlay drawer with backdrop, `Esc` dismiss via `stageOverlayStack`, and click-outside close.
- Poll `getStudioAssistantSession()` at `300ms` ONLY while `status === "running" || status === "awaiting_approval"` (and fetch once on open or after actions), always guarding stale responses with `mountedRef` and a monotonically increasing request sequence.
- Report `{ running, pendingApproval }` via `onStatusSummaryChange` so the top bar button shows live status even when collapsed.
- Watch `session.state_mutation_seq`: whenever it advances past the last seen seq, call `onStateMutated(session.last_started_job)` so `StudioDashboard` refreshes apps, active jobs, runtimes, and settings.
- Include the compact AI model + reasoning quick-switcher powered by `aiCatalog.ts` (`saveSettings({ ai: buildAiConfigUpdate(...) })`, disabling saving until `settings` is loaded).
- Handle `troubleshootTrigger`: when `trigger.seq` increments, set `focusedAppId = trigger.appId`; if `aiKeyConfigured` and session is idle, immediately send `buildTroubleshootPrompt(app, trigger.phase, locale)` with `attachDiagnostics: true`; if `!aiKeyConfigured`, keep `focusedAppId` pinned and focus/display the missing-key CTA banner without sending a doomed request.
- Render messages, collapsible tool activity list, streaming text indicator, inline `ApprovalCard` wired to `respondStudioAssistantApproval`, and IME-safe textarea composer (`shouldSubmitAssistantComposer`) + Stop button (`cancelStudioAssistantTurn`).

- [ ] **Step 5: Run frontend tests and typecheck/build**

Run: `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build`
Expected: PASS (0 test failures, 0 TypeScript / Vite build errors).

- [ ] **Step 6: Commit**

```powershell
git add apps/web-ui/src/components/StudioAssistantPanel.tsx apps/web-ui/src/i18n/locales/zh-CN.json apps/web-ui/src/i18n/locales/en.json apps/web-ui/src/index.css apps/web-ui/src/__tests__/studio_assistant.test.ts
git commit -m "feat(ui): 新增主页可折叠 AI 助手侧栏组件与双语词条"
```

---

### Task 6: Full Studio Integration (`App.tsx`, `StudioDashboard`, `OnboardingDrawer`, `AppCard`) & End-to-End Verification

**Files:**
- Modify: `apps/web-ui/src/App.tsx`
- Modify: `apps/web-ui/src/pages/StudioDashboard.tsx`
- Modify: `apps/web-ui/src/components/OnboardingDrawer.tsx`
- Modify: `apps/web-ui/src/components/AppCard.tsx`
- Test: `apps/web-ui/src/__tests__/home_redesign.test.ts`

**Interfaces:**
- Consumes: Task 5's `StudioAssistantPanel` & `StudioAssistantTroubleshootTrigger`
- Produces: Complete end-to-end UX flow from top header `AI 助手` (`Ctrl+J`), failed `OnboardingDrawer`, and `AppCard` into `StudioAssistantPanel` with live Home state synchronization

- [ ] **Step 1: Add UI flow & helper assertions to `apps/web-ui/src/__tests__/home_redesign.test.ts` (or `studio_assistant.test.ts`)**

Verify `AppCard` / `OnboardingDrawer` handoff logic (`canTroubleshootFromPhase` returns `true` for `"failed"`, `"cancelled"`, `"unsupported"` and `false` for `"ready"`, `"installing_deps"`) and `reconcileStartedJobFromAssistant` registers `last_started_job` into Studio's active job map without clobbering existing jobs.

- [ ] **Step 2: Run test to verify it fails**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL (`canTroubleshootFromPhase` / `reconcileStartedJobFromAssistant` not defined).

- [ ] **Step 3: Wire `App.tsx`, `StudioDashboard.tsx`, `OnboardingDrawer.tsx`, and `AppCard.tsx`**

1. `apps/web-ui/src/lib/studioAssistant.ts`: export `canTroubleshootFromPhase` and `reconcileStartedJobFromAssistant`.
2. `apps/web-ui/src/App.tsx`:
   - Manage `assistantOpen` state, `assistantStatusSummary` (`{ running, pendingApproval }`), and `Ctrl+J` global listener (gated by `shouldToggleStudioAssistantShortcut`, `isConfigured && studioView === "home"`).
   - Render the top-header `AI 助手` button (`SparkIcon`, `aria-pressed={assistantOpen}`, live pulse/amber dot when collapsed with running turn or pending approval) right beside the `设置` button when `isConfigured && studioView === "home"`.
   - Pass `assistantOpen`, `onAssistantOpenChange`, and `onAssistantStatusSummaryChange` into `StudioDashboard` (which owns the live `apps` / `activeJobs` / `lastPhases` state and renders the split flex container `<div className="flex min-h-0 flex-1 overflow-hidden">` around Home scroll content + `StudioAssistantPanel` when `viewMode === "home"`).
   - Update `<main>` scroll wrapper in `App.tsx` so Home mode delegates independent vertical scrolling to `StudioDashboard`'s left pane while the docked `StudioAssistantPanel` scrolls independently on the right!
3. `apps/web-ui/src/pages/StudioDashboard.tsx`:
   - Render the flex split layout for `viewMode === "home"` with `<div className="kiln-scroll min-h-0 flex-1 overflow-y-auto">` on the left and `<StudioAssistantPanel ... />` on the right (always mounted when configured on home so status summary stays synced, visually collapsed when `!assistantOpen`).
   - Implement `handleTroubleshootApp(appId, phase?)`: closes `OnboardingDrawer` if open, opens `StudioAssistantPanel`, bumps `troubleshootTrigger = { seq: nextSeq, appId, phase }`.
   - Implement `handleAssistantStateMutated(startedJob?)`: refreshes apps, daemon status/runtimes, settings, and merges `startedJob` via `reconcileStartedJobFromAssistant`.
4. `apps/web-ui/src/components/OnboardingDrawer.tsx`:
   - Accept optional `onTroubleshootWithAi?: (appId: string, phase: OnboardingPhase["phase"]) => void`.
   - When `phaseKey` is `"failed"`, `"cancelled"`, or `"unsupported"` and `onTroubleshootWithAi` is provided, render the「AI 排查修复」button (`SparkIcon`) in the footer beside「重试装配」.
5. `apps/web-ui/src/components/AppCard.tsx`:
   - Accept optional `onTroubleshootWithAi?: (app: AppRecord, phase?: OnboardingPhase["phase"]) => void`.
   - On `failed` / `incomplete` / `unsupported` cards, provide a clean「AI 排查」action button; in the `...` overflow menu of ALL app cards, add a「在主页 AI 中排查」menu item.

- [ ] **Step 4: Run complete verification suite across frontend and Rust workspace**

Run:
```powershell
pnpm --dir apps/web-ui test
pnpm --dir apps/web-ui build
cargo test --workspace
cargo build --bin appkilnd --bin appkiln-runner --bin appkiln-studio
```
Expected: ALL tests pass (0 failures), Vite build exits 0, all 3 desktop binaries compile with 0 warnings.

- [ ] **Step 5: Commit**

```powershell
git add apps/web-ui/src/App.tsx apps/web-ui/src/pages/StudioDashboard.tsx apps/web-ui/src/components/OnboardingDrawer.tsx apps/web-ui/src/components/AppCard.tsx apps/web-ui/src/lib/studioAssistant.ts apps/web-ui/src/__tests__/studio_assistant.test.ts
git commit -m "feat(studio): 接入主页 AI 侧栏分栏布局与失败应用一键排障联动"
```

---

## Self-Review Checklist

- **Spec coverage**:
  - Part A (Flatnotes `cwd: "."`, generic `pnpm` `shamefully-hoist` env in `onboarding.rs` & `tools.rs`, regression tests) → Task 1.
  - Part B `ApprovalRequest::allow_trust_session` + Red hard-deny preservation + `<sandbox_dir>/kiln.manifest.json` scan override → Task 1.
  - Part B `StudioAssistantOrchestrator` + Layer 1/Layer 2 tools + scoped `TrustSession` + running/busy guards + `approved_start.json` sync + `rebuild_app` + Git snapshot commits + redaction → Task 2.
  - Part B `StudioAssistantManager` + zero-cycle `DaemonHostActions` + 5 RPCs + idle-exit & shutdown drain + `PillSummary` pending approval → Task 3.
  - Part B Tauri commands + `kilnApi.ts` + pure helpers + `ApprovalCard` high-risk single-confirm UI → Task 4.
  - Part B `StudioAssistantPanel` (wide docked split + narrow drawer, model quick switcher, focus chip, missing-key CTA, quick prompts, tool trace, streaming/stop, bilingual i18n) → Task 5.
  - Part B Top bar `AI 助手` (`Ctrl+J`) + `StudioDashboard` split scroll + `OnboardingDrawer` & `AppCard`一键排障 handoff → Task 6.
- **Type consistency**: Verified `StudioAssistantStatus`, `StudioAssistantSessionSnapshot`, `StudioStartedJobRef`, `StudioAppSnapshotRef`, `StudioAssistantTroubleshootTrigger`, `ApprovalRequest.allow_trust_session`, and all 5 RPC/Tauri command names match across Tasks 1–6.
- **Review Focus coverage**: All 5 high-risk failure modes are pinned to automated tests in Tasks 1–4.
