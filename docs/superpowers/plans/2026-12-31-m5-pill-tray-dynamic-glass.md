# M5（软陶灵动胶囊、系统托盘与壁纸动态玻璃）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为 AppKiln 实现 v0.2 第一阶段「软陶灵动胶囊（Kiln Pill）+ 展开玻璃岛 + 系统托盘与双态轻驻 + 壁纸动态取色磨砂玻璃 + 用户级开机自启（含 NSIS 零残留卸载）」。

**Architecture:** 在 `kiln-core` 扩展 100% 向后兼容 v0.1 的 `Settings` 增量字段；在 `kiln-window` 实现零轮询壁纸采样与 WCAG AA 对比度钳制引擎、Win11 原生 Acrylic/Mica 与 Win10 降级材质封装、全屏避让判定与高 DPI 胶囊几何算法；在 `kiln-host` 与 `appkilnd` 落地 `HKCU` 开机自启、主题令牌缓存、胶囊聚合摘要 RPC 与 NSIS 卸载清理；在 `appkiln-studio` 内以 Tauri v2 同窗变形承载 `/pill`、系统托盘、单实例唤醒与 Win32 全局热键/壁纸事件/全屏监听；最后在 `apps/web-ui` 交付动态玻璃 CSS 变量注入、`/pill` 灵动胶囊与展开玻璃岛及 Studio 双语设置面板。

**Tech Stack:** Rust (`kiln-core`, `kiln-window`, `kiln-host`, `appkilnd`, `appkiln-studio`), `image 0.25` (png/jpeg/bmp), Windows Win32 API (`windows 0.58`), Tauri v2 (`tray-icon`, `image-png`), React 19 + TypeScript + Tailwind CSS v4 + i18next + Vitest, NSIS.

**Spec:** `docs/superpowers/specs/2026-12-31-appkiln-v02-malleable-desktop-design.md`

## Global Constraints

