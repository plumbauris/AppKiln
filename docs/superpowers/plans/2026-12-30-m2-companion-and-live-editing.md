# AppKiln M2: 双轨窗口联动与“看着界面用嘴改”闭环 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver AppKiln's M2 end-to-end "See-it, Point-at-it, Talk-to-Change-it" live customization loop across both managed WebView2 apps and native desktop GUI apps: CSP-bypassing Shadow DOM micro-border, ear-tab (`Alt+K`), Console/Network error capture, on-demand element picker, and `CapturePreview` screenshot in `appkiln-runner --mode web`; zero-DLL-injection `SetWinEventHook` + `DWMWA_EXTENDED_FRAME_BOUNDS` layered micro-border/ear-tab and `Windows.Graphics.Capture` screenshot in `appkiln-runner --mode overlay`; `CustomizerOrchestrator` with multimodal screenshot + picked-element + redacted-log context, pre-write 3-bucket cold backup (`< 50 MiB`), and Shadow Git snapshots; hybrid Static-Dist <-> Dev-Server hot-reload switching with graceful rebuild fallback in `appkilnd`; magnetic docking borderless `Kiln Companion` window in `appkiln-studio`; and the bilingual Companion UI with Canvas red-box annotation, inline Yellow `ApprovalCard`, and one-click safe rollback timeline.

**Architecture:** `kiln-window` owns Windows DPI-aware frame measurement (`DWMWA_EXTENDED_FRAME_BOUNDS`), deterministic magnetic dock geometry, `SetWinEventHook` native window tracking, and WinRT `Windows.Graphics.Capture` PNG screenshots. `appkiln-runner.exe` hosts both `--mode web` (WebView2 + host-injected Shadow DOM bridge + `ICoreWebView2::CapturePreview`) and `--mode overlay` (click-through layered border + non-activating ear-tab for native GUI apps), communicating bidirectionally with `appkilnd` over user-SID DACL Named Pipes (`kiln-ipc`). `appkilnd` orchestrates `WindowHub`, `ManagedAppSupervisor` hybrid static/dev switching, `CustomizerOrchestrator` (`kiln-agent::customizer`), and 6-step transactional rollback (`kiln-snapshot`), while `appkiln-studio` coordinates the borderless magnetic `Kiln Companion` Tauri v2 window and bilingual React UI.

**Tech Stack:** Rust (`x86_64-pc-windows-msvc`, Tokio, `windows` 0.58 Win32/WinRT + `windows` 0.62 aliased for `webview2-com` 0.39 inside `appkiln-runner`, `wry` 0.58.2, `tao` 0.38, `png` 0.18, `base64` 0.22), Tauri v2 multi-window (`WebviewWindowBuilder`), React 19 + TypeScript + Vite + Tailwind CSS v4 + `i18next`, pnpm 12, Windows 10 1903+ / Windows 11 Home Edition.

**Spec:** `docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md`

## Global Constraints

- Target OS: Windows 10 1903+ / Windows 11 x64, full Windows Home Edition compatibility, zero administrator privileges required.
- Zero kernel drivers, zero DLL injection, zero global API hooks (`SetWinEventHook` + external layered `WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` windows only).
- License: `Apache-2.0`; UI i18n in `apps/web-ui/src/i18n/locales/{zh-CN,en}.json` must maintain strict key parity.
- Strip optional leading UTF-8 BOM (`\u{feff}`) whenever reading external or user JSON files (`kiln.manifest.json`, `package.json`, `settings.json`, etc.).
- Git commits (main agent and all subagents) MUST follow Conventional Commits + Chinese subject per `AGENTS.md`: `<type>(<scope>): <中文简明描述>` (technical nouns/identifiers may remain English).
- WebView2 `UserDataFolder` is always `<sandbox>/webview2`; host bridge injection uses `AddScriptToExecuteOnDocumentCreated` (`wry` `with_initialization_script`) mounted in a closed/isolated Shadow DOM (~3–5 KB) so it bypasses page CSP without colliding with page styles.
- Never run synchronous blocking Win32/COM/WinRT UI calls (`EnumWindows`, `ShowWindow`, `Windows.Graphics.Capture`, `SetWinEventHook` loop) directly on Tokio async worker threads — isolate them on `spawn_blocking` or dedicated Win32/MTA threads.
- All browser Console/Network error strings, backend logs, AI tool outputs, and snapshot commit summaries must pass through `SecretRedactor` (`[REDACTED_SECRET]`) before reaching the Companion UI, disk logs, or LLM prompts; `fetch`/`XHR` error capture never collects auth headers or request bodies.
- Pre-write 3-bucket cold backup runs automatically once before the first file mutation in a customization turn when combined size `< 50 MiB` (`52_428_800` bytes), keeping SQLite `-wal`/`-shm` paired and skipping Chromium exclusive-locked `LOCK` sentinel files; rollback UI defaults `restore_data` to `false` (unchecked) and never runs `git clean -fd`.
- Tauri CSP in `apps/appkiln-studio/tauri.conf.json` (`img-src 'self' data:`) must not be weakened; picked element text, selectors, and browser errors must always render as inert plain text in React (never `dangerouslySetInnerHTML`).

## Review Focus

1. **CSP-strict WebView2 pages & untrusted page JS forging or XSS-ing Bridge payloads** (pinned in Task 2 & Task 7): A sandboxed page serving `Content-Security-Policy: default-src 'none'; script-src 'none'; style-src 'none'` must still display the host-injected Shadow DOM micro-border and ear-tab, capture `console.error` / non-2xx `fetch`, and complete element picking; simultaneously, page scripts invoking `window.chrome.webview.postMessage(...)` without the closure-scoped launch nonce or sending oversized (> 64 KiB) or `<img onerror=...>` payloads must be rejected or rendered strictly as plain text, and query-string credentials in captured URLs must be stripped/redacted.
2. **High-DPI (125%/150%) & multi-monitor negative-coordinate overlay/companion alignment and focus stealing** (pinned in Task 1, Task 3 & Task 6): Target windows positioned on a secondary monitor with negative X coordinates (e.g. `-1920..0`), scaled at 125%/150% DPI (where `GetWindowRect` includes invisible DWM shadow borders but `DWMWA_EXTENDED_FRAME_BOUNDS` does not), maximized, or on narrow screens must align overlays and dock Companion right -> left -> right-edge float cleanly within `work_area`; native overlay windows and ear-tab clicks must never steal foreground focus (`WS_EX_NOACTIVATE`) and must hide immediately when the target minimizes or hides.
3. **Live Chromium `LOCK` files & SQLite WAL during pre-write 3-bucket cold backup and interrupted-edit rollback** (pinned in Task 4 & Task 5): While a WebView2/SQLite app is running in dev mode and holds an exclusive lock on `webview2/EBWebView/Default/Local Storage/leveldb/LOCK` (or `IndexedDB/.../LOCK`), triggering the pre-write cold backup must skip `LOCK` sentinels cleanly instead of failing the edit turn, pair SQLite `-wal`/`-shm` atomically, skip backup gracefully when total size `> 50 MiB` without blocking edits, and after a cancelled/errored edit turn delete ONLY AI-created files (`created_paths`) on rollback while keeping unlisted user runtime files intact and `restore_data` defaulting to `false`.
4. **Hybrid Static-Dist <-> Dev-Server switching & failed static rebuild graceful fallback** (pinned in Task 5): Opening Companion on a static-served web app (`Installed` with `build` + valid `staticDist`) launches its dev `start` server, waits for HTTP readiness, and atomically swaps `kiln-gateway` from `StaticDir` to `HttpBackend { port }`; closing Companion or saving triggers incremental `build` and switches back to `StaticDir` while stopping the dev server — and if `build` fails, `appkilnd` MUST keep the dev server running without breaking the live route and return the redacted build error so Companion prompts AI repair.
5. **Orphan overlay/companion cleanup & runner IPC disconnect safety** (pinned in Task 2, Task 3, Task 5 & Task 6): If the target WebView2 or native GUI app exits, crashes, or is stopped/deleted while an overlay and/or Companion turn is active, the overlay exits automatically on target `HWND` destruction, in-flight customization turns cancel immediately (retaining `created_paths` for rollback), `WindowHub` drops dead runner pipes without hanging, and `appkilnd` idle-exit tracking unblocks cleanly once all windows/sessions close.

---

## File Map

