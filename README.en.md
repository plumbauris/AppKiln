<div align="center">

# Fictil

**Turn GitHub repos into standalone Windows apps you can reshape with AI.**

[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11-0078D6.svg)](#requirements--honest-boundaries)
[![Version](https://img.shields.io/badge/Stable-v0.2.2-green.svg)](https://github.com/plumbauris/Fictil/releases/tag/v0.2.2)
[![Preview](https://img.shields.io/badge/Preview-v0.3.0--beta.1-orange.svg)](https://github.com/plumbauris/Fictil/releases/tag/v0.3.0-beta.1)

[简体中文](./README.md) | **English**

</div>

---

> [!NOTE]
> **Current Stable `v0.2.2` (M7 Smart Auto-Tile Pair + 13 live-verified curated recipes + automated CI/Release); latest Preview `v0.3.0-beta.1` (M6 AI Malleable Desktop Widgets, 2 frosted-glass widget templates, and one-click Pin to Desktop in Studio & Pill).** Download the per-user NSIS installer from [GitHub Releases](https://github.com/plumbauris/Fictil/releases), or switch between Stable / Preview channels under Settings → About. See [CHANGELOG.md](./CHANGELOG.md) for full details.

## What Is Fictil?

**Fictil** (Chinese name: **软陶**, literally *polymer clay*) is a desktop **Malleable Software** sandbox and AI customization platform built for everyday Windows users.

Most modern software arrives like fired porcelain—frozen into whatever shape its original author chose. Meanwhile, GitHub holds thousands of brilliant open-source tools, personal utilities, and AI apps that remain out of reach for non-developers due to setup friction, fragile customization, and messy lifecycles.

**Fictil turns software back into clay**: drop in an open-source repo or a blank starter template, let AI get it running inside an isolated sandbox, use it as a real standalone window, visually reshape it with natural language whenever you like, and pin it to your desktop—with instant rollback and zero-residue uninstall always one click away.

---

## Quick Start (NSIS Installer)

Fictil v0.2 packages as a Tauri v2 NSIS installer (built locally via `pnpm run bundle:nsis` into `target/release/bundle/nsis/*-setup.exe` with `SHA256SUMS.txt`):

1. **No-admin installation**: Uses `currentUser` install mode—no UAC elevation required.
2. **Bilingual wizard**: Bundles **Simplified Chinese (`SimpChinese`)** and **English** with `displayLanguageSelector` enabled.
3. **WebView2 bootstrapper**: Uses `downloadBootstrapper` mode to fetch the Evergreen WebView2 Runtime if missing.
4. **Clean upgrade & uninstall shutdown**: NSIS lifecycle hooks (`NSIS_HOOK_PREINSTALL` / `NSIS_HOOK_PREUNINSTALL`) invoke `fictil-launcher.exe --shutdown-daemon --no-ui` so any running `fictild.exe` exits gracefully before files are replaced or removed.
5. **First launch**: Choose a short ASCII path for `FictilRoot` (avoiding non-ASCII usernames and `MAX_PATH` limits), then import a curated recipe, blank template, local folder/ZIP, or GitHub URL.

---

## Curated Recipes & Blank Templates

Grounded in [recipes/curated/catalog.json](./recipes/curated/catalog.json) and `recipes/templates/`. Upstream recipe sources are **not** bundled in this repository; they are fetched only when a user chooses to import them and remain governed by their own upstream licenses.

### 13 Curated Open-Source Recipes

| ID | Name | Category | Kind | Stack | License | Secrets / BYOK | Static Build |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :---: |
| `omni-tools` | Omni-Tools | `frontend_tool` | `web` | react, vite, typescript | MIT | None | Yes |
| `mermaid-live-editor` | Mermaid Live Editor | `frontend_tool` | `web` | sveltekit, vite, typescript | MIT | None | Yes |
| `excalidraw` | Excalidraw | `frontend_tool` | `web` | react, vite, typescript | MIT | None | No |
| `regex-vis` | Regex-Vis | `frontend_tool` | `web` | react, vite, typescript | MIT | None | Yes |
| `svgomg` | SVGOMG | `frontend_tool` | `web` | svgo, rollup, web | MIT | None | Yes |
| `icones` | Icônes | `frontend_tool` | `web` | vue, vite, typescript | MIT | None | Yes |
| `flatnotes` | Flatnotes | `local_fullstack` | `web` | python, fastapi, vue, node | MIT | None | No |
| `datasette` | Datasette | `local_fullstack` | `web` | python, sqlite, datasette | Apache-2.0 | None | No |
| `sqlite-web` | sqlite-web | `local_fullstack` | `web` | python, flask, sqlite | MIT | None | No |
| `nextchat` | NextChat | `ai_web` | `web` | nextjs, react, typescript | MIT | Required / BYOK proxy supported | No |
| `streamlit-llm-examples` | Streamlit LLM Examples | `ai_web` | `web` | python, streamlit | Apache-2.0 | Required / BYOK proxy supported | No |
| `customtkinter-showcase` | CustomTkinter Showcase | `python_gui` | `native_gui` | python, customtkinter, tkinter | MIT | None | No |
| `ttkbootstrap-showcase` | ttkbootstrap Showcase | `python_gui` | `native_gui` | python, ttkbootstrap, tkinter | MIT | None | No |

### 4 Blank Starter Templates

| Template ID | Kind | Runtime | Description |
| :--- | :--- | :--- | :--- |
| `blank-web-vite` | `web` | Node 22 (pnpm) | Blank Vite + React + TypeScript starter with static build support |
| `blank-python-gui` | `native_gui` | Python 3.12 | Blank native Python desktop GUI starter (no web port needed) |
| `blank-widget-notes` | `web` (Widget) | Node 22 (pnpm) | Frosted transparent glass desktop sticky-note widget synced with `--fictil-*` tokens |
| `blank-widget-pomodoro` | `web` (Widget) | Node 22 (pnpm) | Frosted transparent glass Pomodoro timer widget with circular ring and chime |

---

## Keyboard Shortcuts

| Context | Shortcut | Action |
| :--- | :--- | :--- |
| Global desktop (customizable in Settings) | `Alt+Shift+K` (default) | Open or focus Fictil Studio Home |
| Studio Home | `Ctrl+J` (or `Cmd+J`) | Toggle the Home AI Assistant side drawer |
| Settings / Overlays | `Esc` | Return to Home or close the topmost overlay |
| AI model catalog drag handle (`≡`) | `↑` / `↓` (`Esc` cancels active drag) | Reorder models |
| Web app window (`bridge_script.js`) | `Alt+K` | Open / toggle magnetically docked `Fictil Companion` |
| Web element picker mode | `Esc` | Exit element picker mode |
| Screenshot annotator (`ScreenshotAnnotator`) | `R` / `B` | Switch between Box and Brush tools |
| Screenshot annotator | `Ctrl+Z` (or `Cmd+Z`) | Undo last annotation stroke |
| Home Assistant / Companion composer | `Enter` (`Shift+Enter` for newline) | Send prompt |
| Import modal / Companion tabs | `←` / `→` / `Home` / `End` | Navigate tabs with keyboard |

---

## Why Fictil?

| Traditional Open-Source Pain Points | With Fictil |
| :--- | :--- |
| **Setup nightmares**: Node/Python version clashes, broken dependencies, non-ASCII Windows paths & `MAX_PATH` bugs | **Zero-setup sandboxed launch**: Provisions portable runtimes inside an isolated no-admin sandbox; AI detects the stack, installs deps, and self-heals startup errors |
| **Rigid UIs & fear of breaking code**: Want a tweaked layout, new column, or translated UI, but afraid to touch source code | **Visual AI customization**: Magnetically docked companion AI window with element picking, screenshot annotations, automatic pre-edit snapshots, and one-click data-safe rollback |
| **Clunky lifecycle & leftovers**: Terminal windows + browser tabs, zombie background processes, scattered config & uninstall clutter | **Native-like desktop app experience**: Independent window & taskbar icon, direct Desktop/Start Menu shortcuts, and one-click zero-residue uninstall |
| **Risky `.env` secret juggling**: Manually pasting API keys into third-party repos and worrying about leaks | **Isolated secrets & BYOK proxy**: Per-app DPAPI secret vaults, optional revocable local BYOK proxy tokens, and real-time log redaction |

---

## Key Features & Engineering Highlights

| Area | Highlights |
| :--- | :--- |
| **No-Admin Windows Home Ready** | Zero Hyper-V, WSL2, or UAC requirements. Guides you to a short ASCII `FictilRoot` path (avoiding non-ASCII usernames & `MAX_PATH` issues) with same-volume NTFS hard-link cache deduplication (Disk Saver). |
| **Dual-Track App Support** | **Tier 1 (Web / Full-Stack)**: HTML/CSS/JS, Vite, React, Vue, Svelte, Next.js, Node/TS, Streamlit, Gradio, NiceGUI, FastAPI + frontend—hosted in independent WebView2 processes.<br>**Tier 1.5 (Python Desktop GUI)**: Prebuilt-wheel Tkinter, CustomTkinter, PySide6/PyQt6, and Flet apps—native Win32 windows with non-invasive overlay tracking and WGC capture. |
| **Permanent Origin, Persistent Data** | A local gateway + dynamic PAC routes every Web app to a permanent portless origin (`http://<app-id>.fictil.local/`), eliminating port-drift resets of `localStorage` and `IndexedDB` across restarts. |
| **Dual-Track Code & Data Rollback** | Source history lives in an isolated Shadow Git repo (`.fictil/history.git`) without polluting upstream `.git`. Rollback computes exact file deltas (never blind `git clean -fd`), while runtime user data and WebView2 storage are backed up before edits. |
| **Deterministic Guardrails & Secret Isolation** | Every AI tool call passes through a Rust **Tool Policy Gate** (strict write-path confinement + green/yellow/red plain-language approval). App process trees are reclaimed via **Windows Job Objects**. Per-app **DPAPI** vaults + revocable local BYOK proxy tokens ensure real API keys never leak to third-party sandboxes or logs. |
| **Floating Top Pill, Tray & Dynamic Glass** | Frameless top-edge floating pill (auto-hide hover expansion with app icons, fullscreen auto-avoidance), Windows system tray keep-alive, wallpaper-extracted dynamic glass theming, interactive hotkey recording, customizable 1–8 px sandbox border, and configurable app download folder. |
| **Home AI Assistant & Dual-Channel Auto-Update** | Dockable Studio Home AI Assistant for runtime inspection, failed-onboarding diagnostics, and approval-gated repairs; Settings "About" page with Stable & Preview GitHub Releases auto-update (SHA-256 verified) and secret-free diagnostics copy. |
| **Zero-Default Live Multi-Provider AI Catalog** | Clean zero-provider / zero-model defaults with 7 presets (OpenAI, Anthropic, Gemini, DeepSeek, OpenRouter, SiliconFlow, Ollama) and custom endpoints; automatic debounced `/models` discovery on key/loopback entry, instant-toggle checkboxes, reasoning tiers, and WebView2 Pointer Events drag reordering. |

---

## Architecture Overview

```text
Fictil/
├── crates/
│   ├── fictil-core/        # Domain models, fictil.manifest.json schema, SQLite registry, DPAPI secrets
│   ├── fictil-ipc/         # Local JSON-RPC over user-SID DACL-protected Named Pipes
│   ├── fictil-sandbox/     # SandboxDriver trait, WinUserlandSandbox, portable runtimes, Job Objects
│   ├── fictil-gateway/     # Local reverse proxy, dynamic PAC, static hosting, local BYOK token proxy
│   ├── fictil-snapshot/    # Shadow Git delta rollback & three-bucket user-data backup manager
│   ├── fictil-agent/       # Streaming LLM providers, Onboarding/Customizer/Studio Assistants, dep progress & Tool Policy Gate
│   ├── fictil-window/      # WebView2 host bridge, DLL-free native tracker, WGC capture, pill geometry & wallpaper theming
│   └── fictil-host/        # Managed install, AUMID shortcuts, autostart, GitHub Releases dual-channel updater & Disk Saver
├── apps/
│   ├── fictild/         # On-demand lightweight daemon (single registry writer, Studio Assistant & update coordinator)
│   ├── fictil-studio/   # Tauri v2 desktop app (Studio Home, floating Pill, system tray & Companion) + NSIS packaging
│   ├── fictil-runner/   # Standalone app window shell (WebView2 runner / native overlay host)
│   ├── fictil-launcher/ # Minimal Win32 GUI launcher (direct launch, single-instance focus, --shutdown-daemon)
│   └── web-ui/           # React + TypeScript + Vite + Tailwind + i18next
├── shims/                # Lightweight pure-Python path & QSettings redirect shim (no DLL injection)
├── recipes/              # 7 curated open-source recipes (curated/) & 2 blank templates (templates/)
├── scripts/              # PowerShell 5.1 build scripts (including build-nsis.ps1)
└── docs/                 # manifest-schema.md, architecture specs & implementation plans
```

---

## Build from Source & Package NSIS Installer

Prerequisites: Windows 10 1903+ / 11 x64, Rust stable (MSVC), Node.js, and pnpm. Run in **Windows PowerShell 5.1**:

```powershell
# 1. Install frontend dependencies, test, and build
pnpm --dir apps/web-ui install
pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build

# 2. Check and test the Rust workspace (no staged apps/fictil-studio/bin/ required)
cargo check --workspace; cargo test --workspace

# 3. Launch Studio in development mode
pnpm run dev:studio

# 4. Build the Tauri v2 NSIS installer and SHA256SUMS.txt
pnpm run bundle:nsis

# Optional: keep staged sidecar binaries in apps/fictil-studio/bin/ for inspection
powershell -ExecutionPolicy Bypass -File scripts/build-nsis.ps1 -KeepStaged
```

Outputs are written to `target/release/bundle/nsis/`:
- `*-setup.exe` (`lzma` compression, `currentUser` no-admin install, bilingual UI)
- `SHA256SUMS.txt` (SHA-256 checksum of the installer)

---

## Requirements & Honest Boundaries

- **Target OS**: Windows 10 1903+ / Windows 11 (x64, Home edition compatible, Evergreen WebView2 Runtime).
- **Honest Isolation Boundary**:
  - Current releases ship `WinUserlandSandbox`, designed to **prevent host pollution, constrain AI mistakes, and eliminate zombie processes**—with **zero kernel drivers and zero DLL injection** (avoiding AV false positives and app crashes). Third-party apps still execute under the current standard user token, so this is **not** a hardened sandbox for untrusted adversarial malware.
  - The pluggable `SandboxDriver` trait is designed for future strong-isolation backends (such as WSL2 MicroVMs, cloud sandboxes, and cross-platform drivers).
- **Currently Out of Scope**: Heavy native-compilation repos (C/C++, Rust, Go, C#, MSVC/CMake/`node-gyp`, `nvcc`), Docker/Postgres/Redis/K8s stacks, and full Electron source rebuilds.

---

## Documentation

- [fictil.manifest.json v1 Schema & Recipe Submission Guide](./docs/manifest-schema.md)
- [Contributing Guide](./CONTRIBUTING.md)
- [Changelog](./CHANGELOG.md)
- [Architecture & MVP Design Document (ZH)](./docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md)
- [Third-Party & Copyright Notice](./NOTICE)

## License

Licensed under the [Apache License 2.0](./LICENSE).