- 目标平台：Windows 10 1903+ / Windows 11 x64（完整兼容家庭版，零管理员权限、零内核驱动、零 DLL 注入）。
- 开源协议：Apache-2.0，100% 洁净室原创代码，严禁复制 `fursonek/smooth` 等外部 GPL 代码。
- 开机自启仅允许写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AppKiln`（绝不写 `HKLM`），NSIS `NSIS_HOOK_PREUNINSTALL` 必须同步清理。
- 所有 JSON 读取必须剥离可选前导 UTF-8 BOM（`\u{feff}`）；`apps/web-ui/src/i18n/locales/{zh-CN,en}.json` 保持严格键对齐。
- 所有同步阻塞 Win32 API 与图像解码严禁阻塞 Tokio 异步工作线程（必须在 `spawn_blocking` 或专用 Win32 线程运行）。
- 动态取色前景正文对比度必须经 WCAG 2.1 算法钳制至 `>= 4.5:1`，描边对比度 `>= 3.0:1`。
- `appkilnd` 仍是 `registry.db` 的唯一写入者；保持 v0.1 `settings.json` 与 `registry.db` 100% 向后兼容。
- 所有 Git 提交（含子代理）必须遵循 Conventional Commits + 中文主题格式：`<type>(<scope>): <中文简明描述>`。

## Review Focus

1. **极端或恶意壁纸文件输入**：纯白、纯黑、全灰、高饱和荧光色、损坏文件头、符号链接/重解析点或超过 `32 MiB` 的巨图均不得崩溃或越界读取，必须安全回退且全部输出 Token 满足 WCAG AA 对比度（Task 1）。
2. **多 DPI（100%–200%）与非标准工作区（窄屏、顶置/左置任务栏）**：展开玻璃岛 `580×460 dp` 绝不能超出当前显示器工作区或覆盖顶置任务栏，收起态严格居中紧贴顶边（Task 1）。
3. **v0.1 旧版 `settings.json`（含/不含 UTF-8 BOM，缺失全部 v0.2 字段）平滑升级**：反序列化不得报错，必须补齐全部 v0.2 默认值（`themeMode: "wallpaper_dynamic"`、`pillEnabled: true`、`pillAutoHide: false`、`pillHotkey: "Alt+Shift+K"`、`autostartEnabled: false`、`autoTileCompanion: true`）（Task 1 & Task 2）。
4. **全局热键非法字符串或被其他软件占用冲突**：无修饰键（如 `"K"`）、非法键名或 `RegisterHotKey` 冲突失败时绝不得崩溃或阻断胶囊启动，必须平滑降级并标记 `hotkey_registered: false`（Task 3）。
5. **全屏避让防自我误杀与桌面壳层误判**：前景窗为 `appkiln-studio` 自身（展开玻璃岛/工作台）或桌面壳层（`Progman`/`WorkerW`）时绝不可隐藏胶囊；仅外部进程全屏独占或铺满显示器边界时隐藏（Task 1 & Task 3）。
6. **Omni 输入条粘贴恶意 Git 标志或含空白路径**：必须经既有 `validateGitUrl` / `validateLocalPath` 校验拦截并在玻璃岛内联报错，绝不绕过前端校验直接触发导入（Task 4）。

## File Structure

- `crates/kiln-core/src/settings.rs` / `lib.rs`：新增 `ThemeMode` 与 6 个带 `#[serde(default)]` 的 v0.2 `Settings` 字段。
- `crates/kiln-window/src/wallpaper_theme.rs`（新建）：壁纸安全读取、主色提取、WCAG AA 对比度钳制与明暗 `WallpaperThemeTokens` 生成。
- `crates/kiln-window/src/backdrop.rs`（新建）：基于 `RtlGetVersion` 的 Win11 Build ≥ 22621 判定、原生 Acrylic/Mica 与圆角 DWM 属性封装及 Win10 无黑边降级。
- `crates/kiln-window/src/fullscreen.rs`（新建）：`SHQueryUserNotificationState` + 前景窗显示器边界全屏遮挡检测（含纯函数判定与 Win32 实时探测）。
- `crates/kiln-window/src/pill_geometry.rs`（新建）：灵动胶囊收起态 / 吸顶细条态 / 展开玻璃岛态的 DPI 感知物理坐标计算。
- `crates/kiln-host/src/autostart.rs`（新建）：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AppKiln` 无管理员读写与命令格式化（支持测试子键隔离）。
- `apps/appkilnd/src/{jobs.rs, companion.rs, daemon.rs}`：新增活跃引导任务与伴生审批枚举、主题令牌缓存及 `get_theme_tokens` / `refresh_wallpaper_theme` / `get_pill_summary` / `set_autostart` RPC。
- `apps/appkiln-studio/nsis/hooks.nsh`：`NSIS_HOOK_PREUNINSTALL` 清理 `HKCU\...\Run\AppKiln`。
- `apps/appkiln-studio/src/{pill.rs, tray.rs, commands.rs, main.rs}`、`tauri.conf.json`、`capabilities/default.json`：`/pill` 同窗变形控制器、Win32 热键/壁纸变更/全屏/单实例消息线程、系统托盘与 `main` WebView 销毁轻驻生命周期。
- `apps/web-ui/src/lib/{theme.ts, kilnApi.ts}`、`src/pages/{PillView.tsx, StudioDashboard.tsx}`、`src/{App.tsx, index.css}`、`src/i18n/locales/{zh-CN,en}.json`：动态玻璃变量注入、`/pill` 胶囊与展开玻璃岛、Studio M5 设置项与完整双语翻译。

---

### Task 1: `kiln-core` v0.2 设置模型与 `kiln-window` 壁纸动态玻璃、系统材质、全屏避让及胶囊几何

**Files:**
- Modify: `crates/kiln-core/src/settings.rs`
- Modify: `crates/kiln-core/src/lib.rs`
- Modify: `crates/kiln-window/Cargo.toml`
- Create: `crates/kiln-window/src/wallpaper_theme.rs`
- Create: `crates/kiln-window/src/backdrop.rs`
- Create: `crates/kiln-window/src/fullscreen.rs`
- Create: `crates/kiln-window/src/pill_geometry.rs`
- Modify: `crates/kiln-window/src/lib.rs`

**Interfaces:**
- Consumes: `kiln_window::RectPx`, `kiln_window::WindowError`
- Produces:
  - `kiln_core::ThemeMode` (`WallpaperDynamic`, `WarmClay`; serde `snake_case`)
  - `kiln_core::Settings` 新增 `#[serde(default)]` 字段：`theme_mode: ThemeMode`, `pill_enabled: bool` (`true`), `pill_auto_hide: bool` (`false`), `pill_hotkey: String` (`"Alt+Shift+K"`), `autostart_enabled: bool` (`false`), `auto_tile_companion: bool` (`true`)
  - `kiln_window::ThemeTokenSource` (`Wallpaper`, `DwmAccent`, `WarmClayFallback`), `WallpaperThemeTokens`, `MAX_WALLPAPER_BYTES` (`32 * 1024 * 1024`), `contrast_ratio(fg: [u8; 3], bg: [u8; 3]) -> f64`, `compute_theme_tokens_from_rgb(rgb: [u8; 3], source: ThemeTokenSource) -> WallpaperThemeTokens`, `extract_dominant_rgb_from_rgba(rgba: &[u8], width: u32, height: u32) -> Option<[u8; 3]>`, `sample_wallpaper_file(path: &Path) -> Result<WallpaperThemeTokens, WindowError>`, `sample_system_wallpaper_theme() -> WallpaperThemeTokens`, `warm_clay_fallback_tokens() -> WallpaperThemeTokens`
  - `kiln_window::BackdropKind` (`Acrylic`, `Mica`, `None`), `WindowCornerStyle` (`Round`, `RoundSmall`, `Default`), `WindowsBackdropSupport` (`Win11Backdrop`, `Win10Fallback`), `detect_windows_build() -> u32`, `backdrop_support_for_build(build: u32) -> WindowsBackdropSupport`, `apply_window_backdrop(hwnd: isize, kind: BackdropKind, corners: WindowCornerStyle, dark_mode: bool) -> WindowsBackdropSupport`
  - `kiln_window::FullscreenCheckInputs`, `is_fullscreen_occlusion(inputs: &FullscreenCheckInputs) -> bool`, `detect_fullscreen_occlusion(own_pid: u32) -> bool`
  - `kiln_window::PillVisualState` (`Collapsed`, `AutoHiddenEdge`, `Expanded`), `compute_pill_rect(work_area: RectPx, dpi: u32, state: PillVisualState) -> RectPx`

- [ ] **Step 1: 编写 `kiln-core` v0.2 `Settings` 与向后兼容失败测试**

在 `crates/kiln-core/src/settings.rs` 底部添加 `#[cfg(test)] mod tests`，覆盖：
- `v01_settings_json_with_and_without_bom_populates_v02_defaults`：反序列化不含任何 v0.2 字段的 v0.1 JSON（纯文本及带 `\u{feff}` UTF-8 BOM 两种），断言 `theme_mode == ThemeMode::WallpaperDynamic`、`pill_enabled == true`、`pill_auto_hide == false`、`pill_hotkey == "Alt+Shift+K"`、`autostart_enabled == false`、`auto_tile_companion == true`。
- `v02_settings_roundtrip_camel_case_fields`：断言序列化后包含 `themeMode`、`pillEnabled`、`pillAutoHide`、`pillHotkey`、`autostartEnabled`、`autoTileCompanion` 且往返相等。