```text
AppKiln/
├── crates/
│   ├── kiln-window/
│   │   ├── Cargo.toml                         # + Win32 DWM/GDI/HiDpi/WinEvent + WinRT Graphics.Capture + png + base64
│   │   ├── src/
│   │   │   ├── lib.rs                         # Re-export M2 window types, DPI, geometry, tracker & capture APIs
│   │   │   ├── bridge.rs                      # + BorderStyle, PickedElementInfo, BrowserErrorEntry, OverlayRunnerConfig, RunnerEventPayload, extend WebRunnerConfig
│   │   │   ├── dpi.rs                         # PerMonitorV2 DPI setup, get_window_dpi, DWMWA_EXTENDED_FRAME_BOUNDS, monitor work area, PID->HWND discovery
│   │   │   ├── geometry.rs                    # RectPx, DockSide, DockPlacement, pure-Rust compute_companion_dock_rect
│   │   │   ├── tracker.rs                     # NativeWindowTracker (SetWinEventHook message-pump thread + PID refresh)
│   │   │   └── capture.rs                     # WinRT Windows.Graphics.Capture (D3D11 Hardware/WARP) PNG capture + PrintWindow fallback
│   │   └── tests/
│   │       └── geometry_and_capture.rs        # DPI/multi-monitor dock geometry tests + real Win32 HWND bounds/capture/tracker tests
│   ├── kiln-snapshot/
│   │   ├── src/
│   │   │   ├── lib.rs                         # + SnapshotInfo.has_data_backup, SnapshotEngine::has_data_backup, changed_files_between
│   │   │   ├── git.rs                         # Populate has_data_backup in list_snapshots & head_snapshot_info
│   │   │   └── backup.rs                      # Skip Chromium exclusive LOCK sentinels inside WebView2 buckets + list_backed_up_revs
│   │   └── tests/
│   │       └── snapshot_tests.rs              # + Tests for has_data_backup, changed_files_between, WebView2 LOCK skipping
│   └── kiln-agent/
│       ├── src/
│       │   ├── lib.rs                         # Re-export customizer types & BeforeFirstWriteHook
│       │   ├── tools.rs                       # + WorkspaceToolbox::with_before_first_write atomic pre-write hook + modified_paths()
│       │   └── customizer.rs                  # CustomizerOrchestrator (multimodal screenshot + element + logs, pre-write <50MiB backup, Shadow Git commit)
│       └── tests/
│           └── customizer_loop.rs             # Mock-LLM TDD tests: multimodal payload, pre-write backup, Q&A skips backup, policy gate, cancel created_paths
├── apps/
│   ├── appkiln-runner/
│   │   ├── Cargo.toml                         # + kiln-ipc, webview2-com 0.39, windows_wv2 (0.62), base64, serde_json, tokio, uuid
│   │   ├── src/
│   │   │   ├── main.rs                        # Dispatch --mode web and --mode overlay CLI args
│   │   │   ├── bridge_script.js               # ~4 KB host-injected Shadow DOM micro-border, ear-tab, Alt+K, console/network errors, element picker
│   │   │   ├── control_ipc.rs                 # Per-runner user-SID Named Pipe control server + event push client to appkilnd
│   │   │   ├── web_mode.rs                    # WebView2 runner + AddScriptToExecuteOnDocumentCreated + CapturePreview(PNG) + WGC fallback
│   │   │   └── overlay_mode.rs                # Click-through layered micro-border + non-activating edge ear-tab tracking native target_hwnd
│   │   └── tests/
│   │       ├── web_bridge_smoke.rs            # CSP-strict page Shadow DOM + error capture + element picker + CapturePreview PNG smoke test
│   │       └── overlay_mode.rs                # Real native HWND overlay attach, non-activating check, minimize hide, destroy auto-exit test
│   ├── appkilnd/
│   │   ├── Cargo.toml                         # + kiln-window, base64
│   │   ├── src/
│   │   │   ├── main.rs                        # Declare companion & window_hub modules
│   │   │   ├── window_hub.rs                  # Runner control registry, redacted browser error ring, picked element cache, ear-tab queue, border broadcast
│   │   │   ├── companion.rs                   # CompanionSessionManager (per-app chat, streaming turn, Yellow approval, uncommitted created_paths)
│   │   │   ├── app_runner.rs                  # Hybrid StaticDist <-> DevServer switching, ensure_dev_mode, rebuild_and_switch_to_static, native overlay spawn
│   │   │   └── daemon.rs                      # Wire all M2 JSON-RPC methods, 6-step safe rollback + dep sync, idle-exit Companion awareness
│   │   └── tests/
│   │       └── m2_companion_and_hybrid.rs     # Daemon IPC E2E tests: hybrid static<->dev, build-fail fallback, browser error redaction, safe rollback + dep sync
│   ├── appkiln-studio/
│   │   ├── Cargo.toml                         # + kiln-window
│   │   ├── capabilities/default.json          # Add "companion" window + borderless drag/close/minimize permissions
│   │   └── src/
│   │       ├── main.rs                        # Register M2 Tauri commands & start Companion dock coordinator task
│   │       ├── companion.rs                   # CompanionWindowController (borderless WebviewWindowBuilder, magnetic dock sync, pin/unpin, ear-tab listener)
│   │       └── commands.rs                    # M2 Tauri command bridges (companion window, capture, picker, chat, approval, rebuild, snapshots, rollback)
│   └── web-ui/
│       └── src/
│           ├── lib/kilnApi.ts                 # Typed M2 IPC wrappers, Companion/Snapshot/Screenshot/PickedElement models & pure helpers
│           ├── App.tsx                        # Standalone borderless /companion?appId=<id> layout vs Studio /companion launcher tab
│           ├── components/
│           │   ├── ApprovalCard.tsx           # Add optional onSubmitDecision prop so Onboarding & Companion share one audited card
│           │   ├── ScreenshotAnnotator.tsx    # HiDPI Canvas red-box / brush annotation modal with Undo/Clear & PNG Base64 export
│           │   └── SnapshotTimeline.tsx       # Snapshot history list + rollback confirmation with default-unchecked data restore checkbox
│           ├── pages/
│           │   ├── CompanionPanel.tsx         # Full borderless Kiln Companion UI (header/pin, context bar, streaming chat, approval, timeline)
│           │   └── StudioDashboard.tsx        # Add "AI 伴生改造" button on running app cards + live micro-border width/visibility controls
│           ├── i18n/locales/{zh-CN,en}.json   # Full M2 bilingual copy (strict key parity)
│           └── __tests__/
│               ├── i18n.test.ts               # Existing strict key-parity test (must pass with all M2 keys)
│               └── companion.test.ts          # Unit tests for Companion helpers, annotation box normalization & safe plain-text error formatting
```

---

### Task 1: `kiln-window` Core — DPI, `DWMWA_EXTENDED_FRAME_BOUNDS`, Docking Geometry, `NativeWindowTracker` & `Windows.Graphics.Capture`

**Files:**
- Modify: `crates/kiln-window/Cargo.toml`
- Modify: `crates/kiln-window/src/lib.rs`
- Modify: `crates/kiln-window/src/bridge.rs`
- Create: `crates/kiln-window/src/dpi.rs`
- Create: `crates/kiln-window/src/geometry.rs`
- Create: `crates/kiln-window/src/tracker.rs`
- Create: `crates/kiln-window/src/capture.rs`
- Create: `crates/kiln-window/tests/geometry_and_capture.rs`

**Interfaces:**
- Consumes: `kiln_core::validate_app_id`, `kiln_window::aumid::validate_app_id`, `windows` 0.58 Win32/WinRT APIs, `png` 0.18.
- Produces:
  - `RectPx { pub left: i32, pub top: i32, pub right: i32, pub bottom: i32 }` with `width()`, `height()`, `is_valid()`
  - `DockSide { Right, Left, FloatRight }`, `DockPlacement { pub rect: RectPx, pub side: DockSide }`
  - `BorderStyle { pub visible: bool, pub width_px: u32 }` (clamped to `1..=4`, default `visible: true, width_px: 2`)
  - `ElementRect { pub x: f64, pub y: f64, pub width: f64, pub height: f64 }`
  - `PickedElementInfo { pub selector: String, pub tag_name: String, pub text: String, pub rect: ElementRect, pub computed_style: BTreeMap<String, String>, pub framework_hint: Option<String>, pub page_url: Option<String> }`
  - `BrowserErrorKind { ConsoleError, RuntimeError, UnhandledRejection, NetworkError }`
  - `BrowserErrorEntry { pub kind: BrowserErrorKind, pub message: String, pub source: Option<String>, pub status: Option<u16>, pub timestamp_ms: u64 }`
  - `WindowBoundsSnapshot { pub hwnd: usize, pub rect: RectPx, pub work_area: RectPx, pub dpi: u32, pub visible: bool, pub minimized: bool, pub mode: WindowMode }`
  - `CaptureSource` (`#[serde(rename_all = "snake_case")]` with `#[serde(rename = "webview2")] WebView2`, `WindowsGraphicsCapture`, `PrintWindowFallback`)
  - `ScreenshotCapture { pub png_bytes: Vec<u8>, pub width: u32, pub height: u32, pub source: CaptureSource }`
  - `OverlayRunnerConfig { pub app_id: String, pub target_hwnd: usize, pub daemon_pipe: Option<String>, pub border_width_px: u32, pub border_visible: bool }` with `validate()` & `to_cli_args()`
  - `WebRunnerConfig`: adds `pub daemon_pipe: Option<String>`, `pub border_width_px: u32`, `pub border_visible: bool` (defaults in `WebRunnerConfig::new` remain backwards-compatible: `None`, `2`, `true`)
  - `RunnerEventPayload` (tagged enum with `#[serde(tag = "event", rename_all = "snake_case")]`): `EarTabClicked`, `BrowserError { entry: BrowserErrorEntry }`, `ElementPicked { element: PickedElementInfo }`, `BoundsChanged { bounds: WindowBoundsSnapshot }`, `WindowClosed`
  - `enable_per_monitor_v2_dpi() -> bool`
  - `get_window_dpi(hwnd: usize) -> u32`
  - `get_extended_frame_bounds(hwnd: usize) -> Result<RectPx, WindowError>`
  - `get_monitor_work_area(hwnd: usize) -> Result<RectPx, WindowError>`
  - `find_top_level_window_for_pids(pids: &[u32]) -> Option<usize>`
  - `compute_companion_dock_rect(target: RectPx, work_area: RectPx, companion_width: i32, gap_px: i32) -> DockPlacement`
  - `NativeWindowTracker::start_for_pids(pids: Arc<RwLock<Vec<u32>>>, on_event: Arc<dyn Fn(WindowTrackerEvent) + Send + Sync>) -> Result<NativeWindowTracker, WindowError>` and `NativeWindowTracker::start_for_hwnd(hwnd: usize, on_event: Arc<dyn Fn(WindowTrackerEvent) + Send + Sync>) -> Result<NativeWindowTracker, WindowError>` (both with `stop(self)` & `Drop`)
  - `capture_window_png(hwnd: usize) -> Result<ScreenshotCapture, WindowError>`

- [ ] **Step 1: Add required dependencies/features to `crates/kiln-window/Cargo.toml` and write failing tests in `crates/kiln-window/tests/geometry_and_capture.rs`**

Add `png = "0.18"` and `windows` features (`Foundation`, `Graphics_Capture`, `Graphics_DirectX`, `Graphics_DirectX_Direct3D11`, `Win32_Foundation`, `Win32_Graphics_Direct3D`, `Win32_Graphics_Direct3D11`, `Win32_Graphics_Dwm`, `Win32_Graphics_Dxgi`, `Win32_Graphics_Dxgi_Common`, `Win32_Graphics_Gdi`, `Win32_System_Com`, `Win32_System_LibraryLoader`, `Win32_System_Threading`, `Win32_System_WinRT`, `Win32_System_WinRT_Direct3D11`, `Win32_System_WinRT_Graphics_Capture`, `Win32_UI_Accessibility`, `Win32_UI_HiDpi`, `Win32_UI_Shell`, `Win32_UI_WindowsAndMessaging`) to `crates/kiln-window/Cargo.toml`.

Create `crates/kiln-window/tests/geometry_and_capture.rs` with tests covering Review Focus #2 and WGC capture:

