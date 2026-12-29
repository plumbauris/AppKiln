<div align="center">

# AppKiln

**Turn GitHub repos into standalone Windows apps you can reshape with AI.**

[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11-0078D6.svg)](#requirements--honest-boundaries)
[![Status](https://img.shields.io/badge/Status-Early%20Development%20(v0.1)-orange.svg)](#documentation)

[简体中文](./README.md) | **English**

</div>

---

> [!NOTE]
> **AppKiln is currently in early active development (MVP v0.1).** Prebuilt installers are not yet published. See the [Architecture & MVP Design Document (ZH)](./docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md) for the complete engineering specification.

## What Is AppKiln?

**AppKiln** (Chinese name: **软陶**, literally *polymer clay*) is a desktop **Malleable Software** sandbox and AI customization platform built for everyday Windows users.

Most modern software arrives like fired porcelain—frozen into whatever shape its original author chose. Meanwhile, GitHub holds thousands of brilliant open-source tools, personal utilities, and AI apps that remain out of reach for non-developers due to setup friction, fragile customization, and messy lifecycles.

**AppKiln turns software back into clay**: drop in an open-source repo or a blank starter template, let AI get it running inside an isolated sandbox, use it as a real standalone window, visually reshape it with natural language whenever you like, and pin it to your desktop—with instant rollback and zero-residue uninstall always one click away.

---

## Why AppKiln?

| Traditional Open-Source Pain Points | With AppKiln |
| :--- | :--- |
| **Setup nightmares**: Node/Python version clashes, broken dependencies, non-ASCII Windows paths & `MAX_PATH` bugs | **Zero-setup sandboxed launch**: Provisions portable runtimes inside an isolated no-admin sandbox; AI detects the stack, installs deps, and self-heals startup errors |
| **Rigid UIs & fear of breaking code**: Want a tweaked layout, new column, or translated UI, but afraid to touch source code | **Visual AI customization**: Magnetically docked companion AI window with element picking, screenshot annotations, automatic pre-edit snapshots, and one-click data-safe rollback |
| **Clunky lifecycle & leftovers**: Terminal windows + browser tabs, zombie background processes, scattered config & uninstall clutter | **Native-like desktop app experience**: Independent window & taskbar icon, direct Desktop/Start Menu shortcuts, and one-click zero-residue uninstall |
| **Risky `.env` secret juggling**: Manually pasting API keys into third-party repos and worrying about leaks | **Isolated secrets & BYOK proxy**: Per-app DPAPI secret vaults, optional revocable local BYOK proxy tokens, and real-time log redaction |

---

## How It Works

### 1. Drop Source into an Isolated Sandbox
Paste a GitHub URL, drag in a local folder/ZIP, or start from curated open-source recipes and blank templates. AppKiln sets up portable runtimes (`uv`, `Node`, `pnpm`, `MinGit`) inside a self-contained sandbox without touching your system `PATH` or requiring administrator privileges, while an Onboarding Agent handles dependency installation, readiness checks, and self-healing retries.

### 2. Run as a Real Standalone Window
Your apps are never cramped inside a giant studio canvas or browser tab. Each runs as its own **independent Windows desktop window** with a dedicated taskbar icon—framed only by a subtle optional border (1–2px) and a collapsible edge tab.

### 3. Look at the UI and Talk to Change It
Click the edge tab (or press `Alt+K`) to slide out the magnetically docked **Kiln Companion** AI window right beside your running app without squeezing its layout. It automatically captures crisp window screenshots and backend/console logs, and supports:
- **Web apps**: Host-injected Shadow DOM element picker ("point and edit") capturing selectors, styles, and framework component hints.
- **Native desktop GUIs**: Black-screen-free `Windows.Graphics.Capture` window screenshots with built-in canvas box annotations.
- **Safety net**: Every AI edit automatically snapshots source code and runtime user data beforehand, letting you roll back in seconds without wiping personal data.

### 4. Pin to Desktop, Keep Shaping, or Uninstall Cleanly
Once you're happy with an app, pin it as a host-managed installation with an auto-extracted icon and Desktop / Start Menu shortcuts. Double-clicking launches the standalone window directly (skipping the studio; static/Vite apps cold-start in milliseconds via the built-in static server and seamlessly switch to live dev HMR whenever you summon AI). Done with an app? Uninstall removes the sandbox, per-app secret vault, shortcuts, and process tree with zero leftovers.

---

## Typical Use Cases

- **Turn GitHub gems into everyday desktop apps**: Run open-source local note apps, converters, dashboards, and utilities natively on Windows—and have AI tailor their labels, themes, layouts, or fields to your workflow.
- **Try open-source AI web apps effortlessly**: Launch Streamlit, Gradio, Next.js, or FastAPI AI tools without fighting virtualenvs or `.env` files, securely managing per-app keys or reusing your configured BYOK models through a revocable local proxy.
- **Sculpt personal micro-apps from scratch**: Start from a blank Web (Vite + React) or Python GUI (CustomTkinter) template, iterate visually with AI, and pin the finished tool right onto your desktop.

---

## Key Features & Engineering Highlights

| Area | Highlights |
| :--- | :--- |
| **No-Admin Windows Home Ready** | Zero Hyper-V, WSL2, or UAC requirements. Guides you to a short ASCII `KilnRoot` path (avoiding non-ASCII usernames & `MAX_PATH` issues) with same-volume NTFS hard-link cache deduplication (Disk Saver). |
| **Dual-Track App Support** | **Tier 1 (Web / Full-Stack)**: HTML/CSS/JS, Vite, React, Vue, Svelte, Next.js, Node/TS, Streamlit, Gradio, NiceGUI, FastAPI + frontend—hosted in independent WebView2 processes.<br>**Tier 1.5 (Python Desktop GUI)**: Prebuilt-wheel Tkinter, CustomTkinter, PySide6/PyQt6, and Flet apps—native Win32 windows with non-invasive overlay tracking and WGC capture. |
| **Permanent Origin, Persistent Data** | A local gateway + dynamic PAC routes every Web app to a permanent portless origin (`http://<app-id>.kiln.local/`), eliminating port-drift resets of `localStorage` and `IndexedDB` across restarts. |
| **Dual-Track Code & Data Rollback** | Source history lives in an isolated Shadow Git repo (`.kiln/history.git`) without polluting upstream `.git`. Rollback computes exact file deltas (never blind `git clean -fd`), while runtime user data and WebView2 storage are backed up before edits. |
| **Deterministic Guardrails & Secret Isolation** | Every AI tool call passes through a Rust **Tool Policy Gate** (strict write-path confinement + green/yellow/red plain-language approval). App process trees are reclaimed via **Windows Job Objects**. Per-app **DPAPI** vaults + revocable local BYOK proxy tokens ensure real API keys never leak to third-party sandboxes or logs. |
| **Open Multi-Provider BYOK & i18n** | Native streaming providers for **OpenAI-compatible (including Ollama / LM Studio), Anthropic, and Gemini** APIs, with bilingual English/Chinese UI, system proxy inheritance, and one-click mirror presets. |

---

## Architecture Overview

AppKiln is built as a **Rust Workspace (Tauri v2 core) + React/TypeScript frontend**, combining a compact footprint with native OS integration and strict process separation:

```text
AppKiln/
├── crates/
│   ├── kiln-core/        # Domain models, kiln.manifest.json schema, SQLite registry, DPAPI secrets
│   ├── kiln-ipc/         # Local JSON-RPC over user-SID DACL-protected Named Pipes
│   ├── kiln-sandbox/     # SandboxDriver trait, WinUserlandSandbox, portable runtimes, Job Objects
│   ├── kiln-gateway/     # Local reverse proxy, dynamic PAC, static hosting, local BYOK token proxy
│   ├── kiln-snapshot/    # Shadow Git delta rollback & three-bucket user-data backup manager
│   ├── kiln-agent/       # Streaming LLM providers, Onboarding/Customizer agents, Tool Policy Gate
│   ├── kiln-window/      # WebView2 host bridge, DLL-free native window tracker, WGC capture
│   └── kiln-host/        # Managed install, AppUserModelID shortcuts, zero-residue uninstall & Disk Saver
├── apps/
│   ├── appkilnd/         # On-demand lightweight daemon (auto-exits when idle, single registry writer)
│   ├── appkiln-studio/   # Tauri v2 desktop app (Studio console + magnetically docked Companion window)
│   ├── appkiln-runner/   # Standalone app window shell (WebView2 runner / native overlay host)
│   ├── appkiln-launcher/ # Minimal Win32 GUI launcher (shortcut target, zero console flash)
│   └── web-ui/           # React + TypeScript + Vite + Tailwind + i18next
├── shims/                # Lightweight pure-Python path & QSettings redirect shim (no DLL injection)
├── recipes/              # Curated open-source app recipes & blank starter templates
└── docs/                 # Architecture specs & implementation plans
```

---

## Requirements & Honest Boundaries

- **Target OS**: Windows 10 1903+ / Windows 11 (x64, Home edition compatible, Evergreen WebView2 Runtime).
- **Honest Isolation Boundary**:
  - v0.1 ships `WinUserlandSandbox`, designed to **prevent host pollution, constrain AI mistakes, and eliminate zombie processes**—with **zero kernel drivers and zero DLL injection** (avoiding AV false positives and app crashes). Third-party apps still execute under the current standard user token, so v0.1 is **not** a hardened sandbox for untrusted adversarial malware.
  - The pluggable `SandboxDriver` trait is designed for future strong-isolation backends (such as WSL2 MicroVMs, cloud sandboxes, and cross-platform drivers).
- **Out of Scope for v0.1**: Heavy native-compilation repos (C/C++, Rust, Go, C#, MSVC/CMake/`node-gyp`, `nvcc`), Docker/Postgres/Redis/K8s stacks, and full Electron source rebuilds.

---

## Documentation

- [Architecture & MVP Design Document (ZH)](./docs/superpowers/specs/2026-12-30-appkiln-architecture-design.md)

## License

Licensed under the [Apache License 2.0](./LICENSE).