- [ ] **Step 2: 运行 `kiln-core` 测试确认失败**

Run: `cargo test -p kiln-core settings::tests`
Expected: FAIL（`ThemeMode` 与新增字段未定义）

- [ ] **Step 3: 实现 `kiln-core` `ThemeMode` 与 `Settings` 增量字段**

在 `crates/kiln-core/src/settings.rs` 定义 `ThemeMode`（`#[derive(Default)]` 默认 `WallpaperDynamic`），为 `Settings` 添加上述 6 个字段（`Default::default()` 与 `#[serde(default)]` 行为严格一致），并在 `crates/kiln-core/src/lib.rs` 导出 `ThemeMode`。

- [ ] **Step 4: 运行 `kiln-core` 测试确认通过**

Run: `cargo test -p kiln-core`
Expected: PASS

- [ ] **Step 5: 在 `kiln-window` 声明模块并编写壁纸取色、材质、全屏避让与胶囊几何失败测试**

1. 在 `crates/kiln-window/Cargo.toml` 添加 `image = { version = "0.25", default-features = false, features = ["png", "jpeg", "bmp"] }` 与 `tempfile = "3"`（`[dev-dependencies]`），并补充所需 `windows` 特性（`Win32_Storage_FileSystem` 等）。
2. 为四个新建模块先写核心失败测试：
   - `wallpaper_theme::tests`：
     - `wcag_contrast_clamps_extreme_colors_in_light_and_dark_modes`：对纯白 `[255,255,255]`、纯黑 `[0,0,0]`、荧光红 `[255,0,0]`、高明黄 `[255,255,0]`、高饱和青 `[0,255,255]`、柔粉 `[255,182,193]` 全部调用 `compute_theme_tokens_from_rgb`，断言 `accent_light` 相对 `#fbf7f2` 对比度 `>= 4.5`、`accent_dark` 相对 `#181411` 对比度 `>= 4.5`、`accent_ink_light` 相对 `accent_light` `>= 4.5`、`accent_ink_dark` 相对 `accent_dark` `>= 4.5`、`border_tint_*` 相对背景 `>= 3.0`。
     - `sample_wallpaper_file_decodes_png_jpeg_bmp_and_rejects_oversized_or_corrupt`：使用 `image` 生成临时 PNG/JPEG/BMP 断言成功提取对应色相并满足对比度；对损坏字节返回 `Err`；对超过 `MAX_WALLPAPER_BYTES` 的文件拒绝读取；对纯灰图返回回退或 `None` 进而走安全回退。
     - `sample_wallpaper_file_rejects_reparse_or_directory`：传入目录或符号链接/Junction 断言拒绝读取。
   - `backdrop::tests`：
     - `win11_build_threshold_selects_native_backdrop_and_win10_falls_back`：断言 `22621` 与 `26100` 返回 `Win11Backdrop`，`19045` 与 `22000` 返回 `Win10Fallback`，且 `detect_windows_build() >= 18362`。
   - `fullscreen::tests`：
     - `fullscreen_occlusion_ignores_own_pid_and_desktop_shell_but_detects_external_fullscreen`：验证 5 种情形——自身进程全屏为 `false`、桌面壳层为 `false`、外部窗口小于屏幕为 `false`、外部窗口铺满显示器（±2px 容差内）为 `true`、外部进程 `notification_state_fullscreen == true` 为 `true`。
   - `pill_geometry::tests`：
     - `pill_rects_center_top_and_clamp_on_narrow_and_high_dpi_work_areas`：在 96/120/144/192 DPI、1920×1040 常规工作区、顶置任务栏工作区（`top = 48`）以及 600×420 极窄工作区上分别验证 `Collapsed`（280×44 dp，距工作区顶 8 dp）、`AutoHiddenEdge`（120×6 dp，贴工作区顶 0 dp）与 `Expanded`（580×460 dp 并严格钳制在工作区内留 8 dp 边距）。

- [ ] **Step 6: 运行 `kiln-window` 测试确认失败**

Run: `cargo test -p kiln-window`
Expected: FAIL（新模块函数尚未实现）

- [ ] **Step 7: 实现 `wallpaper_theme.rs`、`backdrop.rs`、`fullscreen.rs`、`pill_geometry.rs` 并导出**

- `wallpaper_theme.rs`：实现 WCAG 2.1 sRGB 相对亮度与 HSL 亮度二分搜索钳制、64×64 缩略采样与色相桶主色聚类、安全文件检查（`symlink_metadata` + Win32 `FILE_ATTRIBUTE_REPARSE_POINT` + `len <= MAX_WALLPAPER_BYTES`）、`SPI_GETDESKWALLPAPER` → `DwmGetColorizationColor` → `#B84A27` 暖陶三级安全回退。
- `backdrop.rs`：通过 `ntdll.dll` 动态获取 `RtlGetVersion` 读取真实 OS Build 号，封装 `DwmSetWindowAttribute`（`DWMWA_USE_IMMERSIVE_DARK_MODE = 20`、`DWMWA_WINDOW_CORNER_PREFERENCE = 33`、`DWMWA_SYSTEMBACKDROP_TYPE = 38`）。
- `fullscreen.rs`：实现纯函数 `is_fullscreen_occlusion` 与 Win32 `detect_fullscreen_occlusion`（检查 `SHQueryUserNotificationState` 命中 `QUNS_BUSY`/`QUNS_RUNNING_D3D_FULL_SCREEN`/`QUNS_PRESENTATION_MODE` 以及前台窗类非 `Progman`/`WorkerW` 且覆盖显示器整屏边界）。
- `pill_geometry.rs`：实现 `compute_pill_rect` 并按 `dpi / 96.0` 四舍五入换算物理像素，确保结果始终满足 `left >= work_area.left`、`right <= work_area.right`、`top >= work_area.top`、`bottom <= work_area.bottom`。
- 在 `crates/kiln-window/src/lib.rs` 声明并重导出全部新增公共类型与函数。