```rust
use kiln_window::{
    capture_window_png, compute_companion_dock_rect, enable_per_monitor_v2_dpi,
    get_extended_frame_bounds, get_monitor_work_area, BorderStyle, DockSide,
    OverlayRunnerConfig, RectPx, WebRunnerConfig,
};

#[test]
fn dock_rect_prefers_right_then_flips_left_then_floats_right_on_narrow_screen() {
    let work = RectPx { left: 0, top: 0, right: 1920, bottom: 1040 };
    // Fits on right
    let right_case = compute_companion_dock_rect(
        RectPx { left: 100, top: 80, right: 1100, bottom: 880 },
        work,
        420,
        8,
    );
    assert_eq!(right_case.side, DockSide::Right);
    assert_eq!(right_case.rect.left, 1108);
    assert_eq!(right_case.rect.right, 1528);
    assert_eq!(right_case.rect.top, 80);
    assert_eq!(right_case.rect.bottom, 880);

    // Near right edge -> auto-flips left
    let left_case = compute_companion_dock_rect(
        RectPx { left: 700, top: 50, right: 1850, bottom: 900 },
        work,
        420,
        8,
    );
    assert_eq!(left_case.side, DockSide::Left);
    assert_eq!(left_case.rect.right, 692);
    assert_eq!(left_case.rect.left, 272);

    // Maximized window -> floats on right edge of work area
    let float_case = compute_companion_dock_rect(
        RectPx { left: 0, top: 0, right: 1920, bottom: 1040 },
        work,
        420,
        8,
    );
    assert_eq!(float_case.side, DockSide::FloatRight);
    assert_eq!(float_case.rect.right, 1920);
    assert_eq!(float_case.rect.left, 1500);
}

#[test]
fn dock_rect_handles_negative_multimonitor_coords_and_150_dpi_scaled_widths() {
    // Secondary monitor to the left of primary at 150% DPI (physical pixels: -1920..0)
    let left_mon = RectPx { left: -1920, top: 0, right: 0, bottom: 1080 };
    let companion_w_150 = 600; // 400 logical * 1.5
    let docked = compute_companion_dock_rect(
        RectPx { left: -1800, top: 100, right: -800, bottom: 980 },
        left_mon,
        companion_w_150,
        12,
    );
    assert_eq!(docked.side, DockSide::Right);
    assert_eq!(docked.rect.left, -788);
    assert_eq!(docked.rect.right, -188);
    assert!(docked.rect.right <= left_mon.right);
    assert!(docked.rect.left >= left_mon.left);

    // Vertical clamping when target extends past monitor top/bottom
    let clamped = compute_companion_dock_rect(
        RectPx { left: -1700, top: -40, right: -900, bottom: 1200 },
        left_mon,
        companion_w_150,
        12,
    );
    assert_eq!(clamped.rect.top, 0);
    assert_eq!(clamped.rect.bottom, 1080);
}

#[test]
fn overlay_and_web_runner_configs_validate_and_serialize_cli_args() {
    let overlay = OverlayRunnerConfig {
        app_id: "demo1234".into(),
        target_hwnd: 0x1234,
        daemon_pipe: Some(r"\\.\pipe\appkilnd-test".into()),
        border_width_px: 2,
        border_visible: true,
    };
    overlay.validate().unwrap();
    let args = overlay.to_cli_args();
    assert!(args.windows(2).any(|w| w == ["--mode", "overlay"]));
    assert!(args.windows(2).any(|w| w == ["--target-hwnd", &0x1234usize.to_string()]));
    assert!(args.windows(2).any(|w| w == ["--pipe", r"\\.\pipe\appkilnd-test"]));

    let bad = OverlayRunnerConfig { target_hwnd: 0, ..overlay };
    assert!(bad.validate().is_err());

    let web = WebRunnerConfig::new("demo1234", "Demo", "http://demo1234.kiln.local/", "C:\\tmp".into(), "http://127.0.0.1:9999/pac.js");
    assert_eq!(web.border_width_px, 2);
    assert!(web.border_visible);
    assert_eq!(BorderStyle::default().width_px, 2);
}

#[test]
fn win32_bounds_and_png_capture_work_on_real_window() {
    // Spawn a temporary real Win32 WS_OVERLAPPEDWINDOW painted solid terracotta on a helper thread,
    // verify `get_extended_frame_bounds` > 0x0, `get_monitor_work_area` is valid,
    // and `capture_window_png` returns valid PNG magic bytes (`\x89PNG\r\n\x1a\n`) with non-zero dimensions.
    let _ = enable_per_monitor_v2_dpi();
    // Helper creates a 320x240 visible window, runs message pump briefly, tests bounds + capture_window_png, then destroys it.
    // Assert PNG header & dimensions >= 100x100.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kiln-window --test geometry_and_capture`
Expected: FAIL with missing types/functions in `kiln_window`.

- [ ] **Step 3: Implement `bridge.rs`, `dpi.rs`, `geometry.rs`, `tracker.rs`, `capture.rs`, and re-exports in `lib.rs`**

Implementation details pinned by spec:
- `crates/kiln-window/src/bridge.rs`: define `BorderStyle`, `ElementRect`, `PickedElementInfo`, `BrowserErrorKind`, `BrowserErrorEntry`, `WindowBoundsSnapshot`, `CaptureSource`, `ScreenshotCapture`, `OverlayRunnerConfig`, `RunnerEventPayload`; add `daemon_pipe`, `border_width_px`, `border_visible` to `WebRunnerConfig` (preserving `WebRunnerConfig::new` signature and adding CLI flags `--pipe`, `--border-width`, `--border-visible` only when non-default/present so M0 tests remain untouched).
- `crates/kiln-window/src/geometry.rs`: pure-Rust `RectPx`, `DockSide`, `DockPlacement`, and `compute_companion_dock_rect` enforcing `min_height = 420.min(work_area.height())`, `companion_width = companion_width.min(work_area.width()).max(260.min(work_area.width()))`, preferring Right -> Left -> FloatRight, and clamping vertically within `work_area`.
- `crates/kiln-window/src/dpi.rs`: `enable_per_monitor_v2_dpi()` calling `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)` (ignoring `ERROR_ACCESS_DENIED` if already set), `get_window_dpi(hwnd)` via `GetDpiForWindow` (default 96), `get_extended_frame_bounds(hwnd)` via `DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS)` with `GetWindowRect` fallback, `get_monitor_work_area(hwnd)` via `MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)` + `GetMonitorInfoW`, and `find_top_level_window_for_pids(pids)` skipping invisible, cloaked (`DWMWA_CLOAKED`), owned tool windows, and `ConsoleWindowClass`.
- `crates/kiln-window/src/tracker.rs`: `NativeWindowTracker` running a dedicated Win32 message-pump thread registering `SetWinEventHook` (`EVENT_SYSTEM_MINIMIZESTART..=EVENT_SYSTEM_MINIMIZEEND`, `EVENT_OBJECT_CREATE..=EVENT_OBJECT_LOCATIONCHANGE`, `WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS`), storing active callback state in thread-local storage cleanly torn down on `WM_QUIT`, emitting `WindowTrackerEvent` (`Attached`, `BoundsChanged`, `Minimized`, `Restored`, `Hidden`, `Closed`).
- `crates/kiln-window/src/capture.rs`: `capture_window_png(hwnd)` executing on an isolated MTA thread (`RoInitialize(RO_INIT_MULTITHREADED)`):
  1. Primary path: WinRT `Windows.Graphics.Capture` via `IGraphicsCaptureItemInterop::CreateForWindow` + `D3D11CreateDevice` (`D3D_DRIVER_TYPE_HARDWARE` falling back to `D3D_DRIVER_TYPE_WARP`) + `CreateDirect3D11DeviceFromDXGIDevice` + `Direct3D11CaptureFramePool::CreateFreeThreaded` (`B8G8R8A8UIntNormalized`) + `GraphicsCaptureSession` (`SetIsBorderRequired(false)` best-effort on Win11) -> wait up to 2s for first frame -> copy to CPU-readable `D3D11_USAGE_STAGING` texture -> swizzle BGRA to RGBA -> encode PNG via `png` crate.
  2. Fallback path (only if WGC fails, e.g., unsupported remote/headless session): `PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT)` DIB readback -> BGRA-to-RGBA -> PNG.
  3. Validate non-empty dimensions and reject outputs > `8 * 1024 * 1024` bytes (or downscale 2x via simple box filter if width > 1920 so 4K screens never exceed the 8 MiB multimodal budget).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p kiln-window`
Expected: PASS (all unit + real Win32 bounds/WGC capture tests pass, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add crates/kiln-window/
git commit -m "feat(window): 实现 DPI 边框测量、磁吸几何、WinEvent 追踪与 WGC 单窗截屏"
```

---

### Task 2: `appkiln-runner --mode web` — Host-Injected Shadow DOM Bridge, Element Picker, `CapturePreview` & Bidirectional Control Pipe

**Files:**
- Modify: `apps/appkiln-runner/Cargo.toml`
- Create: `apps/appkiln-runner/src/bridge_script.js`
- Create: `apps/appkiln-runner/src/control_ipc.rs`
- Create: `apps/appkiln-runner/src/web_mode.rs`
- Modify: `apps/appkiln-runner/src/main.rs`
- Create: `apps/appkiln-runner/tests/web_bridge_smoke.rs`

**Interfaces:**
- Consumes: `kiln_window::{WebRunnerConfig, BorderStyle, PickedElementInfo, BrowserErrorEntry, RunnerEventPayload, WindowBoundsSnapshot, capture_window_png, enable_per_monitor_v2_dpi, get_extended_frame_bounds, get_monitor_work_area, get_window_dpi}`, `kiln_ipc::{IpcClient, IpcServer, RpcError, RpcHandler}`.
- Produces:
  - Per-runner control Named Pipe (`\\.\pipe\appkiln-runner-<app_id>-<pid>`) handling JSON-RPC methods:
    - `capture_preview({}) -> { png_base64: String, width: u32, height: u32, source: "webview2" | "windows_graphics_capture" | "print_window_fallback" }`
    - `set_pick_mode({ enabled: bool }) -> { ok: true }`
    - `set_border_style({ visible: bool, width_px: u32 }) -> { ok: true }`
    - `get_window_bounds({}) -> WindowBoundsSnapshot`
    - `focus_window({}) -> { ok: true }`
    - `reload_page({}) -> { ok: true }`
    - `shutdown({}) -> { ok: true }`
  - Outbound calls to `--pipe <daemon_pipe>` (when supplied):
    - `register_runner_control({ app_id, pid, hwnd, control_pipe, mode: "web" })`
    - `report_runner_event({ app_id, pid, event: ... })` (matches `RunnerEventPayload`)
    - `unregister_runner_control({ app_id, pid })` on clean exit
  - `bridge_script.js` template rendered with launch-unique `NONCE` and initial `BorderStyle` via `WebViewBuilder::with_initialization_script(...)` (WebView2 `AddScriptToExecuteOnDocumentCreated`, bypasses page CSP).

- [ ] **Step 1: Add crate dependencies in `apps/appkiln-runner/Cargo.toml` and write failing smoke tests in `apps/appkiln-runner/tests/web_bridge_smoke.rs`**

