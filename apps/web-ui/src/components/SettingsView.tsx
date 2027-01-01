import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { CSSProperties, FormEvent, KeyboardEvent as ReactKeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { AiProviderForm } from "./AiProviderForm";
import { DiskSaverPanel } from "./DiskSaverPanel";
import {
  ActivityIcon,
  AlertIcon,
  CheckIcon,
  ClockIcon,
  CloseIcon,
  CopyIcon,
  CpuIcon,
  DownloadIcon,
  FolderIcon,
  GlobeIcon,
  LaunchIcon,
  PaletteIcon,
  RefreshIcon,
  SlidersIcon,
  SparkIcon,
} from "./Icons";
import type { SupportedLocale } from "../i18n";
import { hasConfiguredAiKey } from "../lib/homeView";
import type { SettingsSection } from "../lib/homeView";
import {
  ensureRuntime,
  extractErrorMessage,
  getThemeTokens,
  launchM0DemoWindow,
  pickFolder,
  refreshWallpaperTheme,
  saveSettings,
  setAutostart,
} from "../lib/kilnApi";
import type {
  DaemonStatus,
  LaunchDemoResult,
  MirrorPreset,
  PillStateSnapshot,
  RuntimeKind,
  RuntimeStatus,
  Settings,
  StorageBreakdown,
  ThemeMode,
  ThemeTokensResponse,
} from "../lib/kilnApi";
import {
  DEFAULT_BORDER_WIDTH_PX,
  DEFAULT_PILL_HOTKEY,
  MAX_BORDER_WIDTH_PX,
  MIN_BORDER_WIDTH_PX,
  clampBorderWidthPx,
  formatHotkeyFromKeyboardEvent,
  normalizePillHotkeyInput,
  parseBorderWidthInput,
  validatePillHotkeyInput,
} from "../lib/theme";

export interface SettingsViewProps {
  activeSection: SettingsSection;
  onSelectSection: (section: SettingsSection) => void;
  status: DaemonStatus;
  settings: Settings;
  runtimes: RuntimeStatus[];
  storageUsage: StorageBreakdown | null;
  storageLoading: boolean;
  storageError: string | null;
  themePreview: ThemeTokensResponse | null;
  pillState: PillStateSnapshot | null;
  configuredSecretKeys: readonly string[];
  currentLocale: SupportedLocale;
  onLanguageSwitch: (nextLang: SupportedLocale) => Promise<void>;
  onSettingsChange: (next: Settings) => void;
  onSecretKeysChange: (keys: string[]) => void;
  onThemePreviewChange: (next: ThemeTokensResponse) => void;
  onRefreshAll: () => void;
  onRefreshStorage: () => void;
}

const NAV_ITEMS = [
  { id: "general", Icon: SlidersIcon },
  { id: "ai", Icon: SparkIcon },
  { id: "appearance", Icon: PaletteIcon },
  { id: "runtimes", Icon: CpuIcon },
  { id: "advanced", Icon: ActivityIcon },
] as const;

const SWITCH_ATTRS = { switch: "" } as Record<string, string>;

export function SettingsView({
  activeSection,
  onSelectSection,
  status,
  settings,
  runtimes,
  storageUsage,
  storageLoading,
  storageError,
  themePreview,
  pillState,
  configuredSecretKeys,
  currentLocale,
  onLanguageSwitch,
  onSettingsChange,
  onSecretKeysChange,
  onThemePreviewChange,
  onRefreshAll,
  onRefreshStorage,
}: SettingsViewProps) {
  const { t } = useTranslation();
  const mountedRef = useRef(true);
  const contentScrollRef = useRef<HTMLDivElement | null>(null);
  const copyTimerRef = useRef<number | null>(null);
  const borderSaveTimerRef = useRef<number | null>(null);
  const borderPendingWidthRef = useRef<number | null>(null);
  const hotkeyInputRef = useRef<HTMLInputElement | null>(null);

  const hotkeyInputId = useId();
  const hotkeyHintId = useId();
  const hotkeyErrorId = useId();
  const borderSliderId = useId();
  const borderInputId = useId();

  const [actionError, setActionError] = useState<string | null>(null);
  const [savingPrefs, setSavingPrefs] = useState(false);
  const [switchingLang, setSwitchingLang] = useState(false);
  const [downloadDirDraft, setDownloadDirDraft] = useState(settings.downloadDir ?? "");
  const [recordingHotkey, setRecordingHotkey] = useState(false);
  const [heldModifiers, setHeldModifiers] = useState<string[]>([]);
  const [editingHotkeyText, setEditingHotkeyText] = useState(false);
  const [hotkeyTextDraft, setHotkeyTextDraft] = useState(settings.pillHotkey);
  const [hotkeyError, setHotkeyError] = useState<string | null>(null);
  const [borderWidthDraft, setBorderWidthDraft] = useState(() =>
    clampBorderWidthPx(settings.borderWidthPx),
  );
  const [borderWidthText, setBorderWidthText] = useState(() =>
    String(clampBorderWidthPx(settings.borderWidthPx)),
  );
  const [refreshingWallpaper, setRefreshingWallpaper] = useState(false);
  const [installingRuntime, setInstallingRuntime] = useState<RuntimeKind | null>(null);
  const [launchingDemo, setLaunchingDemo] = useState(false);
  const [launchDemoResult, setLaunchDemoResult] = useState<LaunchDemoResult | null>(null);
  const [copiedField, setCopiedField] = useState<"root" | "pac" | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      if (borderSaveTimerRef.current !== null) {
        window.clearTimeout(borderSaveTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    setDownloadDirDraft(settings.downloadDir ?? "");
  }, [settings.downloadDir]);

  useEffect(() => {
    const clamped = clampBorderWidthPx(settings.borderWidthPx);
    setBorderWidthDraft(clamped);
    setBorderWidthText(String(clamped));
  }, [settings.borderWidthPx]);

  useEffect(() => {
    if (!editingHotkeyText) {
      setHotkeyTextDraft(settings.pillHotkey);
    }
  }, [settings.pillHotkey, editingHotkeyText]);

  useEffect(() => {
    if (activeSection !== "appearance") {
      setRecordingHotkey(false);
      setHeldModifiers([]);
      setEditingHotkeyText(false);
      setHotkeyError(null);
    }
  }, [activeSection]);

  useEffect(() => {
    if (editingHotkeyText) {
      hotkeyInputRef.current?.focus();
      hotkeyInputRef.current?.select();
    }
  }, [editingHotkeyText]);

  useEffect(() => {
    if (contentScrollRef.current) {
      contentScrollRef.current.scrollTop = 0;
    }
  }, [activeSection]);

  const aiKeyConfigured = hasConfiguredAiKey(settings, configuredSecretKeys);

  const runPrefUpdate = useCallback(
    async (task: () => Promise<Settings>, after?: (next: Settings) => void) => {
      setActionError(null);
      setSavingPrefs(true);
      try {
        const next = await task();
        onSettingsChange(next);
        after?.(next);
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setSavingPrefs(false);
        }
      }
    },
    [onSettingsChange],
  );

  async function handleLanguageClick(nextLang: SupportedLocale) {
    if (switchingLang || nextLang === currentLocale) return;
    setActionError(null);
    setSwitchingLang(true);
    try {
      await onLanguageSwitch(nextLang);
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setSwitchingLang(false);
      }
    }
  }

  function handleSaveDownloadDir(rawDir: string | null) {
    const trimmed = rawDir?.trim() ?? "";
    void runPrefUpdate(
      () => saveSettings({ downloadDir: trimmed ? trimmed : null }),
      (next) => {
        if (mountedRef.current) {
          setDownloadDirDraft(next.downloadDir ?? "");
        }
      },
    );
  }

  async function handlePickDownloadDir() {
    setActionError(null);
    try {
      const picked = await pickFolder(
        downloadDirDraft.trim() || settings.downloadDir || undefined,
      );
      if (picked && mountedRef.current) {
        setDownloadDirDraft(picked);
        handleSaveDownloadDir(picked);
      }
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    }
  }

  function handleMirrorChange(preset: MirrorPreset) {
    void runPrefUpdate(() => saveSettings({ mirrorPreset: preset }));
  }

  function handleProxyToggle(checked: boolean) {
    void runPrefUpdate(() => saveSettings({ inheritSystemProxy: checked }));
  }

  async function handleThemeModeChange(mode: ThemeMode) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ themeMode: mode });
      onSettingsChange(next);
      const latestTokens = await getThemeTokens().catch(() => null);
      if (latestTokens && mountedRef.current) {
        onThemePreviewChange(latestTokens);
      }
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setSavingPrefs(false);
      }
    }
  }

  async function handleRefreshWallpaperTheme() {
    setActionError(null);
    setRefreshingWallpaper(true);
    try {
      const res = await refreshWallpaperTheme();
      if (mountedRef.current) {
        onThemePreviewChange(res);
      }
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setRefreshingWallpaper(false);
      }
    }
  }

  function handlePillEnabledToggle(checked: boolean) {
    void runPrefUpdate(() => saveSettings({ pillEnabled: checked }));
  }

  function handlePillAutoHideToggle(checked: boolean) {
    void runPrefUpdate(() => saveSettings({ pillAutoHide: checked }));
  }

  function handleAutostartToggle(checked: boolean) {
    void runPrefUpdate(() => setAutostart(checked));
  }

  function handleAutoTileToggle(checked: boolean) {
    void runPrefUpdate(() => saveSettings({ autoTileCompanion: checked }));
  }

  const commitPillHotkey = useCallback(
    (hotkey: string) => {
      const normalized = normalizePillHotkeyInput(hotkey);
      setHotkeyError(null);
      setRecordingHotkey(false);
      setHeldModifiers([]);
      setEditingHotkeyText(false);
      if (normalized === settings.pillHotkey) {
        return;
      }
      void runPrefUpdate(() => saveSettings({ pillHotkey: normalized }));
    },
    [runPrefUpdate, settings.pillHotkey],
  );

  useEffect(() => {
    if (!recordingHotkey) return;

    const readHeldModifiers = (event: KeyboardEvent) => {
      const mods: string[] = [];
      if (event.ctrlKey) mods.push("Ctrl");
      if (event.altKey) mods.push("Alt");
      if (event.shiftKey) mods.push("Shift");
      if (event.metaKey) mods.push("Win");
      return mods;
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing) return;
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation();

      const res = formatHotkeyFromKeyboardEvent({
        ctrlKey: event.ctrlKey,
        altKey: event.altKey,
        shiftKey: event.shiftKey,
        metaKey: event.metaKey,
        code: event.code,
        key: event.key,
      });

      if (res.kind === "cancel") {
        setRecordingHotkey(false);
        setHeldModifiers([]);
        setHotkeyError(null);
        return;
      }
      if (res.kind === "modifiers_only") {
        setHeldModifiers(res.modifiers);
        setHotkeyError(null);
        return;
      }
      if (res.kind === "missing_modifier") {
        setHeldModifiers([]);
        setHotkeyError(t("dashboard.desktop.hotkeyErrors.missing_modifier"));
        return;
      }
      if (res.kind === "unsupported_key") {
        setHeldModifiers(readHeldModifiers(event));
        setHotkeyError(t("dashboard.desktop.hotkeyErrors.unsupported_key"));
        return;
      }
      commitPillHotkey(res.hotkey);
    };

    const onKeyUp = (event: KeyboardEvent) => {
      setHeldModifiers(readHeldModifiers(event));
    };

    const onWindowBlur = () => {
      setRecordingHotkey(false);
      setHeldModifiers([]);
    };

    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("keyup", onKeyUp, true);
    window.addEventListener("blur", onWindowBlur);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("keyup", onKeyUp, true);
      window.removeEventListener("blur", onWindowBlur);
    };
  }, [recordingHotkey, commitPillHotkey, t]);

  function handleStartHotkeyRecord() {
    if (savingPrefs) return;
    setEditingHotkeyText(false);
    setHotkeyError(null);
    setHeldModifiers([]);
    setRecordingHotkey((prev) => !prev);
  }

  function handleStartHotkeyManualEdit() {
    if (savingPrefs) return;
    setRecordingHotkey(false);
    setHeldModifiers([]);
    setHotkeyError(null);
    setHotkeyTextDraft(settings.pillHotkey);
    setEditingHotkeyText(true);
  }

  function handleCancelHotkeyManualEdit() {
    setEditingHotkeyText(false);
    setHotkeyError(null);
    setHotkeyTextDraft(settings.pillHotkey);
  }

  function handleSubmitHotkeyManualEdit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const validationErr = validatePillHotkeyInput(hotkeyTextDraft);
    if (validationErr) {
      setHotkeyError(t(`dashboard.desktop.hotkeyErrors.${validationErr}`));
      hotkeyInputRef.current?.focus();
      return;
    }
    commitPillHotkey(hotkeyTextDraft);
  }

  function handleHotkeyManualKeyDown(event: ReactKeyboardEvent<HTMLInputElement>) {
    if (event.key === "Escape" && !event.nativeEvent.isComposing) {
      event.preventDefault();
      event.stopPropagation();
      handleCancelHotkeyManualEdit();
    }
  }

  function handleBorderVisibleToggle(checked: boolean) {
    void runPrefUpdate(() => saveSettings({ borderVisible: checked }));
  }

  const commitBorderWidth = useCallback(
    (nextWidth: number) => {
      if (borderSaveTimerRef.current !== null) {
        window.clearTimeout(borderSaveTimerRef.current);
        borderSaveTimerRef.current = null;
      }
      borderPendingWidthRef.current = null;
      const clamped = clampBorderWidthPx(nextWidth);
      setBorderWidthDraft(clamped);
      setBorderWidthText(String(clamped));
      if (clamped === clampBorderWidthPx(settings.borderWidthPx)) {
        return;
      }
      void runPrefUpdate(() => saveSettings({ borderWidthPx: clamped }));
    },
    [runPrefUpdate, settings.borderWidthPx],
  );

  function scheduleBorderWidthCommit(nextWidth: number) {
    const clamped = clampBorderWidthPx(nextWidth);
    setBorderWidthDraft(clamped);
    setBorderWidthText(String(clamped));
    borderPendingWidthRef.current = clamped;
    if (borderSaveTimerRef.current !== null) {
      window.clearTimeout(borderSaveTimerRef.current);
    }
    borderSaveTimerRef.current = window.setTimeout(() => {
      borderSaveTimerRef.current = null;
      const pending = borderPendingWidthRef.current;
      if (pending !== null) {
        commitBorderWidth(pending);
      }
    }, 160);
  }

  function flushPendingBorderWidth() {
    if (borderPendingWidthRef.current !== null) {
      commitBorderWidth(borderPendingWidthRef.current);
    }
  }

  function handleBorderTextChange(raw: string) {
    const cleaned = raw.replace(/[^\d]/g, "").slice(0, 2);
    setBorderWidthText(cleaned);
    const parsed = parseBorderWidthInput(cleaned);
    if (parsed !== null) {
      setBorderWidthDraft(parsed);
    }
  }

  function handleBorderTextCommit() {
    const parsed = parseBorderWidthInput(borderWidthText);
    if (parsed === null) {
      const current = clampBorderWidthPx(settings.borderWidthPx);
      setBorderWidthDraft(current);
      setBorderWidthText(String(current));
      return;
    }
    commitBorderWidth(parsed);
  }

  function handleBorderTextKeyDown(event: ReactKeyboardEvent<HTMLInputElement>) {
    if (event.nativeEvent.isComposing) return;
    if (event.key === "Enter") {
      event.preventDefault();
      handleBorderTextCommit();
      return;
    }
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      const current = clampBorderWidthPx(settings.borderWidthPx);
      setBorderWidthDraft(current);
      setBorderWidthText(String(current));
      event.currentTarget.blur();
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      commitBorderWidth(borderWidthDraft + 1);
      return;
    }
    if (event.key === "ArrowDown") {
      event.preventDefault();
      commitBorderWidth(borderWidthDraft - 1);
    }
  }

  async function handleInstallRuntime(kind: RuntimeKind) {
    setActionError(null);
    setInstallingRuntime(kind);
    try {
      await ensureRuntime(kind);
      onRefreshAll();
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setInstallingRuntime(null);
      }
    }
  }

  async function handleLaunchDemo() {
    setActionError(null);
    setLaunchingDemo(true);
    try {
      const result = await launchM0DemoWindow();
      if (mountedRef.current) {
        setLaunchDemoResult(result);
      }
      onRefreshAll();
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setLaunchingDemo(false);
      }
    }
  }

  async function handleCopy(value: string, field: "root" | "pac") {
    if (typeof navigator === "undefined" || !navigator.clipboard?.writeText) {
      return;
    }
    try {
      await navigator.clipboard.writeText(value);
      if (!mountedRef.current) return;
      setCopiedField(field);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        if (mountedRef.current) {
          setCopiedField((cur) => (cur === field ? null : cur));
        }
        copyTimerRef.current = null;
      }, 1600);
    } catch {
      // Clipboard may be unavailable outside secure contexts.
    }
  }

  const toggleBtnStyle = (active: boolean) =>
    active
      ? {
          backgroundColor: "var(--kiln-accent)",
          borderColor: "var(--kiln-accent)",
          color: "var(--kiln-accent-ink)",
        }
      : {
          backgroundColor: "var(--kiln-surface-muted)",
          borderColor: "var(--kiln-border)",
          color: "var(--kiln-ink)",
        };

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left Navigation Rail */}
      <aside
        className="kiln-scroll w-52 shrink-0 overflow-y-auto border-r p-3 sm:w-56"
        style={{
          borderColor: "var(--kiln-border)",
          backgroundColor: "color-mix(in oklab, var(--kiln-surface) 64%, var(--kiln-bg))",
        }}
      >
        <nav aria-label={t("settings.navAria")} className="space-y-1">
          {NAV_ITEMS.map(({ id, Icon }) => {
            const active = activeSection === id;
            const showAiWarningDot = id === "ai" && !aiKeyConfigured;
            return (
              <button
                key={id}
                type="button"
                aria-current={active ? "page" : undefined}
                onClick={() => onSelectSection(id)}
                className={`flex min-h-10 w-full items-center gap-2.5 rounded-xl border px-3 py-2 text-left text-sm transition ${
                  active
                    ? "font-semibold"
                    : "bg-transparent font-medium hover:bg-[var(--kiln-surface-muted)]"
                }`}
                style={
                  active
                    ? {
                        backgroundColor: "var(--kiln-accent-soft)",
                        borderColor: "color-mix(in oklab, var(--kiln-accent) 26%, transparent)",
                        color: "var(--kiln-accent)",
                      }
                    : {
                        borderColor: "transparent",
                        color: "var(--kiln-ink)",
                      }
                }
              >
                <Icon className="h-4 w-4 shrink-0" />
                <span className="truncate">{t(`settings.sections.${id}.label`)}</span>
                {showAiWarningDot && (
                  <span
                    role="img"
                    aria-label={t("settings.aiNotConfiguredAria")}
                    className="ms-auto h-2 w-2 shrink-0 rounded-full"
                    style={{
                      backgroundColor: "var(--kiln-amber)",
                      forcedColorAdjust: "none",
                    }}
                  />
                )}
              </button>
            );
          })}
        </nav>
      </aside>

      {/* Right Content Pane */}
      <div
        ref={contentScrollRef}
        className="kiln-scroll min-h-0 flex-1 overflow-y-auto px-6 py-6 sm:px-8"
      >
        <div
          className={`mx-auto space-y-5 ${
            activeSection === "ai" ? "max-w-4xl" : "max-w-3xl"
          }`}
        >
          <div className="space-y-1">
            <h1 className="text-xl font-bold tracking-tight sm:text-2xl">
              {t(`settings.sections.${activeSection}.title`)}
            </h1>
            <p className="text-sm leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
              {t(`settings.sections.${activeSection}.subtitle`)}
            </p>
          </div>

          {actionError && (
            <div
              role="alert"
              className="flex items-start justify-between gap-3 rounded-2xl border px-4 py-3 text-xs"
              style={{
                backgroundColor: "var(--kiln-danger-soft)",
                borderColor: "var(--kiln-danger)",
                color: "var(--kiln-danger)",
              }}
            >
              <div className="flex min-w-0 items-start gap-2">
                <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
                <span className="break-words">{actionError}</span>
              </div>
              <button
                type="button"
                aria-label={t("common.close")}
                onClick={() => setActionError(null)}
                className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-lg transition hover:bg-[var(--kiln-surface)]"
              >
                <CloseIcon className="h-3.5 w-3.5" />
              </button>
            </div>
          )}

          {/* Section 1: General */}
          {activeSection === "general" && (
            <div className="space-y-4">
              {/* Card 1: Language */}
              <section className="kiln-surface-elevated space-y-3 rounded-2xl p-5">
                <div className="flex flex-wrap items-center justify-between gap-4">
                  <div className="min-w-0">
                    <h2 className="text-sm font-semibold">{t("settings.language.title")}</h2>
                    <p
                      className="mt-0.5 text-xs leading-relaxed"
                      style={{ color: "var(--kiln-ink-muted)" }}
                    >
                      {t("settings.language.description")}
                    </p>
                  </div>
                  <div
                    role="group"
                    aria-label={t("nav.switchLanguage")}
                    className="flex items-center gap-1.5"
                  >
                    {(
                      [
                        { id: "zh-CN", labelKey: "nav.zhLabel" },
                        { id: "en", labelKey: "nav.enLabel" },
                      ] as const
                    ).map((opt) => {
                      const active = currentLocale === opt.id;
                      return (
                        <button
                          key={opt.id}
                          type="button"
                          disabled={switchingLang}
                          aria-pressed={active}
                          onClick={() => void handleLanguageClick(opt.id)}
                          className="min-h-9 rounded-lg border px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={toggleBtnStyle(active)}
                        >
                          {t(opt.labelKey)}
                        </button>
                      );
                    })}
                  </div>
                </div>
              </section>

              {/* Card 2: App Default Download Directory */}
              <section className="kiln-surface-elevated space-y-3 rounded-2xl p-5">
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div className="min-w-0">
                    <h2 className="text-sm font-semibold">{t("dashboard.downloads.title")}</h2>
                    <p
                      className="mt-0.5 text-xs leading-relaxed"
                      style={{ color: "var(--kiln-ink-muted)" }}
                    >
                      {t("dashboard.downloads.description")}
                    </p>
                  </div>
                  {settings.downloadDir && (
                    <button
                      type="button"
                      disabled={savingPrefs}
                      onClick={() => handleSaveDownloadDir(null)}
                      className="rounded-lg border px-2.5 py-1 text-xs font-medium transition disabled:opacity-60"
                      style={{
                        borderColor: "var(--kiln-border-strong)",
                        backgroundColor: "var(--kiln-surface-muted)",
                        color: "var(--kiln-ink-muted)",
                      }}
                    >
                      {t("dashboard.downloads.resetDefault")}
                    </button>
                  )}
                </div>

                <div className="flex flex-wrap items-center gap-2">
                  <input
                    type="text"
                    value={downloadDirDraft}
                    disabled={savingPrefs}
                    spellCheck={false}
                    placeholder={t("dashboard.downloads.placeholder")}
                    aria-label={t("dashboard.downloads.title")}
                    onChange={(e) => setDownloadDirDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        handleSaveDownloadDir(downloadDirDraft);
                      }
                    }}
                    className="kiln-input font-mono-tech min-w-[220px] flex-1 rounded-xl px-3 py-2 text-xs"
                  />
                  <button
                    type="button"
                    disabled={savingPrefs}
                    onClick={() => void handlePickDownloadDir()}
                    className="inline-flex min-h-9 items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition disabled:opacity-60"
                    style={{
                      borderColor: "var(--kiln-border-strong)",
                      backgroundColor: "var(--kiln-surface)",
                    }}
                  >
                    <FolderIcon className="h-3.5 w-3.5" />
                    <span>{t("dashboard.downloads.browse")}</span>
                  </button>
                  <button
                    type="button"
                    disabled={
                      savingPrefs ||
                      downloadDirDraft.trim() === (settings.downloadDir ?? "")
                    }
                    onClick={() => handleSaveDownloadDir(downloadDirDraft)}
                    className="min-h-9 rounded-xl px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-50"
                    style={{
                      backgroundColor: "var(--kiln-accent)",
                      color: "var(--kiln-accent-ink)",
                    }}
                  >
                    {t("dashboard.downloads.save")}
                  </button>
                </div>
              </section>

              {/* Card 3: Network & Mirror Acceleration */}
              <section className="kiln-surface-elevated space-y-4 rounded-2xl p-5">
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div>
                    <h2 className="text-sm font-semibold">{t("dashboard.prefs.title")}</h2>
                    <p className="mt-0.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                      {t("dashboard.prefs.idlePolicy")}:{" "}
                      <span className="font-mono-tech font-medium">
                        {settings.idleExitSecs}
                        {t("dashboard.secondsUnit")}
                      </span>
                    </p>
                  </div>
                </div>

                <div className="flex flex-wrap items-end justify-between gap-4">
                  <fieldset className="border-0 p-0">
                    <legend className="mb-1.5 text-xs font-medium" style={{ color: "var(--kiln-ink-muted)" }}>
                      {t("dashboard.prefs.mirrorLabel")}
                    </legend>
                    <div className="flex flex-wrap items-center gap-1.5">
                      {(["global", "china"] as const).map((preset) => {
                        const active = settings.mirrorPreset === preset;
                        return (
                          <button
                            key={preset}
                            type="button"
                            disabled={savingPrefs}
                            aria-pressed={active}
                            onClick={() => handleMirrorChange(preset)}
                            className="min-h-9 rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                            style={toggleBtnStyle(active)}
                          >
                            {t(`dashboard.prefs.${preset}`)}
                          </button>
                        );
                      })}
                      {settings.mirrorPreset === "custom" && (
                        <span
                          className="rounded-lg border px-3 py-1.5 text-xs font-semibold"
                          style={{
                            backgroundColor: "var(--kiln-accent-soft)",
                            borderColor: "var(--kiln-accent)",
                            color: "var(--kiln-accent)",
                          }}
                        >
                          {t("dashboard.prefs.custom")}
                        </span>
                      )}
                    </div>
                  </fieldset>

                  <label className="flex min-h-9 cursor-pointer items-center gap-2.5 text-xs font-medium">
                    <input
                      type="checkbox"
                      checked={settings.inheritSystemProxy}
                      disabled={savingPrefs}
                      onChange={(e) => handleProxyToggle(e.target.checked)}
                      className="kiln-switch"
                      {...SWITCH_ATTRS}
                    />
                    <span>{t("dashboard.prefs.proxyToggle")}</span>
                  </label>
                </div>
              </section>
            </div>
          )}

          {/* Section 2: AI Model */}
          {activeSection === "ai" && (
            <div className="kiln-surface-elevated rounded-2xl p-5 sm:p-6">
              <AiProviderForm
                settings={settings}
                configuredKeys={configuredSecretKeys}
                onSettingsChange={onSettingsChange}
                onConfiguredKeysChange={onSecretKeysChange}
              />
            </div>
          )}

          {/* Section 3: Appearance & Pill */}
          {activeSection === "appearance" && (
            <div className="space-y-4">
              {/* Card 1: Theme Mode & Wallpaper Sampling */}
              <section className="kiln-surface-elevated space-y-4 rounded-2xl p-5">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <h2 className="text-sm font-semibold">
                    {t("dashboard.desktop.themeModeLabel")}
                  </h2>
                  {pillState && (
                    <span className="kiln-soft-badge rounded-full px-2.5 py-0.5 text-[11px] font-semibold">
                      {pillState.backdrop_support === "win11_backdrop"
                        ? t("dashboard.desktop.backdropWin11")
                        : t("dashboard.desktop.backdropWin10")}
                    </span>
                  )}
                </div>

                <div className="flex flex-wrap items-center justify-between gap-3">
                  <fieldset className="flex flex-wrap items-center gap-1.5 border-0 p-0">
                    <legend className="visually-hidden">
                      {t("dashboard.desktop.themeModeLabel")}
                    </legend>
                    {(["wallpaper_dynamic", "warm_clay"] as const).map((mode) => {
                      const active = settings.themeMode === mode;
                      const label =
                        mode === "wallpaper_dynamic"
                          ? t("dashboard.desktop.themeDynamic")
                          : t("dashboard.desktop.themeWarmClay");
                      return (
                        <button
                          key={mode}
                          type="button"
                          disabled={savingPrefs}
                          aria-pressed={active}
                          onClick={() => void handleThemeModeChange(mode)}
                          className="min-h-9 rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={toggleBtnStyle(active)}
                        >
                          {label}
                        </button>
                      );
                    })}
                  </fieldset>

                  <button
                    type="button"
                    disabled={refreshingWallpaper}
                    onClick={() => void handleRefreshWallpaperTheme()}
                    className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                    style={{
                      borderColor: "var(--kiln-border-strong)",
                      backgroundColor: "var(--kiln-surface)",
                      color: "var(--kiln-ink)",
                    }}
                  >
                    <RefreshIcon
                      className={`h-3.5 w-3.5 ${refreshingWallpaper ? "motion-safe:animate-spin" : ""}`}
                    />
                    <span>
                      {refreshingWallpaper
                        ? t("dashboard.desktop.refreshingWallpaper")
                        : t("dashboard.desktop.refreshWallpaper")}
                    </span>
                  </button>
                </div>

                {themePreview && (
                  <div className="flex flex-wrap items-center gap-3 text-xs">
                    <div
                      className="flex items-center gap-1.5"
                      aria-label={t("dashboard.desktop.previewLabel")}
                    >
                      <span
                        aria-hidden="true"
                        className="h-5 w-5 rounded-full border"
                        style={{
                          backgroundColor: themePreview.tokens.accentLight,
                          borderColor: "var(--kiln-border-strong)",
                          forcedColorAdjust: "none",
                        }}
                      />
                      <span
                        aria-hidden="true"
                        className="h-5 w-5 rounded-full border"
                        style={{
                          backgroundColor: themePreview.tokens.accentDark,
                          borderColor: "var(--kiln-border-strong)",
                          forcedColorAdjust: "none",
                        }}
                      />
                      {themePreview.tokens.sampledRgb && (
                        <span
                          aria-hidden="true"
                          className="h-5 w-5 rounded-full border"
                          style={{
                            backgroundColor: `rgb(${themePreview.tokens.sampledRgb.join(", ")})`,
                            borderColor: "var(--kiln-border-strong)",
                            forcedColorAdjust: "none",
                          }}
                        />
                      )}
                    </div>
                    <span className="kiln-soft-badge rounded-full px-2.5 py-0.5 text-[11px] font-semibold">
                      {t(`dashboard.desktop.sources.${themePreview.tokens.source}`)}
                    </span>
                    {settings.themeMode === "warm_clay" && (
                      <span className="text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
                        {t("dashboard.desktop.previewWarmClayNote")}
                      </span>
                    )}
                  </div>
                )}
              </section>

              {/* Card 2: Kiln Pill & Desktop Behaviors */}
              <section className="kiln-surface-elevated space-y-4 rounded-2xl p-5">
                <div>
                  <h2 className="text-sm font-semibold">{t("dashboard.desktop.title")}</h2>
                  <p className="mt-0.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("dashboard.desktop.description")}
                  </p>
                </div>

                <div className="grid gap-3 md:grid-cols-2">
                  <label
                    className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3.5"
                    style={{ borderColor: "var(--kiln-border)", backgroundColor: "var(--kiln-bg)" }}
                  >
                    <span className="min-w-0">
                      <span className="block text-xs font-semibold">
                        {t("dashboard.desktop.pillEnabledLabel")}
                      </span>
                      <span
                        className="mt-0.5 block text-[11px]"
                        style={{ color: "var(--kiln-ink-muted)" }}
                      >
                        {t("dashboard.desktop.pillEnabledHint")}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      checked={settings.pillEnabled}
                      disabled={savingPrefs}
                      onChange={(e) => handlePillEnabledToggle(e.target.checked)}
                      className="kiln-switch mt-0.5"
                      {...SWITCH_ATTRS}
                    />
                  </label>

                  <label
                    className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3.5"
                    style={{ borderColor: "var(--kiln-border)", backgroundColor: "var(--kiln-bg)" }}
                  >
                    <span className="min-w-0">
                      <span className="block text-xs font-semibold">
                        {t("dashboard.desktop.pillAutoHideLabel")}
                      </span>
                      <span
                        className="mt-0.5 block text-[11px]"
                        style={{ color: "var(--kiln-ink-muted)" }}
                      >
                        {t("dashboard.desktop.pillAutoHideHint")}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      checked={settings.pillAutoHide}
                      disabled={savingPrefs || !settings.pillEnabled}
                      onChange={(e) => handlePillAutoHideToggle(e.target.checked)}
                      className="kiln-switch mt-0.5"
                      {...SWITCH_ATTRS}
                    />
                  </label>

                  <label
                    className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3.5"
                    style={{ borderColor: "var(--kiln-border)", backgroundColor: "var(--kiln-bg)" }}
                  >
                    <span className="min-w-0">
                      <span className="block text-xs font-semibold">
                        {t("dashboard.desktop.autostartLabel")}
                      </span>
                      <span
                        className="mt-0.5 block text-[11px]"
                        style={{ color: "var(--kiln-ink-muted)" }}
                      >
                        {t("dashboard.desktop.autostartHint")}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      checked={settings.autostartEnabled}
                      disabled={savingPrefs}
                      onChange={(e) => handleAutostartToggle(e.target.checked)}
                      className="kiln-switch mt-0.5"
                      {...SWITCH_ATTRS}
                    />
                  </label>

                  <label
                    className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3.5"
                    style={{ borderColor: "var(--kiln-border)", backgroundColor: "var(--kiln-bg)" }}
                  >
                    <span className="min-w-0">
                      <span className="block text-xs font-semibold">
                        {t("dashboard.desktop.autoTileLabel")}
                      </span>
                      <span
                        className="mt-0.5 block text-[11px]"
                        style={{ color: "var(--kiln-ink-muted)" }}
                      >
                        {t("dashboard.desktop.autoTileHint")}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      checked={settings.autoTileCompanion}
                      disabled={savingPrefs}
                      onChange={(e) => handleAutoTileToggle(e.target.checked)}
                      className="kiln-switch mt-0.5"
                      {...SWITCH_ATTRS}
                    />
                  </label>
                </div>

                <div className="space-y-2 border-t pt-4" style={{ borderColor: "var(--kiln-border)" }}>
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <div className="min-w-0">
                      <h3 className="text-xs font-semibold">{t("dashboard.desktop.hotkeyLabel")}</h3>
                      <p className="text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
                        {t("dashboard.desktop.hotkeyHint")}
                      </p>
                    </div>

                    {!editingHotkeyText ? (
                      <div className="flex flex-wrap items-center gap-1.5">
                        <button
                          type="button"
                          disabled={savingPrefs}
                          aria-pressed={recordingHotkey}
                          aria-label={
                            recordingHotkey
                              ? t("dashboard.desktop.hotkeyRecordingPrompt")
                              : t("dashboard.desktop.hotkeyRecordAria", {
                                  hotkey: settings.pillHotkey,
                                })
                          }
                          onClick={handleStartHotkeyRecord}
                          className="font-mono-tech inline-flex min-h-9 items-center gap-2 rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={
                            recordingHotkey
                              ? {
                                  backgroundColor: "var(--kiln-accent-soft)",
                                  borderColor: "var(--kiln-accent)",
                                  color: "var(--kiln-accent)",
                                  boxShadow:
                                    "0 0 0 2px color-mix(in oklab, var(--kiln-accent) 22%, transparent)",
                                }
                              : {
                                  backgroundColor: "var(--kiln-bg)",
                                  borderColor: "var(--kiln-border-strong)",
                                  color: "var(--kiln-ink)",
                                }
                          }
                        >
                          {recordingHotkey ? (
                            <>
                              <span
                                aria-hidden="true"
                                className="h-2 w-2 rounded-full motion-safe:animate-pulse"
                                style={{ backgroundColor: "var(--kiln-accent)" }}
                              />
                              <span>
                                {heldModifiers.length > 0
                                  ? `${heldModifiers.join("+")}+…`
                                  : t("dashboard.desktop.hotkeyRecordingPrompt")}
                              </span>
                            </>
                          ) : (
                            <>
                              <span>{settings.pillHotkey}</span>
                              <span
                                className="rounded px-1.5 py-0.5 font-sans text-[10px] font-medium"
                                style={{
                                  backgroundColor: "var(--kiln-surface-muted)",
                                  color: "var(--kiln-ink-muted)",
                                }}
                              >
                                {t("dashboard.desktop.hotkeyRecordCta")}
                              </span>
                            </>
                          )}
                        </button>

                        {recordingHotkey ? (
                          <button
                            type="button"
                            onClick={() => {
                              setRecordingHotkey(false);
                              setHeldModifiers([]);
                              setHotkeyError(null);
                            }}
                            className="min-h-9 shrink-0 whitespace-nowrap rounded-lg border px-2.5 py-1.5 text-xs font-medium transition"
                            style={{
                              backgroundColor: "var(--kiln-surface-muted)",
                              borderColor: "var(--kiln-border)",
                              color: "var(--kiln-ink)",
                            }}
                          >
                            {t("common.cancel")}
                          </button>
                        ) : (
                          <>
                            <button
                              type="button"
                              disabled={savingPrefs}
                              onClick={handleStartHotkeyManualEdit}
                              className="min-h-9 shrink-0 whitespace-nowrap rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-60"
                              style={{
                                backgroundColor: "var(--kiln-surface-muted)",
                                borderColor: "var(--kiln-border)",
                                color: "var(--kiln-ink)",
                              }}
                            >
                              {t("dashboard.desktop.hotkeyManualEdit")}
                            </button>

                            {settings.pillHotkey !== DEFAULT_PILL_HOTKEY && (
                              <button
                                type="button"
                                disabled={savingPrefs}
                                onClick={() => commitPillHotkey(DEFAULT_PILL_HOTKEY)}
                                className="min-h-9 shrink-0 whitespace-nowrap rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-60"
                                style={{
                                  backgroundColor: "var(--kiln-surface-muted)",
                                  borderColor: "var(--kiln-border)",
                                  color: "var(--kiln-ink-muted)",
                                }}
                              >
                                {t("dashboard.desktop.hotkeyResetDefault")}
                              </button>
                            )}
                          </>
                        )}
                      </div>
                    ) : (
                      <form
                        onSubmit={handleSubmitHotkeyManualEdit}
                        className="flex flex-wrap items-center gap-1.5"
                      >
                        <label htmlFor={hotkeyInputId} className="visually-hidden">
                          {t("dashboard.desktop.hotkeyManualLabel")}
                        </label>
                        <input
                          ref={hotkeyInputRef}
                          id={hotkeyInputId}
                          type="text"
                          value={hotkeyTextDraft}
                          disabled={savingPrefs}
                          autoComplete="off"
                          autoCorrect="off"
                          autoCapitalize="none"
                          spellCheck={false}
                          placeholder={t("dashboard.desktop.hotkeyManualPlaceholder")}
                          aria-invalid={hotkeyError ? "true" : undefined}
                          aria-describedby={
                            hotkeyError ? `${hotkeyHintId} ${hotkeyErrorId}` : hotkeyHintId
                          }
                          onChange={(e) => {
                            setHotkeyTextDraft(e.target.value);
                            if (hotkeyError) setHotkeyError(null);
                          }}
                          onKeyDown={handleHotkeyManualKeyDown}
                          className="kiln-input font-mono-tech min-h-9 w-48 rounded-lg px-2.5 py-1.5 text-xs font-semibold"
                        />
                        <button
                          type="submit"
                          disabled={savingPrefs}
                          className="min-h-9 shrink-0 whitespace-nowrap rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={toggleBtnStyle(true)}
                        >
                          {t("dashboard.desktop.hotkeySave")}
                        </button>
                        <button
                          type="button"
                          disabled={savingPrefs}
                          onClick={handleCancelHotkeyManualEdit}
                          className="min-h-9 shrink-0 whitespace-nowrap rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-60"
                          style={{
                            backgroundColor: "var(--kiln-surface-muted)",
                            borderColor: "var(--kiln-border)",
                            color: "var(--kiln-ink)",
                          }}
                        >
                          {t("common.cancel")}
                        </button>
                      </form>
                    )}
                  </div>

                  {(recordingHotkey || editingHotkeyText) && (
                    <p
                      id={hotkeyHintId}
                      className="text-[11px]"
                      style={{ color: "var(--kiln-ink-muted)" }}
                    >
                      {recordingHotkey
                        ? t("dashboard.desktop.hotkeyRecordingHint")
                        : t("dashboard.desktop.hotkeyManualHint")}
                    </p>
                  )}

                  {hotkeyError && (
                    <p
                      id={hotkeyErrorId}
                      role="alert"
                      className="text-xs font-medium"
                      style={{ color: "var(--kiln-danger)" }}
                    >
                      {hotkeyError}
                    </p>
                  )}

                  {settings.pillEnabled && pillState && !pillState.hotkey_registered && (
                    <div
                      role="alert"
                      className="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-xs font-medium"
                      style={{
                        backgroundColor: "var(--kiln-amber-soft)",
                        borderColor: "var(--kiln-amber)",
                        color: "var(--kiln-amber)",
                      }}
                    >
                      <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
                      <span>
                        {t("dashboard.desktop.hotkeyConflict", {
                          hotkey: pillState.hotkey || settings.pillHotkey,
                        })}
                      </span>
                    </div>
                  )}
                </div>
              </section>

              {/* Card 3: Sandbox Window Micro-Border */}
              <section className="kiln-surface-elevated space-y-3 rounded-2xl p-5">
                <div className="flex flex-wrap items-center justify-between gap-4">
                  <div className="min-w-0">
                    <h2 className="text-sm font-semibold">{t("dashboard.border.title")}</h2>
                    <p className="mt-0.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                      {t("dashboard.border.description")}{" "}
                      {t("dashboard.border.widthRangeHint", {
                        min: MIN_BORDER_WIDTH_PX,
                        max: MAX_BORDER_WIDTH_PX,
                      })}
                    </p>
                  </div>

                  <div className="flex flex-wrap items-center gap-4">
                    <label className="flex min-h-9 cursor-pointer items-center gap-2.5 text-xs font-medium">
                      <input
                        type="checkbox"
                        checked={settings.borderVisible}
                        disabled={savingPrefs}
                        onChange={(e) => handleBorderVisibleToggle(e.target.checked)}
                        className="kiln-switch"
                        {...SWITCH_ATTRS}
                      />
                      <span>{t("dashboard.border.visibleLabel")}</span>
                    </label>

                    <div
                      className="flex flex-wrap items-center gap-2.5"
                      style={{ opacity: settings.borderVisible ? 1 : 0.55 }}
                    >
                      <span
                        aria-hidden="true"
                        className="inline-flex h-6 w-5 items-center justify-center"
                      >
                        <span
                          className="w-full rounded-full transition-all"
                          style={{
                            height: `${borderWidthDraft}px`,
                            backgroundColor: settings.borderVisible
                              ? "var(--kiln-accent)"
                              : "var(--kiln-border-strong)",
                          }}
                        />
                      </span>

                      <label htmlFor={borderSliderId} className="visually-hidden">
                        {t("dashboard.border.widthLabel")}
                      </label>
                      <input
                        id={borderSliderId}
                        type="range"
                        min={MIN_BORDER_WIDTH_PX}
                        max={MAX_BORDER_WIDTH_PX}
                        step={1}
                        value={borderWidthDraft}
                        disabled={savingPrefs || !settings.borderVisible}
                        aria-valuetext={`${borderWidthDraft}px`}
                        onChange={(e) => scheduleBorderWidthCommit(Number(e.target.value))}
                        onPointerUp={flushPendingBorderWidth}
                        onBlur={flushPendingBorderWidth}
                        className="kiln-slider w-24 sm:w-28"
                        style={
                          {
                            "--attr-min": MIN_BORDER_WIDTH_PX,
                            "--attr-max": MAX_BORDER_WIDTH_PX,
                            "--control-value": borderWidthDraft,
                          } as CSSProperties
                        }
                      />

                      <div className="kiln-stepper-shell inline-flex min-h-9 items-center overflow-hidden rounded-lg">
                        <button
                          type="button"
                          disabled={
                            savingPrefs ||
                            !settings.borderVisible ||
                            borderWidthDraft <= MIN_BORDER_WIDTH_PX
                          }
                          aria-label={t("dashboard.border.decreaseWidth")}
                          onClick={() => commitBorderWidth(borderWidthDraft - 1)}
                          className="inline-flex h-9 w-8 items-center justify-center border-r text-sm font-semibold transition disabled:opacity-40"
                          style={{
                            borderColor: "var(--kiln-border)",
                            color: "var(--kiln-ink)",
                          }}
                        >
                          −
                        </button>
                        <label htmlFor={borderInputId} className="visually-hidden">
                          {t("dashboard.border.widthInputLabel")}
                        </label>
                        <input
                          id={borderInputId}
                          type="text"
                          inputMode="numeric"
                          pattern="[0-9]*"
                          disabled={savingPrefs || !settings.borderVisible}
                          value={borderWidthText}
                          onChange={(e) => handleBorderTextChange(e.target.value)}
                          onBlur={handleBorderTextCommit}
                          onKeyDown={handleBorderTextKeyDown}
                          className="font-mono-tech h-9 w-9 bg-transparent text-center text-xs font-semibold disabled:cursor-not-allowed"
                          style={{ color: "var(--kiln-ink)" }}
                        />
                        <span
                          aria-hidden="true"
                          className="font-mono-tech pr-2 text-[11px]"
                          style={{ color: "var(--kiln-ink-muted)" }}
                        >
                          px
                        </span>
                        <button
                          type="button"
                          disabled={
                            savingPrefs ||
                            !settings.borderVisible ||
                            borderWidthDraft >= MAX_BORDER_WIDTH_PX
                          }
                          aria-label={t("dashboard.border.increaseWidth")}
                          onClick={() => commitBorderWidth(borderWidthDraft + 1)}
                          className="inline-flex h-9 w-8 items-center justify-center border-l text-sm font-semibold transition disabled:opacity-40"
                          style={{
                            borderColor: "var(--kiln-border)",
                            color: "var(--kiln-ink)",
                          }}
                        >
                          +
                        </button>
                      </div>

                      {borderWidthDraft !== DEFAULT_BORDER_WIDTH_PX && (
                        <button
                          type="button"
                          disabled={savingPrefs || !settings.borderVisible}
                          onClick={() => commitBorderWidth(DEFAULT_BORDER_WIDTH_PX)}
                          className="min-h-9 shrink-0 whitespace-nowrap rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-50"
                          style={{
                            backgroundColor: "var(--kiln-surface-muted)",
                            borderColor: "var(--kiln-border)",
                            color: "var(--kiln-ink-muted)",
                          }}
                        >
                          {t("dashboard.border.resetWidth")}
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              </section>
            </div>
          )}

          {/* Section 4: Runtimes & Storage */}
          {activeSection === "runtimes" && (
            <div className="space-y-5">
              <section className="space-y-3">
                <div className="flex flex-wrap items-baseline justify-between gap-2">
                  <h2 className="text-sm font-semibold">{t("dashboard.runtimes.title")}</h2>
                  <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("dashboard.runtimes.subtitle")}
                  </p>
                </div>

                <div className="grid gap-3 sm:grid-cols-2">
                  {runtimes.map((rt) => {
                    const isInstalling = installingRuntime === rt.kind;
                    return (
                      <article
                        key={rt.kind}
                        className="kiln-surface-elevated flex flex-col justify-between gap-3 rounded-2xl p-4"
                      >
                        <div>
                          <div className="flex items-start justify-between gap-2">
                            <h3 className="text-sm font-semibold">
                              {t(`dashboard.runtimes.labels.${rt.kind}`)}
                            </h3>
                            <span
                              className="inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-semibold"
                              style={
                                rt.installed
                                  ? {
                                      backgroundColor: "var(--kiln-sage-soft)",
                                      color: "var(--kiln-sage)",
                                    }
                                  : {
                                      backgroundColor: "var(--kiln-amber-soft)",
                                      color: "var(--kiln-amber)",
                                    }
                              }
                            >
                              {rt.installed ? (
                                <CheckIcon className="h-3 w-3" />
                              ) : (
                                <ClockIcon className="h-3 w-3" />
                              )}
                              {rt.installed
                                ? t("dashboard.runtimes.installed")
                                : t("dashboard.runtimes.notInstalled")}
                            </span>
                          </div>
                          <dl className="mt-2.5 space-y-1 text-xs">
                            <div className="flex justify-between gap-2">
                              <dt style={{ color: "var(--kiln-ink-muted)" }}>
                                {t("dashboard.runtimes.targetVersion")}
                              </dt>
                              <dd className="font-mono-tech font-medium">{rt.version}</dd>
                            </div>
                            {rt.installed_version && (
                              <div className="flex justify-between gap-2">
                                <dt style={{ color: "var(--kiln-ink-muted)" }}>
                                  {t("dashboard.runtimes.installedVersion")}
                                </dt>
                                <dd className="font-mono-tech font-medium">
                                  {rt.installed_version}
                                </dd>
                              </div>
                            )}
                          </dl>
                        </div>

                        <div className="space-y-2">
                          <p
                            className="font-mono-tech truncate rounded-lg px-2 py-1 text-[10px]"
                            style={{
                              backgroundColor: "var(--kiln-surface-muted)",
                              color: "var(--kiln-ink-muted)",
                            }}
                            title={rt.binary_path}
                          >
                            {rt.binary_path}
                          </p>
                          {!rt.installed && (
                            <button
                              type="button"
                              disabled={installingRuntime !== null}
                              onClick={() => void handleInstallRuntime(rt.kind)}
                              className="inline-flex min-h-9 w-full items-center justify-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                              style={{
                                backgroundColor: "var(--kiln-accent)",
                                color: "var(--kiln-accent-ink)",
                              }}
                            >
                              {isInstalling ? (
                                <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />
                              ) : (
                                <DownloadIcon className="h-3.5 w-3.5" />
                              )}
                              <span>
                                {isInstalling
                                  ? t("dashboard.runtimes.installing")
                                  : t("dashboard.runtimes.install")}
                              </span>
                            </button>
                          )}
                        </div>
                      </article>
                    );
                  })}
                </div>
              </section>

              <DiskSaverPanel
                usage={storageUsage}
                loading={storageLoading}
                error={storageError}
                onRefresh={onRefreshStorage}
                onCleaned={() => onRefreshStorage()}
              />
            </div>
          )}

          {/* Section 5: Advanced & Diagnostics */}
          {activeSection === "advanced" && (
            <div className="space-y-4">
              {/* 3-card diagnostic overview grid */}
              <div className="grid grid-cols-1 gap-3 lg:grid-cols-3">
                <section className="kiln-surface-elevated rounded-2xl p-4">
                  <div className="flex items-center justify-between gap-2">
                    <h2 className="text-sm font-semibold">{t("dashboard.daemonCardTitle")}</h2>
                    <span
                      className="inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-semibold"
                      style={{
                        backgroundColor: "var(--kiln-sage-soft)",
                        color: "var(--kiln-sage)",
                      }}
                    >
                      <CheckIcon className="h-3 w-3" />
                      {t("dashboard.statusRunning")}
                    </span>
                  </div>
                  <dl className="mt-3 grid grid-cols-2 gap-3 text-xs">
                    <div>
                      <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.pidLabel")}</dt>
                      <dd className="font-mono-tech mt-0.5 text-sm font-semibold">{status.pid}</dd>
                    </div>
                    <div>
                      <dt style={{ color: "var(--kiln-ink-muted)" }}>
                        {t("dashboard.clientsLabel")}
                      </dt>
                      <dd className="font-mono-tech mt-0.5 text-sm font-semibold">
                        {status.active_clients}
                      </dd>
                    </div>
                    <div>
                      <dt style={{ color: "var(--kiln-ink-muted)" }}>
                        {t("dashboard.runningAppsLabel")}
                      </dt>
                      <dd className="font-mono-tech mt-0.5 text-sm font-semibold">
                        {status.running_apps.length}
                      </dd>
                    </div>
                    <div>
                      <dt style={{ color: "var(--kiln-ink-muted)" }}>
                        {t("dashboard.prefs.idlePolicy")}
                      </dt>
                      <dd className="font-mono-tech mt-0.5 text-sm font-semibold">
                        {settings.idleExitSecs}
                        {t("dashboard.secondsUnit")}
                      </dd>
                    </div>
                  </dl>
                </section>

                <section className="kiln-surface-elevated rounded-2xl p-4">
                  <div className="flex items-center gap-2">
                    <GlobeIcon className="h-4 w-4 shrink-0" style={{ color: "var(--kiln-accent)" }} />
                    <h2 className="text-sm font-semibold">{t("dashboard.gatewayCardTitle")}</h2>
                  </div>
                  <dl className="mt-3 space-y-2 text-xs">
                    <div className="flex items-baseline justify-between gap-2">
                      <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.portLabel")}</dt>
                      <dd className="font-mono-tech text-sm font-semibold">
                        127.0.0.1:{status.gateway_port}
                      </dd>
                    </div>
                    <div>
                      <div className="flex items-center justify-between gap-2">
                        <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.pacLabel")}</dt>
                        <button
                          type="button"
                          aria-label={
                            copiedField === "pac"
                              ? `${t("common.copied")} ${t("dashboard.pacLabel")}`
                              : `${t("common.copy")} ${t("dashboard.pacLabel")}`
                          }
                          onClick={() => void handleCopy(status.pac_url, "pac")}
                          className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded px-1.5 py-0.5 text-[11px] font-medium"
                          style={{
                            color: copiedField === "pac" ? "var(--kiln-sage)" : "var(--kiln-accent)",
                          }}
                        >
                          {copiedField === "pac" ? (
                            <CheckIcon className="h-3 w-3" />
                          ) : (
                            <CopyIcon />
                          )}
                          {copiedField === "pac" ? t("common.copied") : t("common.copy")}
                        </button>
                      </div>
                      <dd
                        className="font-mono-tech mt-1 truncate rounded-lg px-2.5 py-1.5 text-[11px]"
                        style={{ backgroundColor: "var(--kiln-surface-muted)" }}
                        title={status.pac_url}
                      >
                        {status.pac_url}
                      </dd>
                    </div>
                  </dl>
                </section>

                <section className="kiln-surface-elevated rounded-2xl p-4">
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-2">
                      <FolderIcon
                        className="h-4 w-4 shrink-0"
                        style={{ color: "var(--kiln-accent)" }}
                      />
                      <h2 className="truncate text-sm font-semibold">{t("dashboard.rootCardTitle")}</h2>
                    </div>
                    {status.kiln_root && (
                      <button
                        type="button"
                        aria-label={
                          copiedField === "root"
                            ? `${t("common.copied")} ${t("dashboard.rootCardTitle")}`
                            : `${t("common.copy")} ${t("dashboard.rootCardTitle")}`
                        }
                        onClick={() => void handleCopy(status.kiln_root ?? "", "root")}
                        className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded px-1.5 py-0.5 text-[11px] font-medium"
                        style={{
                          color:
                            copiedField === "root" ? "var(--kiln-sage)" : "var(--kiln-accent)",
                        }}
                      >
                        {copiedField === "root" ? (
                          <CheckIcon className="h-3 w-3" />
                        ) : (
                          <CopyIcon />
                        )}
                        {copiedField === "root" ? t("common.copied") : t("common.copy")}
                      </button>
                    )}
                  </div>
                  <p
                    className="font-mono-tech mt-3 break-all rounded-lg px-2.5 py-1.5 text-xs font-medium"
                    style={{ backgroundColor: "var(--kiln-surface-muted)" }}
                  >
                    {status.kiln_root ?? "—"}
                  </p>
                  <p
                    className="mt-2 text-[11px] leading-relaxed"
                    style={{ color: "var(--kiln-ink-muted)" }}
                  >
                    {t("dashboard.rootHint")}
                  </p>
                </section>
              </div>

              {/* Sandbox Self-Check Card */}
              <section
                className="kiln-surface-elevated rounded-2xl border-l-4 p-5"
                style={{ borderLeftColor: "var(--kiln-accent)" }}
              >
                <div className="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
                  <div className="max-w-2xl">
                    <span
                      className="inline-block rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                      style={{
                        backgroundColor: "var(--kiln-accent-soft)",
                        color: "var(--kiln-accent)",
                      }}
                    >
                      {t("dashboard.verifyCard.badge")}
                    </span>
                    <h2 className="mt-1.5 text-sm font-semibold">
                      {t("dashboard.verifyCard.title")}
                    </h2>
                    <p
                      className="mt-1 text-xs leading-relaxed"
                      style={{ color: "var(--kiln-ink-muted)" }}
                    >
                      {t("dashboard.verifyCard.description")}
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={() => void handleLaunchDemo()}
                    disabled={launchingDemo}
                    className="inline-flex min-h-10 shrink-0 items-center justify-center gap-2 rounded-xl border px-4 py-2 text-xs font-semibold transition disabled:opacity-60"
                    style={{
                      borderColor: "var(--kiln-accent)",
                      backgroundColor: "var(--kiln-surface)",
                      color: "var(--kiln-accent)",
                    }}
                  >
                    {launchingDemo ? (
                      <RefreshIcon className="h-4 w-4 motion-safe:animate-spin" />
                    ) : (
                      <LaunchIcon className="h-4 w-4" />
                    )}
                    <span>
                      {launchingDemo
                        ? t("dashboard.verifyCard.launching")
                        : t("dashboard.verifyCard.action")}
                    </span>
                  </button>
                </div>

                {launchDemoResult && (
                  <div
                    role="status"
                    className="mt-4 rounded-xl border p-3.5 text-xs"
                    style={{
                      backgroundColor: "var(--kiln-sage-soft)",
                      borderColor: "var(--kiln-sage)",
                    }}
                  >
                    <div
                      className="flex items-center gap-1.5 font-semibold"
                      style={{ color: "var(--kiln-sage)" }}
                    >
                      <CheckIcon className="h-4 w-4" />
                      <span>{t("dashboard.verifyCard.launchedTitle")}</span>
                    </div>
                    <dl className="mt-2 grid gap-2 sm:grid-cols-3">
                      <div>
                        <dt style={{ color: "var(--kiln-ink-muted)" }}>
                          {t("dashboard.verifyCard.originLabel")}
                        </dt>
                        <dd
                          className="font-mono-tech mt-0.5 truncate font-semibold"
                          title={launchDemoResult.origin}
                        >
                          {launchDemoResult.origin}
                        </dd>
                      </div>
                      <div>
                        <dt style={{ color: "var(--kiln-ink-muted)" }}>
                          {t("dashboard.verifyCard.runnerPidLabel")}
                        </dt>
                        <dd className="font-mono-tech mt-0.5 font-semibold">
                          {launchDemoResult.runner_pid}
                        </dd>
                      </div>
                      <div>
                        <dt style={{ color: "var(--kiln-ink-muted)" }}>
                          {t("dashboard.verifyCard.indexLabel")}
                        </dt>
                        <dd
                          className="font-mono-tech mt-0.5 truncate"
                          title={launchDemoResult.index_path}
                        >
                          {launchDemoResult.index_path}
                        </dd>
                      </div>
                    </dl>
                    <p
                      className="mt-2 text-[11px]"
                      style={{ color: "var(--kiln-ink-muted)" }}
                    >
                      {t("dashboard.verifyCard.relaunchHint")}
                    </p>
                  </div>
                )}
              </section>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