- [ ] **Step 8: 运行 `kiln-core` 与 `kiln-window` 全部测试确认通过**

Run: `cargo test -p kiln-core; cargo test -p kiln-window`
Expected: 全部 PASS 且 0 warnings

- [ ] **Step 9: 提交 Task 1**

```powershell
git add crates/kiln-core crates/kiln-window Cargo.lock
git commit -m "feat(m5): 新增 v0.2 设置字段与壁纸动态玻璃、材质、全屏避让及胶囊几何引擎"
```

---

### Task 2: `kiln-host` `HKCU` 开机自启、`appkilnd` 主题与胶囊摘要 RPC 及 NSIS 卸载清理

**Files:**
- Modify: `crates/kiln-host/Cargo.toml`
- Create: `crates/kiln-host/src/autostart.rs`
- Modify: `crates/kiln-host/src/lib.rs`
- Modify: `apps/appkilnd/src/jobs.rs`
- Modify: `apps/appkilnd/src/companion.rs`
- Modify: `apps/appkilnd/src/daemon.rs`
- Modify: `apps/appkilnd/src/main.rs`
- Modify: `apps/appkiln-studio/nsis/hooks.nsh`
- Create: `apps/appkilnd/tests/m5_pill_and_theme.rs`

**Interfaces:**
- Consumes: Task 1 的 `kiln_core::{Settings, ThemeMode}` 与 `kiln_window::{WallpaperThemeTokens, sample_system_wallpaper_theme, warm_clay_fallback_tokens}`
- Produces:
  - `kiln_host::AUTOSTART_RUN_SUBKEY` (`r"Software\Microsoft\Windows\CurrentVersion\Run"`), `AUTOSTART_VALUE_NAME` (`"AppKiln"`), `format_autostart_command(studio_exe: &Path) -> Result<String, HostError>`, `set_autostart_in_subkey(...)`, `get_autostart_in_subkey(...)`, `set_user_autostart(enabled: bool, studio_exe: &Path) -> Result<bool, HostError>`, `is_user_autostart_enabled() -> Result<bool, HostError>`
  - `appkilnd` 新增 JSON-RPC 方法：
    - `"get_theme_tokens"` → `{ "mode": ThemeMode, "tokens": WallpaperThemeTokens }`
    - `"refresh_wallpaper_theme"` → `{ "mode": ThemeMode, "tokens": WallpaperThemeTokens }`
    - `"get_pill_summary"` → `{ "kiln_root": Option<String>, "apps": Vec<PillAppEntry>, "active_jobs": Vec<OnboardingJobSnapshot>, "pending_approvals": Vec<PillPendingApproval>, "running_count": usize, "pending_approval_count": usize, "theme_mode": ThemeMode, "pill_enabled": bool, "pill_auto_hide": bool }`
    - `"set_autostart"`（参数 `{ "enabled": bool, "studio_exe"?: string }`）→ 更新后的 `Settings` JSON
  - `apps/appkiln-studio/nsis/hooks.nsh` `NSIS_HOOK_PREUNINSTALL` 清理 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AppKiln`

- [ ] **Step 1: 编写 `kiln-host::autostart` 失败测试**

在 `crates/kiln-host/src/autostart.rs` 添加测试：
- `format_autostart_command_quotes_spaces_and_appends_minimized_flag`：断言带空格路径生成 `"C:\Program Files\AppKiln\appkiln-studio.exe" --minimized-to-pill`，拒绝含 `\0` 或换行符的路径。
- `hkcu_autostart_roundtrip_on_isolated_test_subkey`：在 `Software\AppKilnTest\Autostart_<uuid>` 写入、查询为 `true`、再禁用删除、查询为 `false`，并在 Drop 中清理测试子键（零污染真实 Run 键）。

- [ ] **Step 2: 运行 `kiln-host` 测试确认失败**

Run: `cargo test -p kiln-host autostart`
Expected: FAIL

- [ ] **Step 3: 实现 `crates/kiln-host/src/autostart.rs` 并导出**

在 `crates/kiln-host/Cargo.toml` 启用 `Win32_System_Registry`，用 `RegCreateKeyExW` / `RegSetValueExW` / `RegDeleteValueW` / `RegQueryValueExW` / `RegCloseKey` 实现纯当前用户 `HKEY_CURRENT_USER` 读写，并从 `crates/kiln-host/src/lib.rs` 导出。

- [ ] **Step 4: 运行 `kiln-host` 测试确认通过**

Run: `cargo test -p kiln-host`
Expected: PASS

- [ ] **Step 5: 编写 `appkilnd` M5 RPC 集成失败测试**

新建 `apps/appkilnd/tests/m5_pill_and_theme.rs`，覆盖：
1. `theme_tokens_respect_theme_mode_and_refresh_rpc`：启动测试守护进程，调用 `get_theme_tokens` 与 `refresh_wallpaper_theme` 验证字段完整；切换 `update_settings({ "themeMode": "warm_clay" })` 后断言返回 `mode == "warm_clay"` 与 `source == "warm_clay_fallback"`。
2. `pill_summary_aggregates_apps_icons_active_jobs_and_pending_approvals`：创建带 `.kiln/icon.png`（合法小 PNG）与超大/缺失图标的两个沙盒应用、注册运行状态与测试用活跃引导任务/审批，调用 `get_pill_summary` 断言 `apps`（含 `icon_data_url` 且自动跳过越界/过大图标）、`running_count`、`active_jobs`、`pending_approvals` 与 `pending_approval_count` 准确聚合。
3. `set_autostart_persists_settings_and_writes_isolated_hkcu_subkey`：通过 `DaemonConfig.autostart_subkey_override`（测试专用注入点）验证 `set_autostart(true)` 同步写入测试注册表键与 `settings.json`，`set_autostart(false)` 删除键值并更新 `settings.json`。
4. `legacy_v01_settings_file_loads_with_v02_defaults_on_daemon_start`：预写入仅含 v0.1 字段且带 UTF-8 BOM 的 `settings.json`，启动守护进程调用 `get_settings` 断言 6 个 v0.2 字段全部正确落默认值。

- [ ] **Step 6: 运行 `m5_pill_and_theme` 测试确认失败**

Run: `cargo test -p appkilnd --test m5_pill_and_theme`
Expected: FAIL（新增 RPC 方法与测试辅助尚不存在）

- [ ] **Step 7: 实现 `appkilnd` 聚合辅助、4 个 M5 RPC 与 `hooks.nsh` 清理**

1. `apps/appkilnd/src/jobs.rs`：新增 `OnboardingJobManager::list_active_jobs(&self) -> Vec<OnboardingJobSnapshot>`（返回所有 `!entry.finished` 的快照并按 `job_id` 排序）。
2. `apps/appkilnd/src/companion.rs`：新增 `CompanionPendingApproval { pub app_id: String, pub approval: ApprovalRequest }` 及 `CompanionSessionManager::list_pending_approvals(&self) -> Vec<CompanionPendingApproval>`。
3. `apps/appkilnd/src/daemon.rs`（及 `main.rs` 的 `DaemonConfig` 默认字段）：
   - `DaemonConfig` 新增 `pub autostart_subkey_override: Option<String>`（默认 `None`，指向 `AUTOSTART_RUN_SUBKEY`）；
   - `DaemonHandler` 新增 `theme_tokens: Arc<StdMutex<Option<WallpaperThemeTokens>>>`，首次请求或 `refresh_wallpaper_theme` 时在 `tokio::task::spawn_blocking` 中采样并缓存；
   - 实现 `"get_theme_tokens"`、`"refresh_wallpaper_theme"`、`"get_pill_summary"`（读取 `<sandbox>/.kiln/icon.png` 或 `icon.ico` 时严格检查非重解析点、路径在沙盒内且 `<= 256 KiB` 后转 `data:image/...;base64,...`）、`"set_autostart"`（在 `spawn_blocking` 执行注册表操作，失败时不错误持久化 `autostart_enabled`；`set_autostart` 为开关开机自启的唯一权威 RPC，`update_settings` 保留现有 `autostart_enabled` 防止设置文件与注册表脱节）；
   - `apps/appkiln-studio/nsis/hooks.nsh` 在 `NSIS_HOOK_PREUNINSTALL` 中追加：
     ```nsis
     DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "AppKiln"
     ```

- [ ] **Step 8: 运行 `appkilnd` 全量测试确认通过**

Run: `cargo test -p appkilnd`
Expected: PASS（含 `m5_pill_and_theme` 与既有 M0–M4 全部测试）

- [ ] **Step 9: 提交 Task 2**

```powershell
git add crates/kiln-host apps/appkilnd apps/appkiln-studio/nsis/hooks.nsh
git commit -m "feat(m5): 新增 HKCU 开机自启、守护进程主题与胶囊摘要 RPC 及 NSIS 卸载清理"
```

---

### Task 3: `appkiln-studio` 同窗变形灵动胶囊（`/pill`）、全局热键、全屏避让、系统托盘与双态生命周期

**Files:**
- Modify: `apps/appkiln-studio/Cargo.toml`
- Modify: `apps/appkiln-studio/tauri.conf.json`
- Modify: `apps/appkiln-studio/capabilities/default.json`
- Create: `apps/appkiln-studio/src/pill.rs`
- Create: `apps/appkiln-studio/src/tray.rs`
- Modify: `apps/appkiln-studio/src/companion.rs`
- Modify: `apps/appkiln-studio/src/commands.rs`
- Modify: `apps/appkiln-studio/src/main.rs`

**Interfaces:**
- Consumes: Task 1 的 `kiln_window::{compute_pill_rect, PillVisualState, apply_window_backdrop, BackdropKind, WindowCornerStyle, detect_fullscreen_occlusion, WindowsBackdropSupport}` 与 Task 2 的 `appkilnd` 4 个新 RPC
- Produces:
  - `appkiln-studio` CLI 参数支持 `--minimized-to-pill`（开机静默启动仅拉起灵动胶囊与托盘，不弹 `main` 工作台；若尚未配置 `KilnRoot` 则仍打开 `main` 引导向导）
  - 单实例保护：重复启动 `appkiln-studio.exe`（非 `--minimized-to-pill`）自动唤醒已有实例的 `main` 窗口并立即退出，绝不产生重复胶囊或重复托盘图标
  - 新增 Tauri Commands：
    - `get_theme_tokens() -> ThemeTokensResponse`
    - `refresh_wallpaper_theme() -> ThemeTokensResponse`
    - `get_pill_summary() -> Value`
    - `get_pill_state() -> PillStateSnapshot`
    - `set_pill_expanded(expanded: bool) -> PillStateSnapshot`
    - `set_pill_hover_reveal(revealed: bool) -> PillStateSnapshot`
    - `show_studio_window(action: Option<String>) -> ()`
    - `hide_pill_window() -> PillStateSnapshot`
    - `set_autostart(enabled: bool) -> Settings`
    - `quit_app() -> ()`
  - 新增 Tauri 事件广播：`"kiln://pill-state"`、`"kiln://theme-updated"`、`"kiln://settings-updated"`、`"kiln://studio-action"`

- [ ] **Step 1: 编写热键解析、双态驻留决策与胶囊状态机失败测试**

在 `apps/appkiln-studio/src/pill.rs` 与 `src/tray.rs` 建立核心纯逻辑单元测试：
- `pill::tests::parse_hotkey_accepts_valid_combos_and_rejects_unmodified_or_invalid`：断言 `"Alt+Shift+K"`、`"Ctrl+Shift+K"`、`"Alt+Space"`、`"Ctrl+Alt+F9"` 正确解析为 Win32 `MOD_*` + `VK_*`；断言空串、单字母 `"K"`、重复修饰键或未知键名返回 `Err`。
- `pill::tests::pill_state_transitions_handle_expand_autohide_and_fullscreen`：验证 `Collapsed → Expanded → Collapsed`、`auto_hide == true` 时进入 `AutoHiddenEdge`、鼠标悬停后 `edge_collapsed == false`、全屏遮挡期间 `fullscreen_hidden == true` 且退出全屏后恢复原状（且不自动切入 Expanded）。
- `tray::tests::close_policy_destroys_main_when_resident_and_exits_when_disabled`：覆盖 4 种关闭 `main` 窗口的策略矩阵：
  1. `explicit_quit == true` → 允许退出；
  2. `pill_enabled == true` 且已配置 `kiln_root` → 销毁 `main` WebView 并阻止进程退出（保持胶囊与托盘）；
  3. `pill_enabled == false && tray_keep_alive == true` → 销毁 `main` WebView 保持纯托盘；
  4. `pill_enabled == false && tray_keep_alive == false` → 正常退出进程（恢复 v0.1 闲时全退）。

- [ ] **Step 2: 运行 `appkiln-studio` 单元测试确认失败**

Run: `cargo test -p appkiln-studio`
Expected: FAIL（`pill` / `tray` 模块尚不存在）

- [ ] **Step 3: 配置 Tauri v2 特性、窗口可见性与权限能力**

1. `apps/appkiln-studio/Cargo.toml`：将 `tauri` 更新为 `tauri = { version = "2", features = ["tray-icon", "image-png"] }`，并在 `windows` 依赖补充所需特性（`Win32_UI_Input_KeyboardAndMouse`, `Win32_UI_Accessibility`, `Win32_Graphics_Dwm`, `Win32_Graphics_Gdi`, `Win32_UI_Shell`）。
2. `apps/appkiln-studio/tauri.conf.json`：为 `main` 窗口设置 `"visible": false`（避免 `--minimized-to-pill` 启动时闪现大窗再隐藏）。
3. `apps/appkiln-studio/capabilities/default.json`：将 `"windows"` 扩展为 `["main", "companion", "pill"]`，补充 `"core:event:default"`、`"core:window:allow-show"`、`"core:window:allow-hide"`、`"core:window:allow-set-focus"`。

- [ ] **Step 4: 实现 `pill.rs`、`tray.rs`、`commands.rs` 与 `main.rs` 生命周期整合**

1. `apps/appkiln-studio/src/pill.rs`：
   - 定义 `PillStateSnapshot`、`PillWindowController`（含 `parse_hotkey`、`ensure_pill_window`、`destroy_pill_window`、`sync_from_settings`、`set_expanded`、`set_hover_reveal`、`handle_focus_lost`、`handle_fullscreen_change`）。
   - 创建 `pill` 窗口：`WebviewWindowBuilder::new(app, "pill", WebviewUrl::App("pill".into()))`（透明 `transparent(true)`、`decorations(false)`、`shadow(false)`、`always_on_top(true)`、`skip_taskbar(true)`、`resizable(false)`、`visible(false)`），创建后立即设置 Win32 `WS_EX_TOOLWINDOW`、调用 `apply_window_backdrop(hwnd, BackdropKind::Acrylic, WindowCornerStyle::Round, ...)` 并定位到 `compute_pill_rect(...)` 后 `SW_SHOWNOACTIVATE`。
   - 专用 Win32 消息隐藏窗口线程（`HWND_MESSAGE`）：
     - 窗口类名按当前用户 SID / `pipe_name` 哈希生成，用于单实例检测（若启动时已存在同名消息窗：非 `--minimized-to-pill` 发送自定义 `WM_APP_SHOW_STUDIO` 消息唤醒旧实例，然后新进程直接 `exit(0)`）；
     - 注册/动态重注册 `RegisterHotKey`（失败不 panic，记录 `hotkey_registered: false`）；
     - 响应 `WM_HOTKEY` 切换胶囊展开/收起；
     - 响应 `WM_SETTINGCHANGE`（`SPI_SETDESKWALLPAPER`）与 `WM_DWMCOLORIZATIONCOLORCHANGED` 防抖触发 `refresh_wallpaper_theme` 并向全部窗口广播 `kiln://theme-updated`；
     - 挂接 `SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, ...)`（配合 `pill_enabled` 期间的轻量兜底定时器）检测 `detect_fullscreen_occlusion(std::process::id())`，命中全屏即 `ShowWindow(hwnd, SW_HIDE)`，退出全屏恢复 `SW_SHOWNOACTIVATE`。
   - `WindowEvent::Focused(false)` 对 `pill` 窗口带 120ms 防抖保护后平滑折叠回收起态（避免刚按热键或点击内部元素时误折叠）。