Add `base64 = "0.22"`, `kiln-ipc = { path = "../../crates/kiln-ipc" }`, `serde = { workspace = true }`, `serde_json = { workspace = true }`, `tokio = { workspace = true }`, `uuid = { workspace = true }`, `webview2-com = "0.39"`, `windows_wv2 = { package = "windows", version = "0.62", features = ["Win32_Foundation", "Win32_System_Com", "Win32_UI_Shell"] }` to `apps/appkiln-runner/Cargo.toml` (keeping workspace `windows` 0.58 for Win32 subclassing/window APIs).

Create `apps/appkiln-runner/tests/web_bridge_smoke.rs` pinning Review Focus #1 and #5:
- `csp_strict_page_renders_shadow_bridge_captures_errors_and_picks_element`:
  1. Start a local mock HTTP server + `kiln-gateway` serving an HTML page with header `Content-Security-Policy: default-src 'none'; script-src 'none'; style-src 'none'` containing a button `<button id="save-btn">Save</button>` and a route `/api/fail` returning HTTP 500.
  2. Start a mock `kiln_ipc::IpcServer` acting as `appkilnd`, recording `register_runner_control` and `report_runner_event` calls.
  3. Spawn `appkiln-runner.exe --mode web ... --pipe <mock_pipe>` (with `--smoke-script` or headless/offscreen control call via `control_pipe`).
  4. Verify `register_runner_control` arrives with a valid `control_pipe` and non-zero `hwnd`.
  5. Verify Shadow DOM host element exists in DOM (`__appkiln_host__` hidden/isolated shadow root — not blocked by CSP) and a forged `window.chrome.webview.postMessage('{"nonce":"wrong","type":"ear_tab_clicked"}')` from page JS is ignored.
  6. Call `capture_preview` over `control_pipe` -> verify returned Base64 decodes to a valid PNG (`\x89PNG\r\n\x1a\n`) with `width > 0 && height > 0`.
  7. Trigger `set_pick_mode({ enabled: true })` and simulate click / error event -> verify `element_picked` (with `selector` matching `#save-btn`) and `browser_error` (for HTTP 500 `fetch` with URL query credentials stripped!) arrive on `mock_pipe`.
  8. Call `shutdown` over `control_pipe` -> verify runner exits with code `0` within 5s and calls `unregister_runner_control`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p appkiln-runner --test web_bridge_smoke`
Expected: FAIL because `--pipe` / `control_ipc` / `bridge_script.js` are not implemented yet.

- [ ] **Step 3: Implement `bridge_script.js`, `control_ipc.rs`, `web_mode.rs`, and wire `main.rs`**

Key contract details:
- `apps/appkiln-runner/src/bridge_script.js` (~3.5–4.8 KB unminified, self-contained IIFE):
  - Guard `if (window !== window.top) return;` so embedded iframes do not double-render borders/ear-tabs.
  - Closure-local `const NONCE = "__KILN_NONCE__";` never exposed on `window`; exposes only a minimal host-controlled hook via `window.__kilnApplyCmd(nonce, cmd)` (invoked exclusively by Rust `webview.evaluate_script`) so untrusted page scripts cannot invoke privileged bridge commands without the closure nonce.
  - Creates a dedicated `<div data-appkiln-bridge>` appended to `document.documentElement` with `attachShadow({ mode: "closed" })` containing:
    - Fixed full-viewport `pointer-events: none` micro-border (`border: <width>px solid #b84a27`, `z-index: 2147483646`, toggled by `borderVisible`).
    - Collapsible right-edge ear-tab pill (`pointer-events: auto`, compact clay/terracotta pill showing `软陶 / Kiln`, expands slightly on hover, click sends `{ nonce, type: "ear_tab_clicked" }`).
    - Pick-mode overlay highlight box + subtle banner (`Esc` exits pick mode).
  - Global `keydown` listener for `Alt+K` (`e.altKey && !e.ctrlKey && !e.metaKey && e.key.toLowerCase() === "k"`) -> `e.preventDefault()`, posts `ear_tab_clicked`.
  - Error interceptors (all payloads truncated to 1024 chars, URLs stripped of `userinfo` and sensitive query param values like `key`/`token`/`secret`/`auth`, never reading headers/body):
    - Wraps `console.error`, `window.addEventListener("error", ...)`, `window.addEventListener("unhandledrejection", ...)`.
    - Wraps `window.fetch` and `XMLHttpRequest.prototype.open/send` to report non-2xx responses (`status >= 400`) and network throws.
  - Element picker: on `set_pick_mode(true)`, listens in capture phase for `mousemove` (draws highlight rect), `click` (calls `preventDefault`/`stopImmediatePropagation`, computes stable CSS selector `#id` or `tag.class:nth-of-type(...)`, captures trimmed innerText <= 200 chars, bounding rect, subset of computed styles, React `__reactFiber$`/`__reactProps$` or Vue `__vueParentComponent` component name hint, immediately exits pick mode, and posts `element_picked`), and `Escape` (cancels pick mode).
- `apps/appkiln-runner/src/control_ipc.rs`:
  - Spawns a Tokio runtime thread running `IpcServer::bind(&control_pipe)` (user-SID DACL) translating incoming RPC calls into `RunnerCommand` sent over `EventLoopProxy<RunnerEvent>` with a `oneshot::Sender` reply, and a non-blocking bounded event queue (`mpsc::channel(128)`) forwarding `RunnerEventPayload` to `appkilnd`'s `--pipe` so `appkilnd` disconnects never stall the WebView2 UI thread.
  - Validates every WebView2 `ipc_handler` message: rejects payloads > 64 KiB or with missing/mismatched launch `nonce`.
- `apps/appkiln-runner/src/web_mode.rs`:
  - Calls `enable_per_monitor_v2_dpi()` and `set_process_aumid(&config.app_id)` before `EventLoopBuilder`.
  - Injects rendered `bridge_script.js` via `WebViewBuilder::with_initialization_script(...)` (skipped ONLY if smoke mode explicitly disables it? No — keep active in normal & bridge smoke mode while preserving existing `smoke_script` IPC path when `req.body()` is not a bridge JSON envelope!).
  - Implements `capture_webview_preview(webview: &WebView, hwnd: usize)` using `webview.webview().CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &mem_stream, &CapturePreviewCompletedHandler::create(...))` reading bytes from `SHCreateMemStream(None)` (`IStream::Seek` + `IStream::Read`) on the UI thread with `capture_window_png(hwnd)` fallback if `CapturePreview` errors.
  - Sends `BoundsChanged` (debounced ~120ms) on `WindowEvent::Moved` / `Resized`.

- [ ] **Step 4: Run tests to verify both M0 smoke tests and new M2 bridge tests pass**