2. `apps/appkiln-studio/src/tray.rs`：
   - 构建 Tauri v2 `TrayIconBuilder`（使用 `icons/32x32.png`），支持中英双语菜单项刷新（`toggle_pill`、`open_studio`、`quit_app`）；
   - 实现 `show_or_create_studio_window(app, action)`：若 `main` 存在则取消最小化并聚焦，若已被销毁则按原尺寸重建 `main` 窗口并施加 Win11 Mica 材质；若有 `action` 则向 `main` 发送 `kiln://studio-action`；
   - 实现 `AppLifecycleController`（管理 `explicit_quit: AtomicBool` 与 `should_keep_resident` 判定）。
3. `apps/appkiln-studio/src/companion.rs`、`commands.rs` 与 `main.rs`：
   - `companion.rs` 创建 `companion` 窗口后同步调用 `apply_window_backdrop(hwnd, BackdropKind::Acrylic, WindowCornerStyle::Round, ...)`，使伴生窗与灵动胶囊保持统一的 Win11 原生 Acrylic 圆角玻璃质感；
   - `commands.rs` 与 `main.rs` 注册全部新增 Tauri Commands；
   - `save_settings` 与 `configure_kiln_root` 成功后自动同步 `PillWindowController`、托盘菜单语言、窗口材质与广播 `kiln://theme-updated` / `kiln://settings-updated`；
   - `on_window_event` 拦截 `main` 的 `WindowEvent::CloseRequested`：驻留态下 `api.prevent_close()` + `window.destroy()` 彻底释放 `main` WebView 内存；
   - `app.run` 监听 `RunEvent::ExitRequested`：当 `!explicit_quit && should_keep_resident` 时 `api.prevent_exit()`；当 `RunEvent::Exit` 时按顺序关闭 `PillWindowController` 消息线程、关闭 `CompanionWindowController`、调用 `unregister_client_best_effort`。

- [ ] **Step 5: 编译并运行 `appkiln-studio` 与全 Rust workspace 测试**

Run: `cargo test -p appkiln-studio; cargo check --workspace`
Expected: 全部 PASS 且 0 warnings

- [ ] **Step 6: 提交 Task 3**

```powershell
git add apps/appkiln-studio Cargo.lock
git commit -m "feat(m5): 实现 Studio 同窗变形灵动胶囊、全局热键、全屏避让与系统托盘轻驻"
```

---

### Task 4: 前端动态玻璃主题注入、`/pill` 灵动胶囊与展开玻璃岛 UI、Studio M5 设置与双语 i18n

**Files:**
- Create: `apps/web-ui/src/lib/theme.ts`
- Modify: `apps/web-ui/src/lib/kilnApi.ts`
- Modify: `apps/web-ui/src/index.css`
- Create: `apps/web-ui/src/pages/PillView.tsx`
- Modify: `apps/web-ui/src/App.tsx`
- Modify: `apps/web-ui/src/pages/StudioDashboard.tsx`
- Modify: `apps/web-ui/src/i18n/locales/zh-CN.json`
- Modify: `apps/web-ui/src/i18n/locales/en.json`
- Create: `apps/web-ui/src/__tests__/m5_pill_and_theme.test.ts`