Run: `cargo test -p appkiln-runner`
Expected: PASS (all existing M0 runner tests + new `web_bridge_smoke` tests pass, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkiln-runner/
git commit -m "feat(runner): 实现 WebView2 宿主注入 Shadow DOM 微框耳标、元素点选与 CapturePreview 桥接"
```

---

### Task 3: `appkiln-runner --mode overlay` — Click-Through Layered Micro-Border & Non-Activating Ear-Tab for Native GUI Apps

**Files:**
- Create: `apps/appkiln-runner/src/overlay_mode.rs`
- Modify: `apps/appkiln-runner/src/main.rs`
- Create: `apps/appkiln-runner/tests/overlay_mode.rs`

**Interfaces:**
- Consumes: `kiln_window::{OverlayRunnerConfig, BorderStyle, WindowBoundsSnapshot, RunnerEventPayload, WindowMode, NativeWindowTracker, WindowTrackerEvent, capture_window_png, enable_per_monitor_v2_dpi, get_extended_frame_bounds, get_monitor_work_area, get_window_dpi}`, `control_ipc` (`ControlIpcHandle`, `RunnerCommand`).
- Produces:
  - CLI `--mode overlay --app-id <id> --target-hwnd <usize> [--pipe <daemon_pipe>] [--border-width <px>] [--border-visible <bool>]`
  - Per-runner control pipe handling `capture_preview` (via `capture_window_png(target_hwnd)`), `set_border_style`, `get_window_bounds`, `focus_window` (`ShowWindowAsync(SW_RESTORE)` + `SetForegroundWindow`), `shutdown`, and returning an explicit unsupported error for `set_pick_mode` / `reload_page`.
  - Outbound `register_runner_control({ ..., mode: "overlay" })`, `report_runner_event(EarTabClicked | BoundsChanged | WindowClosed)`, `unregister_runner_control`.

- [ ] **Step 1: Write failing integration tests in `apps/appkiln-runner/tests/overlay_mode.rs`**

Pin Review Focus #2 and #5:
- `overlay_attaches_without_stealing_focus_tracks_minimize_and_exits_on_target_destroy`:
  1. Create a real visible Win32 target window on a helper thread (giving it foreground or another known foreground window).
  2. Start mock `appkilnd` `IpcServer` to receive `register_runner_control` and `report_runner_event`.
  3. Spawn `appkiln-runner.exe --mode overlay --app-id nativetest --target-hwnd <hwnd> --pipe <mock_pipe> --border-width 2 --border-visible true`.
  4. Verify `register_runner_control` arrives with `mode == "overlay"` and valid `control_pipe`.
  5. Query `get_window_bounds` via `control_pipe` -> verify `rect` matches `get_extended_frame_bounds(target_hwnd)` and `visible == true`, `minimized == false`.
  6. Verify overlay windows carry `WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` (and border window carries `WS_EX_TRANSPARENT`) and did NOT steal foreground focus from the target window.
  7. Call `set_border_style({ visible: false, width_px: 1 })` and `capture_preview` via `control_pipe` -> verify PNG magic bytes returned.
  8. Minimize target window (`SW_MINIMIZE`) -> verify `get_window_bounds` reports `minimized == true` and overlay hides cleanly.
  9. Destroy target window -> verify `appkiln-runner --mode overlay` exits cleanly within 3 seconds and sends `WindowClosed` / `unregister_runner_control` (zero orphan process).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p appkiln-runner --test overlay_mode`
Expected: FAIL (`unsupported --mode value 'overlay'`).

- [ ] **Step 3: Implement `apps/appkiln-runner/src/overlay_mode.rs` and dispatch `--mode overlay` in `apps/appkiln-runner/src/main.rs`**

Key implementation details pinned by Spec §5.7:
- Call `enable_per_monitor_v2_dpi()` and `set_process_aumid(&config.app_id)` at process entry.
- Validate `IsWindow(target_hwnd)` up front; exit cleanly if already closed.
- Register two lightweight Win32 window classes (zero DLL injection):
  1. `AppKilnOverlayBorder`: `WS_POPUP`, `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`. Rendered with a 32-bit premultiplied-alpha DIB via `UpdateLayeredWindow`: fully transparent interior, crisp `width_px` terracotta border (`#B84A27`, alpha `230`) along all 4 outer edges of `DWMWA_EXTENDED_FRAME_BOUNDS`.
  2. `AppKilnOverlayEarTab`: `WS_POPUP`, `WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` (NO `WS_EX_TRANSPARENT`, handles `WM_MOUSEACTIVATE => MA_NOACTIVATE` so clicking never steals focus!). Rendered via `UpdateLayeredWindow` as a compact vertical pill (scaled by `get_window_dpi(target_hwnd) / 96.0`) docked to the right edge of `target_hwnd` (flipping to left edge if `target.right + tab_w > work_area.right`). `WM_LBUTTONUP` pushes `RunnerEventPayload::EarTabClicked` to `control_ipc`.
- Attach `NativeWindowTracker::start_for_hwnd(target_hwnd, ...)` (reusing Task 1's `SetWinEventHook` engine rather than duplicating hook code) posting custom `WM_APP` sync messages to the overlay UI thread, plus a lightweight 200ms safety `SetTimer` watching `IsWindow(target_hwnd)` / `IsIconic(target_hwnd)` / `IsWindowVisible(target_hwnd)` so minimized, cloaked, or abruptly killed targets hide the overlay immediately and auto-quit the overlay loop on destroy.
- Keep Z-order immediately above `target_hwnd` (using `GetWindow(target_hwnd, GW_HWNDPREV)` + `SetWindowPos(..., SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOMOVE)` or `HWND_TOPMOST` only when target itself has `WS_EX_TOPMOST`) so unrelated windows covering the native app are not obscured by a floating border!

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p appkiln-runner`
Expected: PASS (all web + overlay runner tests pass, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkiln-runner/
git commit -m "feat(runner): 实现原生桌面窗无注入分层微框与不抢焦点耳标叠加层"
```

---

### Task 4: `kiln-snapshot` Lock-Safe Backup & Timeline Metadata + `kiln-agent::customizer` (`CustomizerOrchestrator` & Pre-Write Snapshot Hook)

**Files:**
- Modify: `crates/kiln-snapshot/src/lib.rs`
- Modify: `crates/kiln-snapshot/src/git.rs`
- Modify: `crates/kiln-snapshot/src/backup.rs`
- Modify: `crates/kiln-snapshot/tests/snapshot_tests.rs`
- Modify: `crates/kiln-agent/Cargo.toml`
- Modify: `crates/kiln-agent/src/lib.rs`
- Modify: `crates/kiln-agent/src/tools.rs`
- Create: `crates/kiln-agent/src/customizer.rs`
- Create: `crates/kiln-agent/tests/customizer_loop.rs`

**Interfaces:**
- Consumes: `kiln_window::{PickedElementInfo, BrowserErrorEntry}`, `kiln_snapshot::{SnapshotEngine, SnapshotInfo, DataBackupResult}`, `kiln_agent::{LlmProvider, ContentPart, ChatMessage, ToolPolicyGate, WorkspaceToolbox, ApprovalPrompter}`, `kiln_core::{KilnManifest, SecretRedactor}`.
- Produces:
  - In `kiln-snapshot`:
    - `SnapshotInfo` (already `#[serde(rename_all = "camelCase")]`): adds `#[serde(default)] pub has_data_backup: bool` (serializes as `"hasDataBackup"`, alongside `"shortRev"`)
    - `SnapshotEngine::has_data_backup(&self, rev: &str) -> Result<bool, SnapshotError>`
    - `SnapshotEngine::changed_files_between(&self, from_rev: &str, to_rev: &str) -> Result<Vec<String>, SnapshotError>`
    - `backup.rs` skips Chromium exclusive-locked `LOCK` sentinel files inside WebView2 `Local Storage` / `IndexedDB` buckets during cold backup.
  - In `kiln-agent`:
    - `pub type BeforeFirstWriteHook = Arc<dyn Fn() -> Result<(), AgentError> + Send + Sync>;`
    - `WorkspaceToolbox::with_before_first_write(self, hook: BeforeFirstWriteHook) -> Self`
    - `WorkspaceToolbox::modified_paths(&self) -> Vec<PathBuf>`
    - `pub const MAX_DATA_BACKUP_BYTES: u64 = 50 * 1024 * 1024;`
    - `pub const MAX_SCREENSHOT_PNG_BYTES: usize = 8 * 1024 * 1024;`
    - `pub const DEPENDENCY_MANIFEST_FILES: &[&str] = &["package.json", "pnpm-lock.yaml", "package-lock.json", "yarn.lock", "pyproject.toml", "requirements.txt", "uv.lock"];`
    - `pub fn touches_dependency_manifest(paths: &[String]) -> bool`
    - `CustomizerConfig { pub max_agent_turns: u32, pub max_history_messages: usize, pub max_data_backup_bytes: u64 }` (defaults: `16`, `20`, `50 MiB`)
    - `CustomizationTurnRequest { pub user_prompt: String, pub screenshot_png_base64: Option<String>, pub picked_element: Option<PickedElementInfo>, pub recent_backend_logs: Vec<String>, pub recent_browser_errors: Vec<BrowserErrorEntry>, pub conversation_history: Vec<ChatMessage>, pub ui_language: String }`
    - `CustomizerEvent` (tagged enum): `AiTextDelta { delta }`, `ToolActivity { tool_name, summary, is_error }`, `ApprovalRequested { request }`, `PreWriteBackup { result: DataBackupResult }`, `SnapshotCommitted { snapshot: SnapshotInfo }`, `TurnCompleted { outcome }`, `TurnFailed { message }`, `TurnCancelled`
    - `CustomizationTurnOutcome { pub assistant_text: String, pub modified_paths: Vec<PathBuf>, pub created_paths: Vec<PathBuf>, pub snapshot: Option<SnapshotInfo>, pub data_backup: Option<DataBackupResult>, pub deps_changed: bool, pub manifest_changed: bool }`
    - `CustomizerOrchestrator::new(deps: CustomizerDeps)` and `run_turn(&self, req: CustomizationTurnRequest, cancel: CancellationToken) -> Result<CustomizationTurnOutcome, CustomizerTurnError>` (where `CustomizerTurnError` carries `error: AgentError` + `created_paths: Vec<PathBuf>` + `has_written_files: bool` so `appkilnd` never loses track of AI-created files on error/cancel!).

- [ ] **Step 1: Write failing tests in `crates/kiln-snapshot/tests/snapshot_tests.rs` and `crates/kiln-agent/tests/customizer_loop.rs`**

Add `kiln-window = { path = "../kiln-window" }` and `base64 = "0.22"` to `crates/kiln-agent/Cargo.toml`.

In `crates/kiln-snapshot/tests/snapshot_tests.rs`, add tests pinning Review Focus #3:
- `list_snapshots_reports_has_data_backup_and_changed_files_between`: commits v1, runs `backup_runtime_data("HEAD", ...)`, commits v2 editing `package.json`, asserts `list_snapshots()` marks v1 `has_data_backup == true` and v2 `has_data_backup == false`, and `changed_files_between(v1, v2)` contains `"package.json"`.
- `backup_runtime_data_skips_exclusively_locked_webview2_lock_sentinel`: opens `webview2/EBWebView/Default/Local Storage/leveldb/LOCK` with Windows `share_mode(0)` (exclusive lock) alongside real data file `000003.log`, invokes `backup_runtime_data`, and asserts `result.created == true` and `000003.log` is backed up without failing on `LOCK`.

In `crates/kiln-agent/tests/customizer_loop.rs`, write deterministic mock-`LlmProvider` tests:
- `qa_turn_without_file_writes_skips_backup_and_snapshot`: LLM returns text answer only -> verifies `data_backup.is_none()`, `snapshot.is_none()`, and `list_snapshots().len() == 1` (initial commit untouched).
- `edit_turn_sends_multimodal_png_element_redacted_logs_and_triggers_pre_write_backup_then_commit`: passes valid PNG Base64 + `PickedElementInfo` + backend/browser logs containing a secret value; mock LLM asserts `LlmRequest` contains `ContentPart::ImagePngBase64`, picked CSS selector, and `[REDACTED_SECRET]` (never the raw secret), then emits a `patch_file` call; asserts pre-write 3-bucket cold backup ran BEFORE the file on disk was modified (captured pre-edit `userdata/state.json`), Shadow Git committed a new snapshot with redacted summary, and `has_data_backup` is true on the pre-edit revision.
- `oversized_runtime_data_over_50mib_skips_backup_gracefully_and_still_commits_edit`: creates a >50 MiB file in `userdata/` (or sets `max_data_backup_bytes: 1024` in test config), asserts `data_backup.unwrap().created == false` with `skipped_reason.is_some()`, edit still succeeds and commits snapshot.
- `cancelled_mid_edit_preserves_created_paths_for_safe_rollback`: LLM calls `write_file("src/ai_added.tsx", ...)` then cancel fires on next turn -> asserts `Err(CustomizerTurnError)` includes `"src/ai_added.tsx"` in `created_paths`, and passing it to `SnapshotEngine::rollback` removes `"src/ai_added.tsx"` while preserving an unlisted `user_notes.txt`!
- `customizer_enforces_policy_gate_blocking_env_read_and_requiring_yellow_approval`: LLM tries `read_file(".env")` (blocked) and `delete_file` batch (triggers `ApprovalPrompter`).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kiln-snapshot --test snapshot_tests; cargo test -p kiln-agent --test customizer_loop`
Expected: FAIL with missing symbols.

- [ ] **Step 3: Implement `kiln-snapshot` additions, `WorkspaceToolbox` pre-write hook, and `crates/kiln-agent/src/customizer.rs`**

Key contract details:
- In `crates/kiln-snapshot/src/backup.rs`: in `walk_dir_files`, when scanning WebView2 buckets (`skip_webview_locks = true`), skip files whose exact filename is `"LOCK"` (case-insensitive) or `"LOG.old"` so Chromium's live exclusive LevelDB lock never aborts pre-write cold backup. Add `pub(crate) fn list_backed_up_revs(engine: &SnapshotEngine) -> Result<HashSet<String>, SnapshotError>` and `SnapshotEngine::has_data_backup` / `changed_files_between`.
- In `crates/kiln-agent/src/tools.rs`: add `before_first_write: Option<BeforeFirstWriteHook>`, `before_write_ran: Mutex<bool>`, and `modified_paths: Mutex<BTreeSet<PathBuf>>`. Invoke `ensure_before_first_write()?` inside `write_file`, `patch_file`, `delete_file` (AFTER policy validation/approval succeeds, BEFORE touching disk!), and `write_manifest`. If the hook returns `Err`, abort the mutation without setting `before_write_ran = true`.
- In `crates/kiln-agent/src/customizer.rs`:
  - Validate `screenshot_png_base64` (decode Base64, verify `<= MAX_SCREENSHOT_PNG_BYTES` and PNG 8-byte signature `\x89PNG\r\n\x1a\n`).
  - Assemble the user `ChatMessage` with `ContentPart::ImagePngBase64 { data }` (if present) + structured text block containing user prompt, picked element JSON (if present), and redacted recent backend + browser errors (capped cleanly).
  - Wire `WorkspaceToolbox::with_before_first_write` to run `SnapshotEngine::init_or_sync` + `backup_runtime_data("HEAD", &manifest, config.max_data_backup_bytes)` (recording result into an `Arc<Mutex<Option<DataBackupResult>>>` and emitting `CustomizerEvent::PreWriteBackup`).
  - On completion with `toolbox.has_written_files()`: commit Shadow Git snapshot via `SnapshotEngine::commit_snapshot(&redacted_summary)`, detect `deps_changed` via `touches_dependency_manifest`, and emit `SnapshotCommitted` + `TurnCompleted`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p kiln-snapshot; cargo test -p kiln-agent`
Expected: PASS (all existing + new snapshot and customizer tests pass, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add crates/kiln-snapshot/ crates/kiln-agent/
git commit -m "feat(agent): 实现 CustomizerOrchestrator、写前冷备钩子与 WebView2 锁容错快照"
```

---

### Task 5: `appkilnd` M2 Orchestration — `WindowHub`, Hybrid Static/Dev Switching, `CompanionSessionManager` & Safe Rollback RPCs

**Files:**
- Modify: `apps/appkilnd/Cargo.toml`
- Modify: `apps/appkilnd/src/main.rs`
- Create: `apps/appkilnd/src/window_hub.rs`
- Create: `apps/appkilnd/src/companion.rs`
- Modify: `apps/appkilnd/src/app_runner.rs`
- Modify: `apps/appkilnd/src/daemon.rs`
- Create: `apps/appkilnd/tests/m2_companion_and_hybrid.rs`

**Interfaces:**
- Consumes: `kiln_window::*`, `kiln_agent::{CustomizerOrchestrator, CustomizerDeps, CustomizerConfig, CustomizationTurnRequest, CustomizerEvent, touches_dependency_manifest}`, `kiln_snapshot::{SnapshotEngine, SnapshotInfo, RollbackReport}`, `kiln_gateway::UpstreamTarget`, `kiln_ipc::IpcClient`.
- Produces (JSON-RPC methods on `appkilnd` Named Pipe):
  - Runner control & events:
    - `register_runner_control({ app_id, pid, hwnd, control_pipe, mode }) -> { ok: true }`
    - `unregister_runner_control({ app_id, pid }) -> { ok: true }`
    - `report_runner_event({ app_id, pid, event: ... }) -> { ok: true }`
    - `poll_companion_requests({}) -> { requests: Vec<{ app_id: String, requested_at_ms: u64 }> }` (drains pending ear-tab/`Alt+K` open requests for `appkiln-studio`)
    - `get_app_window_bounds({ app_id }) -> WindowBoundsSnapshot`
    - `capture_app_screenshot({ app_id }) -> { png_base64: String, width: u32, height: u32, source: String }`
    - `set_element_pick_mode({ app_id, enabled: bool }) -> { ok: true, supported: bool }`
    - `get_app_browser_errors({ app_id, clear?: bool }) -> { errors: Vec<BrowserErrorEntry> }`
  - Hybrid mode & Companion sessions:
    - `open_companion_session({ app_id }) -> CompanionSessionSnapshot` (auto-upgrades `StaticDist` -> `DevServer` if applicable)
    - `close_companion_session({ app_id }) -> { ok: true, rebuild: RebuildOutcome }` (cancels active turn; if static-capable and modified or upgraded from static, triggers incremental rebuild back to static with dev fallback on error)
    - `get_companion_session({ app_id }) -> CompanionSessionSnapshot`
    - `send_companion_message({ app_id, prompt, screenshot_png_base64?, picked_element?, include_logs? }) -> { turn_id: String }`
    - `respond_companion_approval({ app_id, approval_id, decision }) -> { ok: true }`
    - `cancel_companion_turn({ app_id }) -> { ok: true }`
    - `trigger_app_rebuild({ app_id }) -> RebuildOutcome`
  - Snapshot timeline & 6-step safe rollback:
    - `list_app_snapshots({ app_id }) -> { snapshots: Vec<SnapshotInfo> }`
    - `rollback_app_snapshot({ app_id, target_rev, restore_data: bool }) -> RollbackAppResult { report: RollbackReport, deps_synced: bool, relaunched: bool, rebuild_warning: Option<String> }`
  - `LaunchOutcome`: preserves existing `root_pid: u32` (`0` when running purely in `StaticDist` without a backend process) and adds `serve_mode: ServeMode` so M1 callers remain backwards-compatible.
  - `ServeMode`: `"static_dist" | "dev_server" | "native_gui"`
  - `RebuildOutcome`: `{ status: "switched_to_static", dist_dir } | { status: "fallback_to_dev", error } | { status: "not_applicable" }`
  - `CompanionSessionSnapshot`: `{ app_id, app_name, kind, serve_mode, status: "idle" | "running" | "awaiting_approval" | "rebuilding" | "error", messages: Vec<CompanionChatMessage>, streaming_text: String, tool_activities: Vec<ToolActivityEntry>, pending_approval: Option<ApprovalRequest>, picked_element: Option<PickedElementInfo>, browser_errors: Vec<BrowserErrorEntry>, last_backup: Option<DataBackupResult>, last_snapshot: Option<SnapshotInfo>, rebuild_warning: Option<String>, error: Option<String>, has_uncommitted_edits: bool }`

- [ ] **Step 1: Add `kiln-window` and `base64` to `apps/appkilnd/Cargo.toml` and write failing integration tests in `apps/appkilnd/tests/m2_companion_and_hybrid.rs`**

Pin Review Focus #3, #4, and #5:
- `hybrid_static_to_dev_upgrade_and_rebuild_back_to_static`:
  1. Seed an `Installed` web app sandbox with `build` (`cmd: node`, writing `dist/index.html`) + `staticDist: "dist"` and a tiny Node HTTP server as `start`.
  2. Call `launch_app({ app_id, open_window: false })` -> verify `serve_mode == "static_dist"` and `kiln-gateway` serves `dist/index.html` with zero backend `root_pid` (`root_pid == 0` or `serve_mode == "static_dist"`).
  3. Call `open_companion_session({ app_id })` -> verify `appkilnd` starts the dev server, waits for HTTP readiness, switches `kiln-gateway` route to `HttpBackend`, and returns `serve_mode == "dev_server"`.
  4. Call `close_companion_session({ app_id })` -> verify incremental build runs, gateway switches back to `StaticDir`, dev server tree is terminated, and `rebuild.status == "switched_to_static"`.
- `hybrid_rebuild_failure_gracefully_falls_back_to_dev_server`:
  1. Break the app's build script so `build.cmd` exits non-zero with a stderr message containing a secret value.
  2. Call `trigger_app_rebuild({ app_id })` (or `close_companion_session`) -> verify `rebuild.status == "fallback_to_dev"`, error message has `[REDACTED_SECRET]`, dev server remains alive and reachable through `kiln-gateway`!
- `browser_errors_and_ear_tab_events_redact_secrets_and_queue_companion_open`:
  1. Call `report_runner_event` with a `BrowserError` containing a configured app secret and an `EarTabClicked` event.
  2. Call `get_app_browser_errors` -> verify secret is replaced with `[REDACTED_SECRET]`.
  3. Call `poll_companion_requests` -> verify `app_id` is returned once and drained on the next poll.
- `rollback_app_snapshot_stops_app_restores_safely_syncs_deps_and_relaunches`:
  1. Create a running app with v1 snapshot (including 3-bucket backup), modify a source file + `package.json` + write an unlisted `user_file.txt`, commit v2.
  2. Call `rollback_app_snapshot({ app_id, target_rev: v1, restore_data: false })` -> verify app stopped before rollback, v1 source restored, `user_file.txt` preserved, `userdata/` NOT overwritten (`restored_data == false`), `deps_synced == true` (setup re-ran because `package.json` changed), and app relaunched cleanly!
- `companion_session_prevents_idle_exit_and_cleans_up_on_delete_app`:
  1. Start `appkilnd` with `--idle-secs 1`, open a Companion session -> verify daemon stays alive past 1.5s; close Companion -> verify daemon exits cleanly when idle.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p appkilnd --test m2_companion_and_hybrid`
Expected: FAIL (`method not found`).

- [ ] **Step 3: Implement `window_hub.rs`, `companion.rs`, update `app_runner.rs` and `daemon.rs`**

Key contract details:
- `apps/appkilnd/src/window_hub.rs`:
  - `WindowHub` tracks per-`app_id`: `RunnerControlEntry { pid, hwnd, control_pipe, mode, last_bounds }`, bounded `VecDeque<BrowserErrorEntry>` (max 100), latest `Option<PickedElementInfo>`, and pending `companion_requests: VecDeque<(String, u64)>` (deduplicated per `app_id`).
  - Helper `call_runner_control(&self, app_id, method, params)` connects via `IpcClient::connect_once(&control_pipe)` with a 5s timeout (dropping stale control entry on broken pipe so disconnects never wedge `appkilnd`).
  - `broadcast_border_style(BorderStyle)` spawns best-effort parallel `set_border_style` calls to all registered runners whenever `update_settings` updates `border_visible` or `border_width_px`.
  - `capture_screenshot(app_id)`: for `Web`, tries runner `capture_preview` RPC first, falling back to `spawn_blocking(|| capture_window_png(hwnd))`; for `NativeGui`, runs `spawn_blocking(|| capture_window_png(hwnd))` directly.
- `apps/appkilnd/src/app_runner.rs`:
  - Upgrade `ManagedAppEntry` with `serve_mode: ServeMode`, optional `handle_id: Option<SandboxHandleId>` (None when running purely in `StaticDist` mode!), optional `overlay_pid`/`overlay_stop`/`overlay_task`, and `daemon_pipe: String`.
  - In `launch_app`:
    - Check if `app_record.state == AppState::Installed` AND `manifest.kind == AppKind::Web` AND `manifest.build` has an existing safe `staticDist/index.html` inside `workspace/`: if so, serve immediately via `UpstreamTarget::StaticDir { path }` (`ServeMode::StaticDist`) with zero dev-server child process!
    - For `Web` runner spawn, pass `--pipe <daemon_pipe> --border-width <w> --border-visible <bool>` from current `Settings`.
    - For `NativeGui` with `open_window == true`, after readiness finds target `hwnd` (via `kiln_window::find_top_level_window_for_pids`), spawn `appkiln-runner.exe --mode overlay --app-id <id> --target-hwnd <hwnd> --pipe <daemon_pipe> --border-width <w> --border-visible <bool>` and clean it up automatically when `stop_app` / backend exit fires.
  - Add `ensure_dev_mode(&self, root, settings, app_id) -> Result<ServeMode, String>`: idempotently transitions `StaticDist` -> spawns `manifest.start`, waits for HTTP readiness, atomically swaps `gateway.set_route(app_id, UpstreamTarget::HttpBackend { port })`, asks runner to `reload_page`, updates `entry.serve_mode = ServeMode::DevServer`.
  - Add `rebuild_and_switch_to_static(&self, root, settings, app_id) -> Result<RebuildOutcome, String>`: runs `manifest.build` via `SandboxDriver::exec_command` (gated by `ToolPolicyGate` + redacted output); if exit 0 and safe `staticDist/index.html` exists, atomically swaps `gateway.set_route(app_id, UpstreamTarget::StaticDir { path })`, terminates dev backend tree, reloads runner, sets `ServeMode::StaticDist`; on build failure, leaves dev server untouched and returns `RebuildOutcome::FallbackToDev { error: redacted }`.
- `apps/appkilnd/src/companion.rs`:
  - `CompanionSessionManager`: holds per-app `CompanionSessionEntry` (`messages`, `streaming_text`, `tool_activities`, `pending_approval` + `oneshot::Sender<ApprovalDecision>`, `active_cancel: Option<CancellationToken>`, `uncommitted_created_paths: Vec<PathBuf>`, `was_upgraded_from_static: bool`, `has_modifications_in_session: bool`).
  - `has_active_sessions(&self) -> bool` wired into `DaemonState::is_idle(...)`.
  - `send_message(...)` spawns a Tokio task invoking `CustomizerOrchestrator::run_turn`, updating streaming deltas, tool activities, pre-write backup status, approval gate, and snapshot info in real time, and recording `created_paths` even on failure/cancel.
- `apps/appkilnd/src/daemon.rs`:
  - Wire all M2 RPC methods cleanly (all heavy I/O / WGC / build / rollback calls run outside `DaemonState` mutex!).
  - Implement 6-step `handle_rollback_app_snapshot`:
    1. Cancel any active Companion turn for `app_id`; capture whether app was running and collect `uncommitted_created_paths`.
    2. `supervisor.stop_app(&app_id).await` (releases all file, SQLite, and WebView2 handles).
    3. Compute `changed_files_between("HEAD", &target_rev)` + `SnapshotEngine::rollback(&target_rev, &manifest, restore_data, &uncommitted_paths)` inside `spawn_blocking`.
    4. If `touches_dependency_manifest(&changed_files)`, run `manifest.setup` incremental sync via `SandboxDriver::exec_command`.
    5. Clear `uncommitted_created_paths`; if app was running before rollback, relaunch it (and if `Installed` with `build`, refresh static build with graceful dev fallback).
    6. Return `RollbackAppResult`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p appkilnd`
Expected: PASS (all M0 + M1 + M2 daemon tests pass, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkilnd/
git commit -m "feat(daemon): 实现 WindowHub、静态与开发混合态切换、Companion 会话编排与安全回滚 RPC"
```

---

### Task 6: `appkiln-studio` Multi-Window Magnetic `Kiln Companion` Coordinator & M2 Tauri Command Bridges

**Files:**
- Modify: `apps/appkiln-studio/Cargo.toml`
- Modify: `apps/appkiln-studio/capabilities/default.json`
- Create: `apps/appkiln-studio/src/companion.rs`
- Modify: `apps/appkiln-studio/src/commands.rs`
- Modify: `apps/appkiln-studio/src/main.rs`

**Interfaces:**
- Consumes: `kiln_window::{compute_companion_dock_rect, DockSide, RectPx, WindowBoundsSnapshot}`, `appkilnd` M2 JSON-RPC methods from Task 5.
- Produces:
  - `apps/appkiln-studio/capabilities/default.json`: `"windows": ["main", "companion"]`, permissions include `"core:default"`, `"core:window:allow-start-dragging"`, `"core:window:allow-close"`, `"core:window:allow-minimize"`.
  - Tauri commands exposed to `apps/web-ui`:
    - `open_companion_window(app_id: String) -> CompanionWindowState`
    - `close_companion_window() -> { ok: true, rebuild?: RebuildOutcome }`
    - `set_companion_pinned(pinned: bool) -> CompanionWindowState`
    - `get_companion_window_state() -> CompanionWindowState` (`{ open: bool, app_id: Option<String>, pinned: bool, dock_side: Option<DockSide> }`)
    - `capture_app_screenshot(app_id: String) -> Value`
    - `set_element_pick_mode(app_id: String, enabled: bool) -> Value`
    - `get_app_browser_errors(app_id: String, clear: Option<bool>) -> Value`
    - `get_companion_session(app_id: String) -> Value`
    - `send_companion_message(app_id: String, prompt: String, screenshot_png_base64: Option<String>, picked_element: Option<Value>, include_logs: Option<bool>) -> Value`
    - `respond_companion_approval(app_id: String, approval_id: String, decision: String) -> Value`
    - `cancel_companion_turn(app_id: String) -> Value`
    - `trigger_app_rebuild(app_id: String) -> Value`
    - `list_app_snapshots(app_id: String) -> Value`
    - `rollback_app_snapshot(app_id: String, target_rev: String, restore_data: bool) -> Value`

- [ ] **Step 1: Add `kiln-window` to `apps/appkiln-studio/Cargo.toml` and write failing unit tests in `apps/appkiln-studio/src/companion.rs` / `commands.rs`**

Tests covering Review Focus #2 and #5:
- `companion_url_encodes_app_id_and_standalone_flag`: verifies generated URL path is `companion?appId=<id>&standalone=1` (properly escaping invalid chars / rejecting empty `app_id`).
- `dock_rect_diff_threshold_avoids_jitter_and_handles_dpi_physical_width`: verifies physical Companion width scales proportionally with target DPI (`(420.0 * dpi as f64 / 96.0).round() as i32`), ignores sub-2px jitter, and respects `pinned == false` (returns `None` so user free-drag is never overwritten!).
- `rollback_params_pass_restore_data_explicitly`: verifies `build_rollback_params(app_id, rev, false)` preserves explicit boolean `restore_data: false` and rejects empty `app_id` or `target_rev`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p appkiln-studio`
Expected: FAIL because `companion` module and M2 commands do not exist yet.

- [ ] **Step 3: Implement `capabilities/default.json`, `src/companion.rs`, `src/commands.rs`, and wire `src/main.rs`**

Key contract details:
- `CompanionWindowController` stored in Tauri app state (`Arc<CompanionWindowController>`):
  - `open_for_app(app_handle, studio_state, app_id)`:
    1. Calls `appkilnd` `open_companion_session({ app_id })` first (triggering static->dev upgrade if needed).
    2. Queries `get_app_window_bounds({ app_id })` (best-effort; falls back to primary monitor right side if window bounds not yet reported).
    3. Computes initial physical `DockPlacement` via `compute_companion_dock_rect(bounds.rect, bounds.work_area, scaled_width, scaled_gap)`.
    4. If `app_handle.get_webview_window("companion")` already exists: navigates it to `/companion?appId=<app_id>&standalone=1`, repositions if pinned, shows & focuses it; otherwise builds a new `WebviewWindowBuilder::new(app_handle, "companion", WebviewUrl::App(url.into())).title("AppKiln Companion").decorations(false).resizable(true).skip_taskbar(true).min_inner_size(340.0, 480.0)...` and applies `PhysicalPosition` + `PhysicalSize`!
  - Background **Dock Coordinator** Tokio task started in `appkiln-studio` `.setup(...)`:
    - Every 250ms polls `appkilnd` `poll_companion_requests`: whenever an ear-tab click or `Alt+K` arrives for `app_id`, automatically calls `open_for_app(...)` so clicking the ear-tab in ANY sandboxed WebView2 or native GUI window instantly snaps `Kiln Companion` open beside it!
    - While `"companion"` window is open and `pinned == true`, queries `get_app_window_bounds(active_app_id)` every 160ms:
      - If target window minimized or hidden -> hides Companion (`window.hide()`); when restored -> shows (`window.show()`) and snaps back to `DockPlacement`.
      - If target bounds moved by `>= 2px` -> updates `set_position(PhysicalPosition)` and `set_size(PhysicalSize)` without stealing focus!
      - If target app closed (`WindowBounds` not found / app no longer running) -> marks target detached cleanly without leaving a stuck window.
  - On Companion window close (`WindowEvent::Destroyed` or `close_companion_window` command) AND during `RunEvent::Exit` (before `unregister_client_best_effort`): invokes `close_companion_session({ app_id })` on `appkilnd` (best-effort with short timeout on app exit) so static rebuild runs cleanly and idle-exit unblocks!

- [ ] **Step 4: Run tests and check build**

Run: `cargo test -p appkiln-studio`
Expected: PASS (all unit tests pass, 0 warnings).

- [ ] **Step 5: Commit**

```powershell
git add apps/appkiln-studio/
git commit -m "feat(studio): 实现磁吸伴生 Kiln Companion 多窗协调器与 M2 Tauri 命令桥接"
```

---

### Task 7: `apps/web-ui` Bilingual `Kiln Companion` UI, Red-Box Canvas Annotator, Rollback Timeline & Studio Micro-Border Controls

**Files:**
- Modify: `apps/web-ui/src/lib/kilnApi.ts`
- Modify: `apps/web-ui/src/components/ApprovalCard.tsx`
- Create: `apps/web-ui/src/components/ScreenshotAnnotator.tsx`
- Create: `apps/web-ui/src/components/SnapshotTimeline.tsx`
- Create: `apps/web-ui/src/pages/CompanionPanel.tsx`
- Modify: `apps/web-ui/src/pages/StudioDashboard.tsx`
- Modify: `apps/web-ui/src/App.tsx`
- Modify: `apps/web-ui/src/i18n/locales/zh-CN.json`
- Modify: `apps/web-ui/src/i18n/locales/en.json`
- Create: `apps/web-ui/src/__tests__/companion.test.ts`

**Interfaces:**
- Consumes: All 14 Tauri commands added in Task 6 (`open_companion_window`, `close_companion_window`, `set_companion_pinned`, `get_companion_window_state`, `capture_app_screenshot`, `set_element_pick_mode`, `get_app_browser_errors`, `get_companion_session`, `send_companion_message`, `respond_companion_approval`, `cancel_companion_turn`, `trigger_app_rebuild`, `list_app_snapshots`, `rollback_app_snapshot`).
- Produces:
  - Full borderless `/companion?appId=<id>&standalone=1` Companion experience + running-app Companion selector when visiting `/companion` inside Studio.
  - Pure testable helpers in `apps/web-ui/src/lib/kilnApi.ts` / `ScreenshotAnnotator.tsx`:
    - `normalizeAnnotationBox(start: Point, end: Point): RectBox` (handles right-to-left / bottom-to-top drags, clamps to image bounds)
    - `stripDataUrlPrefix(dataUrl: string): string` (extracts raw Base64 PNG for `sendCompanionMessage`)
    - `formatPickedElementSummary(el: PickedElementInfo): string` (safe plain-text badge label, truncated cleanly)
    - `parseCompanionParams(search: string): { appId: string | null; standalone: boolean }`

- [ ] **Step 1: Write failing unit tests in `apps/web-ui/src/__tests__/companion.test.ts`**

Pin Review Focus #1 (XSS-safe plain-text formatting & payload hygiene) and Canvas annotation geometry:
- `parseCompanionParams` parses `?appId=a1b2c3d4&standalone=1`, defaults `standalone = false`, trims/rejects empty `appId`.
- `normalizeAnnotationBox` handles reverse drags (`end < start`), zero-area clicks (rejected `< 4px`), and clamps out-of-bounds pointer coords to `[0, width] x [0, height]`.
- `stripDataUrlPrefix` strips `data:image/png;base64,` cleanly and passes raw Base64 unchanged.
- `formatPickedElementSummary` truncates long text and keeps HTML/script payloads inert as plain strings (never strips silently or evaluates).
- Existing `i18n.test.ts` enforces 100% key parity between `zh-CN.json` and `en.json` across every new `companion.*`, `annotator.*`, `timeline.*`, and `dashboard.border.*` key!

- [ ] **Step 2: Run Vitest to verify new tests fail**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL because new helpers and i18n keys are not implemented yet.

- [ ] **Step 3: Implement M2 frontend modules following modern web accessibility & UX standards**

Key UI/UX & engineering requirements:
- `apps/web-ui/src/lib/kilnApi.ts`: add exact TypeScript interfaces matching Rust serialization casing (`SnapshotInfo` / `DataBackupResult` / `RollbackReport` use `camelCase` per `kiln-snapshot` `#[serde(rename_all = "camelCase")]`; daemon RPC wrappers & `CompanionSessionSnapshot` / `RollbackAppResult` / `ScreenshotCaptureResult` / `PickedElementInfo` / `BrowserErrorEntry` / `CompanionWindowState` use `snake_case`) + typed `invoke` wrappers + pure helpers.
- `apps/web-ui/src/components/ApprovalCard.tsx`: add optional `onSubmitDecision?: (decision: ApprovalDecision) => Promise<void>` prop (keeps `jobId?: string` backwards-compatible for `OnboardingDrawer.tsx` while allowing `CompanionPanel.tsx` to pass `(d) => respondCompanionApproval(appId, req.id, d)`).
- `apps/web-ui/src/components/ScreenshotAnnotator.tsx`:
  - Native `<dialog>` modal (with `tabIndex={-1}` heading focus on `showModal()`, `closedby="any"` + `bindDialogLightDismiss`, `closedby="none"` while exporting) displaying the captured screenshot on an HTML5 `<canvas>` with HiDPI (`devicePixelRatio`) crisp scaling.
  - Supports **Red Box Rectangle** (default) and **Freehand Red Brush** (`#dc2626`, 3px stroke) using Pointer Events (`setPointerCapture` for smooth drags), Undo last stroke, Clear all, and Apply (composites base screenshot + red annotations into a clean PNG via `canvas.toDataURL("image/png")` -> `stripDataUrlPrefix`).
- `apps/web-ui/src/components/SnapshotTimeline.tsx`:
  - Renders chronological Shadow Git snapshots (`shortRev`, natural-language `summary`, formatted timestamp, milestone `tags` badges like `v1`, and "含数据备份 / Data backup" pill when `hasDataBackup === true`).
  - Clicking "回滚到此版本 / Roll back" opens an inline or native `<dialog>` confirmation with the **explicitly default-unchecked** checkbox: "同时恢复改造前的应用数据 / Also restore app data from before this change" (disabled with explanation when `!snapshot.hasDataBackup`).
  - Shows rollback completion feedback (including whether dependencies were automatically re-synced).
- `apps/web-ui/src/pages/CompanionPanel.tsx`:
  - Compact 380–440px-friendly vertical flex layout designed for borderless magnetic docking:
    1. **Top Draggable Bar**: uses `getCurrentWindow().startDragging()` on header mousedown when unpinned (never dragging when clicking buttons!), displays App Name, `ServeMode` badge (`静态托管` / `开发热更新` / `原生窗口`), **Pin/Unpin (图钉)** toggle button (`aria-pressed`), and **Close (`×`)** button.
    2. **Context Preview Strip**: screenshot thumbnail + Refresh button + Annotate (Red Box) button (badge shows "已标注 / Annotated" when edited) + **"指哪改哪" (Pick Element)** toggle button (WebView2 only; disabled with tooltip for Native GUI) + Picked Element removable chip (all fields rendered as plain JSX text) + Error indicator red dot with live count (expands redacted Console/Network/Backend error list drawer; toggle to include logs).
    3. **Tab Switcher**: `对话改造 / Chat` vs `版本回滚 / Timeline` (with snapshot count badge).
    4. **Chat View**: streaming message list (user prompt, attached thumbnail indicator, streaming assistant text, collapsible tool activity pills), inline Yellow `ApprovalCard` whenever `session.pending_approval` is present, **Build-Error Fallback Banner** when `rebuild_warning` exists (with one-click "让 AI 修复构建错误 / Ask AI to Fix Build" button), Cancel Turn button while running, and bottom prompt composer (`Ctrl+Enter` / `Enter` submit, explicit "保存并重新编译静态版 / Rebuild Static" trigger when in upgraded dev mode).
- `apps/web-ui/src/App.tsx`:
  - When `route === "/companion"` and `standalone === true` with an `appId`: render `<CompanionPanel appId={appId} standalone />` directly full-bleed (NO Studio top nav header!).
  - When `route === "/companion"` inside Studio main window (no `standalone`): render a clean selector of running apps with one-click "打开磁吸伴生窗 / Open Magnetic Companion" buttons (plus quick Launch CTA if none running).
- `apps/web-ui/src/pages/StudioDashboard.tsx`:
  - Add **"AI 伴生改造 / Customize"** button on every running app card calling `openCompanionWindow(app.id)`.
  - Add live **Sandbox Micro-Border Settings** in Preferences: toggle `borderVisible` ("显示沙盒微框 / Show sandbox micro-border") and segmented `1px` / `2px` selector (`borderWidthPx`) calling `saveSettings(...)` (which broadcasts live to all open runner windows via `appkilnd`).
- `apps/web-ui/src/i18n/locales/{zh-CN,en}.json`: add all new keys with exact structural parity.

- [ ] **Step 4: Run frontend unit tests and production build**

Run: `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build`
Expected: PASS (all Vitest tests including `i18n.test.ts` and `companion.test.ts` pass; `tsc --noEmit && vite build` exits 0 with zero errors).

- [ ] **Step 5: Commit**

```powershell
git add apps/web-ui/
git commit -m "feat(ui): 实现磁吸 Kiln Companion 伴生界面、红框标注画板、快照回滚时间轴与微框设置"
```

---

### Task 8: M2 Whole-Workspace Verification Gate & Live Windows 11 Dual-Track E2E Validation

**Files:**
- Verification gate only (any real-device defects discovered during live testing are fixed cleanly with dedicated regression tests and commits).

**Interfaces:**
- Consumes: All binaries (`appkilnd.exe`, `appkiln-runner.exe`, `appkiln-studio.exe`) and frontend bundle produced in Tasks 1–7.
- Produces: Verified passing test suite, release build, and real Windows 11 E2E evidence across both WebView2 and Native GUI customization flows.

- [ ] **Step 1: Run full workspace unit, integration, and frontend verification**

Run:
```powershell
cargo test --workspace
pnpm --dir apps/web-ui test
pnpm --dir apps/web-ui build
cargo build --release --workspace
```
Expected: All Rust tests pass (0 failed, 0 ignored, 0 compiler warnings), all Vitest tests pass, `tsc --noEmit && vite build` passes, and `--release` binaries compile cleanly into `target/release/`.

- [ ] **Step 2: Execute Live Windows 11 Dual-Track Verification (`--release`)**

Verify on real Windows 11 desktop:
1. **Track A — WebView2 Hosted App (`blank-web-vite`)**:
   - Launch `appkiln-studio.exe` -> import & launch `blank-web-vite` -> verify terracotta 2px Shadow DOM micro-border and collapsible ear-tab render cleanly on the independent WebView2 app window.
   - Toggle `borderWidthPx` (`1px`/`2px`) and `borderVisible` in Studio Preferences -> verify live update on the running WebView2 window without restart.
   - Click ear-tab (or press `Alt+K`) -> verify borderless `Kiln Companion` snaps magnetically to the right (or auto-flips left when moving target window near the right monitor edge).
   - Toggle **Pin/Unpin (图钉)** -> drag Companion freely -> re-pin and verify it snaps back cleanly.
   - Click **Refresh Screenshot** -> open **Red-Box Annotator** -> draw a red box -> apply -> click **"指哪改哪" (Pick Element)** -> click an element in the WebView2 app -> verify picked element badge populates and pick mode exits immediately.
   - Send a live customization request (or test with local/configured LLM) -> verify pre-write 3-bucket backup, live HMR update, and new Shadow Git snapshot in Timeline.
   - Roll back to `v1` with **"同时恢复改造前的应用数据"** unchecked -> verify code reverts while `localStorage` / `userdata` remains intact; then test rollback with data restore checked -> verify pre-edit data restores cleanly.
2. **Track B — Native Desktop GUI App (`blank-python-gui`)**:
   - Import & launch `blank-python-gui` -> verify `appkiln-runner.exe --mode overlay` attaches click-through micro-border + right-edge ear-tab aligned to `DWMWA_EXTENDED_FRAME_BOUNDS` (DPI-accurate, no focus steal).
   - Minimize & restore the Python GUI window -> verify overlay hides/reappears cleanly.
   - Click the native ear-tab -> verify magnetic `Kiln Companion` opens beside the Python window and captures a crisp GPU-safe PNG screenshot via `Windows.Graphics.Capture` (non-black frame).
   - Close the Python GUI window -> verify overlay process exits immediately with zero orphan processes and `appkilnd` cleanly drops the running app.

- [ ] **Step 3: Capture & inspect screenshots and verify clean git status**

Confirm zero orphan `appkilnd.exe` / `appkiln-runner.exe` / `appkiln-studio.exe` processes remain after exit, verify `git status` is clean, and record exact verification evidence before reporting completion.