**Interfaces:**
- Consumes: Task 3 全部新增 Tauri Commands 与 `kiln://pill-state`、`kiln://theme-updated`、`kiln://settings-updated`、`kiln://studio-action` 事件
- Produces:
  - `apps/web-ui/src/lib/theme.ts`：`ThemeMode`, `ThemeTokenSource`, `WallpaperThemeTokens`, `ThemeTokensResponse`, `applyThemeToDocument(response: ThemeTokensResponse, isDark: boolean)`, `classifyOmniInput(raw: string): OmniInputClassification`, `validatePillHotkeyInput(raw: string): PillHotkeyValidationError`
  - `apps/web-ui/src/pages/PillView.tsx`：`/pill` 透明路由页面（吸顶细光条态、收起胶囊态、展开玻璃岛态）
  - `StudioDashboard.tsx` 新增「可塑桌面与视觉外观」设置区块与 `kiln://studio-action` 响应

- [ ] **Step 1: 编写前端 M5 单元测试（先失败）**

新建 `apps/web-ui/src/__tests__/m5_pill_and_theme.test.ts`，覆盖：
1. `classifyOmniInput`：
   - 空字符串 / 纯空格 → `{ kind: "empty" }`；
   - `https://github.com/owner/repo` → `{ kind: "git_url", error: null }`；
   - `--upload-pack=evil` 或含空白的 `https://github.com/a b` → 命中既有 `validateGitUrl` 错误拦截，返回非空 `error`；
   - `D:\projects\demo` → `{ kind: "local_path", error: null }`；
   - 普通关键词 `"notes"` / `"番茄"` → `{ kind: "search", value: ... }`。
2. `validatePillHotkeyInput`：接受 `"Alt+Shift+K"`、`"Ctrl+Shift+K"`、`"Alt+Space"`，拒绝无修饰键 `"K"`、空串与非法键名。
3. `applyThemeToDocument`：在模拟 CSS style target 上验证 `wallpaper_dynamic` 模式在浅色与深色模式下分别注入正确的 `--kiln-accent`、`--kiln-accent-ink`、`--kiln-glass-tint`、`--kiln-glass-border` 与 `data-kiln-theme="wallpaper_dynamic"`；切回 `warm_clay` 时恢复经典暖陶默认变量并设置 `data-kiln-theme="warm_clay"`。
4. 双语键完整性：确认 `zh-CN.json` 与 `en.json` 新增 `pill.*` 与 `dashboard.desktop.*` 键严格对齐且无空值。

- [ ] **Step 2: 运行 Vitest 确认新测试失败**

Run: `pnpm --dir apps/web-ui test`
Expected: FAIL（`theme.ts` 与新 i18n 键尚不存在）

- [ ] **Step 3: 实现 `theme.ts`、`kilnApi.ts` 与 `index.css` 动态玻璃样式**

1. `apps/web-ui/src/lib/theme.ts`：实现上述导出类型与纯函数，提供 `subscribeDesktopTheme()` 封装（拉取 `getThemeTokens`、监听 `prefers-color-scheme` 变更及 Tauri `listen("kiln://theme-updated")`）。
2. `apps/web-ui/src/lib/kilnApi.ts`：扩展 `Settings` 接口 6 个字段并添加全部 M5 Tauri invoke 封装函数与 `PillSummary` / `PillStateSnapshot` 类型。
3. `apps/web-ui/src/index.css`：定义 `--kiln-glass-tint`、`--kiln-glass-border` 默认值、透明窗口根样式（`html.kiln-pill-window, body.kiln-pill-window { background: transparent !important; overflow: hidden; }`）、`.kiln-glass-pill`、`.kiln-glass-island`、`.kiln-edge-bar`、呼吸与审批脉冲动画以及完整的 `@media (prefers-reduced-motion: reduce)` 退化规则。

- [ ] **Step 4: 实现 `PillView.tsx`、更新 `App.tsx` / `StudioDashboard.tsx` 与双语 i18n**

1. `apps/web-ui/src/pages/PillView.tsx`：
   - 挂载时为 `documentElement`/`body` 加上 `kiln-pill-window` 类并在卸载时清理；
   - 订阅 `kiln://pill-state`、`kiln://theme-updated` 与定时/聚焦刷新 `getPillSummary()`；
   - **吸顶细光条态（`edge_collapsed`）**：顶部居中 `120 × 6 px` 柔光半透明细条，`onMouseEnter` 调用 `setPillHoverReveal(true)`；
   - **收起胶囊态（`!expanded`）**：顶部居中磨砂胶囊，含状态呼吸点、`AppKiln` 标、运行中应用数徽标、琥珀色待审批脉冲点（点击直达审批区）与快捷键提示；
   - **展开玻璃岛态（`expanded`）**：
     - Omni 输入条（实时过滤应用网格；粘贴 GitHub 链接或本地路径回车走 `classifyOmniInput` 严格校验后直接触发 `importSource`，非法输入内联红色错误提示）；
     - 活跃导入进度与黄灯审批条（支持直接在岛内批准/拒绝 `onboarding` 与 `companion` 两类审批）；
     - 已装应用秒启网格（图标/陶标、运行绿点、点击启动/聚焦，运行中应用提供快捷「停止」「AI 改造」按钮）；
     - 底部快捷栏：「精选配方」（`showStudioWindow("open-recipes")`）、「新建/导入」（`showStudioWindow("open-import")`）、「打开完整工作台」（`showStudioWindow(null)`）、「收起」（`setPillExpanded(false)`）；
     - 按 `Esc` 键在无输入框合成态时平滑折叠回胶囊。
2. `apps/web-ui/src/App.tsx`：
   - `AppRoute` 扩展为 `"/studio" | "/companion" | "/pill"`；当 `route === "/pill"` 时直接渲染 `<PillView />`（不含 Studio 顶部栏）；
   - 全局接入 `subscribeDesktopTheme()`，确保 Studio、Companion 与 Pill 三路由同步响应壁纸取色与主题切换。
3. `apps/web-ui/src/pages/StudioDashboard.tsx`：
   - 在设置折叠区内新增「可塑桌面与视觉外观（Desktop & Appearance）」区块：
     - 主题模式切换（壁纸动态玻璃 vs 经典暖陶）+「重新采样壁纸」按钮 + 当前取色来源徽标与色块预览；
     - 开关：启用软陶灵动胶囊（`pillEnabled`）、顶边自动吸顶收缩（`pillAutoHide`，仅开启胶囊时可用）、开机静默启动到灵动胶囊（`autostartEnabled` -> `setAutostart`）、伴生空间不足时自动双窗并排（`autoTileCompanion`）；
     - 全局快捷键预设选择器（`Alt+Shift+K` / `Ctrl+Shift+K` / `Alt+Space`）+ 若 `hotkey_registered === false` 展示友好冲突警告；
   - 监听 `kiln://studio-action` 打开对应弹窗（精选配方 / 导入 / 展开设置区）并监听 `kiln://settings-updated` 同步最新设置。
4. `apps/web-ui/src/i18n/locales/{zh-CN,en}.json`：补齐全部中英双语文案并保证严格键对齐。

- [ ] **Step 5: 运行前端测试、类型检查与生产构建**

Run: `pnpm --dir apps/web-ui test; pnpm --dir apps/web-ui build`
Expected: 全部测试 PASS（含 `i18n_and_validation.test.ts` 与 `m5_pill_and_theme.test.ts`），`tsc --noEmit` 与 `vite build` 0 errors

- [ ] **Step 6: 运行全仓验证确认端到端绿灯**

Run: `cargo test --workspace`
Expected: 全部 Rust 测试 PASS 且 0 warnings

- [ ] **Step 7: 提交 Task 4**

```powershell
git add apps/web-ui
git commit -m "feat(m5): 新增动态玻璃主题、灵动胶囊与展开玻璃岛界面及双语设置面板"
```
