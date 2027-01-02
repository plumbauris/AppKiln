import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent as ReactKeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { AboutSettingsSection } from "./AboutSettingsSection";
import { AiProviderForm } from "./AiProviderForm";
import { DiskSaverPanel } from "./DiskSaverPanel";
import { StageOverlay } from "./StageOverlay";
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
  InfoIcon,
  LaunchIcon,
  PaletteIcon,
  RefreshIcon,
  ShieldKeyIcon,
  SlidersIcon,
  SparkIcon,
} from "./Icons";
import type { SupportedLocale } from "../i18n";
import { hasActionableUpdate } from "../lib/about";
import { hasConfiguredAiKey } from "../lib/homeView";
import type { SettingsSection } from "../lib/homeView";
import {
  ensureRuntime,
  ensureToolchain,
  extractErrorMessage,
  formatToolchainBytes,
  getGuardStatus,
  getThemeTokens,
  groupToolchainsByCategory,
  installFictilGuard,
  launchM0DemoWindow,
  listToolchains,
  openFictilRootDir,
  pickFolder,
  refreshWallpaperTheme,
  saveSettings,
  setAutostart,
  uninstallFictilGuard,
  uninstallToolchain,
} from "../lib/fictilApi";
import type {
  AppMeta,
  DaemonStatus,
  GuardStatus,
  LaunchDemoResult,
  MirrorPreset,
  PillStateSnapshot,
  RuntimeKind,
  RuntimeStatus,
  Settings,
  StorageBreakdown,
  ThemeMode,
  ThemeTokensResponse,
  ToolchainStatus,
  UpdateStateSnapshot,
} from "../lib/fictilApi";
import {
  DEFAULT_BORDER_WIDTH_PX,
  DEFAULT_PILL_HOTKEY,
  MAX_BORDER_WIDTH_PX,
  MIN_BORDER_WIDTH_PX,
  clampBorderWidthPx,
  formatHotkeyFromKeyboardEvent,
  normalizePillHotkeyInput,
  parseBorderWidthInput,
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
  appMeta: AppMeta | null;
  updateState: UpdateStateSnapshot | null;
  appCount: number;
  onLanguageSwitch: (nextLang: SupportedLocale) => Promise<void>;
  onSettingsChange: (next: Settings) => void;
  onUpdateStateChange: (next: UpdateStateSnapshot) => void;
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
  { id: "about", Icon: InfoIcon },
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
  appMeta,
  updateState,
  appCount,
  onLanguageSwitch,
  onSettingsChange,
  onUpdateStateChange,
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

  const borderSliderId = useId();
  const borderInputId = useId();

  const [actionError, setActionError] = useState<string | null>(null);
  const [pendingPrefs, setPendingPrefs] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const [optimisticPatch, setOptimisticPatch] = useState<Partial<Settings>>({});
  const prefQueueRef = useRef<Promise<void>>(Promise.resolve());
  const prefSeqByKeyRef = useRef<Record<string, number>>({});
  const [switchingLang, setSwitchingLang] = useState(false);
  const [downloadDirDraft, setDownloadDirDraft] = useState(settings.downloadDir ?? "");
  const [recordingHotkey, setRecordingHotkey] = useState(false);
  const [heldModifiers, setHeldModifiers] = useState<string[]>([]);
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
  const [openingRootDir, setOpeningRootDir] = useState(false);
  const [guardStatus, setGuardStatus] = useState<GuardStatus | null>(null);
  const [guardBusy, setGuardBusy] = useState(false);

  const [toolchains, setToolchains] = useState<ToolchainStatus[]>([]);
  const [toolchainsLoading, setToolchainsLoading] = useState(false);
  const [busyToolchainId, setBusyToolchainId] = useState<string | null>(null);
  const [toolchainNotice, setToolchainNotice] = useState<string | null>(null);
  const [clearCacheOnUninstall, setClearCacheOnUninstall] = useState(false);
  const [licenseTarget, setLicenseTarget] = useState<ToolchainStatus | null>(null);
  const [licenseAgreed, setLicenseAgreed] = useState(false);
  const licenseCancelBtnRef = useRef<HTMLButtonElement | null>(null);
  const licenseDialogTitleId = useId();

  const refreshToolchains = useCallback(async () => {
    setToolchainsLoading(true);
    try {
      const list = await listToolchains();
      if (mountedRef.current) setToolchains(list);
    } catch {
      // Fall back gracefully to legacy runtimes list in browser preview.
    } finally {
      if (mountedRef.current) setToolchainsLoading(false);
    }
  }, []);

  useEffect(() => {
    if (activeSection === "runtimes") {
      void refreshToolchains();
    }
  }, [activeSection, refreshToolchains]);

  const handleInstallToolchain = useCallback(
    async (tc: ToolchainStatus, licenseAccepted = false) => {
      if (tc.requiresLicenseAcceptance && !licenseAccepted) {
        setLicenseAgreed(false);
        setLicenseTarget(tc);
        return;
      }
      setActionError(null);
      setToolchainNotice(null);
      setBusyToolchainId(tc.id);
      setLicenseTarget(null);
      try {
        await ensureToolchain(tc.id, licenseAccepted);
        await refreshToolchains();
        onRefreshAll();
        onRefreshStorage();
        if (mountedRef.current) {
          setToolchainNotice(
            t("dashboard.toolchains.installDone", { name: tc.displayName }),
          );
        }
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) setBusyToolchainId(null);
      }
    },
    [onRefreshAll, onRefreshStorage, refreshToolchains, t],
  );

  const handleUninstallToolchain = useCallback(
    async (tc: ToolchainStatus) => {
      setActionError(null);
      setToolchainNotice(null);
      setBusyToolchainId(tc.id);
      try {
        const res = await uninstallToolchain(tc.id, clearCacheOnUninstall);
        await refreshToolchains();
        onRefreshAll();
        onRefreshStorage();
        if (mountedRef.current) {
          setToolchainNotice(
            t("dashboard.toolchains.uninstallDone", {
              name: tc.displayName,
              size: formatToolchainBytes(res.reclaimedBytes),
            }),
          );
        }
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) setBusyToolchainId(null);
      }
    },
    [clearCacheOnUninstall, onRefreshAll, onRefreshStorage, refreshToolchains, t],
  );

  const refreshGuardStatus = useCallback(async () => {
    try {
      const next = await getGuardStatus();
      if (mountedRef.current) setGuardStatus(next);
    } catch {
      // Ignore probe error in browser preview.
    }
  }, []);

  useEffect(() => {
    if (activeSection === "advanced") {
      void refreshGuardStatus();
    }
  }, [activeSection, refreshGuardStatus]);

  const handleToggleGuard = useCallback(async (install: boolean) => {
    setActionError(null);
    setGuardBusy(true);
    try {
      const next = install
        ? await installFictilGuard()
        : await uninstallFictilGuard();
      if (mountedRef.current) setGuardStatus(next);
    } catch (err) {
      if (mountedRef.current) setActionError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setGuardBusy(false);
    }
  }, []);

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
    if (activeSection !== "appearance") {
      setRecordingHotkey(false);
      setHeldModifiers([]);
      setHotkeyError(null);
    }
  }, [activeSection]);

  useEffect(() => {
    if (contentScrollRef.current) {
      contentScrollRef.current.scrollTop = 0;
    }
  }, [activeSection]);

  const aiKeyConfigured = hasConfiguredAiKey(settings, configuredSecretKeys);
  const updateAvailable = hasActionableUpdate(updateState);

  const effectiveSettings: Settings = useMemo(
    () => ({ ...settings, ...optimisticPatch }),
    [settings, optimisticPatch],
  );

  const isPrefPending = useCallback(
    (key: string) => pendingPrefs.has(key),
    [pendingPrefs],
  );

  const runPrefUpdate = useCallback(
    (
      key: string,
      task: () => Promise<Settings>,
      options?: {
        optimistic?: Partial<Settings>;
        after?: (next: Settings) => void;
      },
    ) => {
      const seq = (prefSeqByKeyRef.current[key] ?? 0) + 1;
      prefSeqByKeyRef.current[key] = seq;
      setActionError(null);
      if (options?.optimistic) {
        const patch = options.optimistic;
        setOptimisticPatch((prev) => ({ ...prev, ...patch }));
      }
      setPendingPrefs((prev) => {
        if (prev.has(key)) return prev;
        const next = new Set(prev);
        next.add(key);
        return next;
      });

      const job = async () => {
        try {
          const next = await task();
          onSettingsChange(next);
          options?.after?.(next);
        } catch (err) {
          if (mountedRef.current) {
            setActionError(extractErrorMessage(err));
          }
        } finally {
          if (mountedRef.current && prefSeqByKeyRef.current[key] === seq) {
            setPendingPrefs((prev) => {
              if (!prev.has(key)) return prev;
              const next = new Set(prev);
              next.delete(key);
              return next;
            });
            if (options?.optimistic) {
              const keysToClear = Object.keys(options.optimistic) as (keyof Settings)[];
              setOptimisticPatch((prev) => {
                let changed = false;
                const copy: Partial<Settings> = { ...prev };
                for (const k of keysToClear) {
                  if (k in copy) {
                    delete copy[k];
                    changed = true;
                  }
                }
                return changed ? copy : prev;
              });
            }
          }
        }
      };

      const chained = prefQueueRef.current.then(job, job);
      prefQueueRef.current = chained;
      return chained;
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
      "downloadDir",
      () => saveSettings({ downloadDir: trimmed ? trimmed : null }),
      {
        after: (next) => {
          if (mountedRef.current) {
            setDownloadDirDraft(next.downloadDir ?? "");
          }
        },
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
    void runPrefUpdate("mirrorPreset", () => saveSettings({ mirrorPreset: preset }), {
      optimistic: { mirrorPreset: preset },
    });
  }

  function handleProxyToggle(checked: boolean) {
    void runPrefUpdate(
      "inheritSystemProxy",
      () => saveSettings({ inheritSystemProxy: checked }),
      { optimistic: { inheritSystemProxy: checked } },
    );
  }

  function handleThemeModeChange(mode: ThemeMode) {
    void runPrefUpdate("themeMode", () => saveSettings({ themeMode: mode }), {
      optimistic: { themeMode: mode },
      after: () => {
        void getThemeTokens()
          .then((latestTokens) => {
            if (latestTokens && mountedRef.current) {
              onThemePreviewChange(latestTokens);
            }
          })
          .catch(() => {});
      },
    });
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
    void runPrefUpdate("pillEnabled", () => saveSettings({ pillEnabled: checked }), {
      optimistic: { pillEnabled: checked },
    });
  }

  function handlePillAutoHideToggle(checked: boolean) {
    void runPrefUpdate("pillAutoHide", () => saveSettings({ pillAutoHide: checked }), {
      optimistic: { pillAutoHide: checked },
    });
  }

  function handleAutostartToggle(checked: boolean) {
    void runPrefUpdate("autostartEnabled", () => setAutostart(checked), {
      optimistic: { autostartEnabled: checked },
    });
  }

  function handleAutoTileToggle(checked: boolean) {
    void runPrefUpdate(
      "autoTileCompanion",
      () => saveSettings({ autoTileCompanion: checked }),
      { optimistic: { autoTileCompanion: checked } },
    );
  }

  function handleAdvancedDevModeToggle(checked: boolean) {
    void runPrefUpdate(
      "advancedDeveloperMode",
      () => saveSettings({ advancedDeveloperMode: checked }),
      { optimistic: { advancedDeveloperMode: checked } },
    );
  }

  const commitPillHotkey = useCallback(
    (hotkey: string) => {
      const normalized = normalizePillHotkeyInput(hotkey);
      setHotkeyError(null);
      setRecordingHotkey(false);
      setHeldModifiers([]);
      if (normalized === effectiveSettings.pillHotkey) {
        return;
      }
      void runPrefUpdate("pillHotkey", () => saveSettings({ pillHotkey: normalized }), {
        optimistic: { pillHotkey: normalized },
      });
    },
    [effectiveSettings.pillHotkey, runPrefUpdate],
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
    if (isPrefPending("pillHotkey")) return;
    setHotkeyError(null);
    setHeldModifiers([]);
    setRecordingHotkey((prev) => !prev);
  }

  function handleBorderVisibleToggle(checked: boolean) {
    void runPrefUpdate("borderVisible", () => saveSettings({ borderVisible: checked }), {
      optimistic: { borderVisible: checked },
    });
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
      void runPrefUpdate("borderWidthPx", () => saveSettings({ borderWidthPx: clamped }), {
        optimistic: { borderWidthPx: clamped },
      });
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

  async function handleOpenFictilRootDir() {
    if (!status.fictil_root || openingRootDir) return;
    setActionError(null);
    setOpeningRootDir(true);
    try {
      await openFictilRootDir();
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setOpeningRootDir(false);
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
          backgroundColor: "var(--fictil-accent)",
          borderColor: "var(--fictil-accent)",
          color: "var(--fictil-accent-ink)",
        }
      : {
          backgroundColor: "var(--fictil-surface-muted)",
          borderColor: "var(--fictil-border)",
          color: "var(--fictil-ink)",
        };

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left Navigation Rail */}
      <aside
        className="fictil-scroll w-52 shrink-0 overflow-y-auto border-r p-3 sm:w-56"
        style={{
          borderColor: "var(--fictil-border)",
          backgroundColor: "color-mix(in oklab, var(--fictil-surface) 64%, var(--fictil-bg))",
        }}
      >
        <nav aria-label={t("settings.navAria")} className="space-y-1">
          {NAV_ITEMS.map(({ id, Icon }) => {
            const active = activeSection === id;
            const showAiWarningDot = id === "ai" && !aiKeyConfigured;
            const showUpdateDot = id === "about" && updateAvailable;
            return (
              <button
                key={id}
                type="button"
                aria-current={active ? "page" : undefined}
                onClick={() => onSelectSection(id)}
                className={`flex min-h-10 w-full items-center gap-2.5 rounded-xl border px-3 py-2 text-left text-sm transition ${
                  active
                    ? "font-semibold"
                    : "bg-transparent font-medium hover:bg-[var(--fictil-surface-muted)]"
                }`}
                style={
                  active
                    ? {
                        backgroundColor: "var(--fictil-accent-soft)",
                        borderColor: "color-mix(in oklab, var(--fictil-accent) 26%, transparent)",
                        color: "var(--fictil-accent)",
                      }
                    : {
                        borderColor: "transparent",
                        color: "var(--fictil-ink)",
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
                      backgroundColor: "var(--fictil-amber)",
                      forcedColorAdjust: "none",
                    }}
                  />
                )}
                {showUpdateDot && (
                  <span
                    role="img"
                    aria-label={t("settings.updateAvailableAria")}
                    className="ms-auto h-2 w-2 shrink-0 rounded-full"
                    style={{
                      backgroundColor: "var(--fictil-accent)",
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
        className="fictil-scroll min-h-0 flex-1 overflow-y-auto px-6 py-6 sm:px-8"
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
            <p className="text-sm leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
              {t(`settings.sections.${activeSection}.subtitle`)}
            </p>
          </div>

          {actionError && (
            <div
              role="alert"
              className="flex items-start justify-between gap-3 rounded-2xl border px-4 py-3 text-xs"
              style={{
                backgroundColor: "var(--fictil-danger-soft)",
                borderColor: "var(--fictil-danger)",
                color: "var(--fictil-danger)",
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
                className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-lg transition hover:bg-[var(--fictil-surface)]"
              >
                <CloseIcon className="h-3.5 w-3.5" />
              </button>
            </div>
          )}

          {/* Section 1: General */}
          {activeSection === "general" && (
            <div className="space-y-4">
              {/* Card 1: Language */}
              <section className="fictil-surface-elevated space-y-3 rounded-2xl p-5">
                <div className="flex flex-wrap items-center justify-between gap-4">
                  <div className="min-w-0">
                    <h2 className="text-sm font-semibold">{t("settings.language.title")}</h2>
                    <p
                      className="mt-0.5 text-xs leading-relaxed"
                      style={{ color: "var(--fictil-ink-muted)" }}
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
              <section className="fictil-surface-elevated space-y-3 rounded-2xl p-5">
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div className="min-w-0">
                    <h2 className="text-sm font-semibold">{t("dashboard.downloads.title")}</h2>
                    <p
                      className="mt-0.5 text-xs leading-relaxed"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("dashboard.downloads.description")}
                    </p>
                  </div>
                  {settings.downloadDir && (
                    <button
                      type="button"
                      disabled={isPrefPending("downloadDir")}
                      onClick={() => handleSaveDownloadDir(null)}
                      className="rounded-lg border px-2.5 py-1 text-xs font-medium transition disabled:opacity-60"
                      style={{
                        borderColor: "var(--fictil-border-strong)",
                        backgroundColor: "var(--fictil-surface-muted)",
                        color: "var(--fictil-ink-muted)",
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
                    disabled={isPrefPending("downloadDir")}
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
                    className="fictil-input font-mono-tech min-w-[220px] flex-1 rounded-xl px-3 py-2 text-xs"
                  />
                  <button
                    type="button"
                    disabled={isPrefPending("downloadDir")}
                    onClick={() => void handlePickDownloadDir()}
                    className="inline-flex min-h-9 items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition disabled:opacity-60"
                    style={{
                      borderColor: "var(--fictil-border-strong)",
                      backgroundColor: "var(--fictil-surface)",
                    }}
                  >
                    <FolderIcon className="h-3.5 w-3.5" />
                    <span>{t("dashboard.downloads.browse")}</span>
                  </button>
                  <button
                    type="button"
                    disabled={
                      isPrefPending("downloadDir") ||
                      downloadDirDraft.trim() === (settings.downloadDir ?? "")
                    }
                    onClick={() => handleSaveDownloadDir(downloadDirDraft)}
                    className="min-h-9 rounded-xl px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-50"
                    style={{
                      backgroundColor: "var(--fictil-accent)",
                      color: "var(--fictil-accent-ink)",
                    }}
                  >
                    {t("dashboard.downloads.save")}
                  </button>
                </div>
              </section>

              {/* Card 3: Network & Mirror Acceleration */}
              <section className="fictil-surface-elevated space-y-4 rounded-2xl p-5">
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div>
                    <h2 className="text-sm font-semibold">{t("dashboard.prefs.title")}</h2>
                    <p className="mt-0.5 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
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
                    <legend className="mb-1.5 text-xs font-medium" style={{ color: "var(--fictil-ink-muted)" }}>
                      {t("dashboard.prefs.mirrorLabel")}
                    </legend>
                    <div className="flex flex-wrap items-center gap-1.5">
                      {(["global", "china"] as const).map((preset) => {
                        const active = effectiveSettings.mirrorPreset === preset;
                        return (
                          <button
                            key={preset}
                            type="button"
                            aria-pressed={active}
                            aria-busy={isPrefPending("mirrorPreset") || undefined}
                            onClick={() => handleMirrorChange(preset)}
                            className="min-h-9 rounded-lg border px-3 py-1.5 text-xs font-semibold transition"
                            style={toggleBtnStyle(active)}
                          >
                            {t(`dashboard.prefs.${preset}`)}
                          </button>
                        );
                      })}
                      {effectiveSettings.mirrorPreset === "custom" && (
                        <span
                          className="rounded-lg border px-3 py-1.5 text-xs font-semibold"
                          style={{
                            backgroundColor: "var(--fictil-accent-soft)",
                            borderColor: "var(--fictil-accent)",
                            color: "var(--fictil-accent)",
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
                      checked={effectiveSettings.inheritSystemProxy}
                      aria-busy={isPrefPending("inheritSystemProxy") || undefined}
                      onChange={(e) => handleProxyToggle(e.target.checked)}
                      className="fictil-switch"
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
            <div className="fictil-surface-elevated rounded-2xl p-5 sm:p-6">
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
              <section className="fictil-surface-elevated space-y-4 rounded-2xl p-5">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <h2 className="text-sm font-semibold">
                    {t("dashboard.desktop.themeModeLabel")}
                  </h2>
                  {pillState && (
                    <span className="fictil-soft-badge rounded-full px-2.5 py-0.5 text-[11px] font-semibold">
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
                      const active = effectiveSettings.themeMode === mode;
                      const label =
                        mode === "wallpaper_dynamic"
                          ? t("dashboard.desktop.themeDynamic")
                          : t("dashboard.desktop.themeWarmClay");
                      return (
                        <button
                          key={mode}
                          type="button"
                          aria-pressed={active}
                          aria-busy={isPrefPending("themeMode") || undefined}
                          onClick={() => handleThemeModeChange(mode)}
                          className="min-h-9 rounded-lg border px-3 py-1.5 text-xs font-semibold transition"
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
                      borderColor: "var(--fictil-border-strong)",
                      backgroundColor: "var(--fictil-surface)",
                      color: "var(--fictil-ink)",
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
                          borderColor: "var(--fictil-border-strong)",
                          forcedColorAdjust: "none",
                        }}
                      />
                      <span
                        aria-hidden="true"
                        className="h-5 w-5 rounded-full border"
                        style={{
                          backgroundColor: themePreview.tokens.accentDark,
                          borderColor: "var(--fictil-border-strong)",
                          forcedColorAdjust: "none",
                        }}
                      />
                      {themePreview.tokens.sampledRgb && (
                        <span
                          aria-hidden="true"
                          className="h-5 w-5 rounded-full border"
                          style={{
                            backgroundColor: `rgb(${themePreview.tokens.sampledRgb.join(", ")})`,
                            borderColor: "var(--fictil-border-strong)",
                            forcedColorAdjust: "none",
                          }}
                        />
                      )}
                    </div>
                    <span className="fictil-soft-badge rounded-full px-2.5 py-0.5 text-[11px] font-semibold">
                      {t(`dashboard.desktop.sources.${themePreview.tokens.source}`)}
                    </span>
                    {settings.themeMode === "warm_clay" && (
                      <span className="text-[11px]" style={{ color: "var(--fictil-ink-muted)" }}>
                        {t("dashboard.desktop.previewWarmClayNote")}
                      </span>
                    )}
                  </div>
                )}
              </section>

              {/* Card 2: Fictil Pill & Desktop Behaviors */}
              <section className="fictil-surface-elevated space-y-4 rounded-2xl p-5">
                <div>
                  <h2 className="text-sm font-semibold">{t("dashboard.desktop.title")}</h2>
                  <p className="mt-0.5 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("dashboard.desktop.description")}
                  </p>
                </div>

                <div className="grid gap-3 md:grid-cols-2">
                  <label
                    className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3.5"
                    style={{ borderColor: "var(--fictil-border)", backgroundColor: "var(--fictil-bg)" }}
                  >
                    <span className="min-w-0">
                      <span className="block text-xs font-semibold">
                        {t("dashboard.desktop.pillEnabledLabel")}
                      </span>
                      <span
                        className="mt-0.5 block text-[11px]"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {t("dashboard.desktop.pillEnabledHint")}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      checked={effectiveSettings.pillEnabled}
                      aria-busy={isPrefPending("pillEnabled") || undefined}
                      onChange={(e) => handlePillEnabledToggle(e.target.checked)}
                      className="fictil-switch mt-0.5"
                      {...SWITCH_ATTRS}
                    />
                  </label>

                  <label
                    className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3.5"
                    style={{ borderColor: "var(--fictil-border)", backgroundColor: "var(--fictil-bg)" }}
                  >
                    <span className="min-w-0">
                      <span className="block text-xs font-semibold">
                        {t("dashboard.desktop.pillAutoHideLabel")}
                      </span>
                      <span
                        className="mt-0.5 block text-[11px]"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {t("dashboard.desktop.pillAutoHideHint")}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      checked={effectiveSettings.pillAutoHide}
                      disabled={!effectiveSettings.pillEnabled}
                      aria-busy={isPrefPending("pillAutoHide") || undefined}
                      onChange={(e) => handlePillAutoHideToggle(e.target.checked)}
                      className="fictil-switch mt-0.5"
                      {...SWITCH_ATTRS}
                    />
                  </label>

                  <label
                    className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3.5"
                    style={{ borderColor: "var(--fictil-border)", backgroundColor: "var(--fictil-bg)" }}
                  >
                    <span className="min-w-0">
                      <span className="block text-xs font-semibold">
                        {t("dashboard.desktop.autostartLabel")}
                      </span>
                      <span
                        className="mt-0.5 block text-[11px]"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {t("dashboard.desktop.autostartHint")}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      checked={effectiveSettings.autostartEnabled}
                      aria-busy={isPrefPending("autostartEnabled") || undefined}
                      onChange={(e) => handleAutostartToggle(e.target.checked)}
                      className="fictil-switch mt-0.5"
                      {...SWITCH_ATTRS}
                    />
                  </label>

                  <label
                    className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3.5"
                    style={{ borderColor: "var(--fictil-border)", backgroundColor: "var(--fictil-bg)" }}
                  >
                    <span className="min-w-0">
                      <span className="block text-xs font-semibold">
                        {t("dashboard.desktop.autoTileLabel")}
                      </span>
                      <span
                        className="mt-0.5 block text-[11px]"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {t("dashboard.desktop.autoTileHint")}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      checked={effectiveSettings.autoTileCompanion}
                      aria-busy={isPrefPending("autoTileCompanion") || undefined}
                      onChange={(e) => handleAutoTileToggle(e.target.checked)}
                      className="fictil-switch mt-0.5"
                      {...SWITCH_ATTRS}
                    />
                  </label>
                </div>

                <div className="space-y-2 border-t pt-4" style={{ borderColor: "var(--fictil-border)" }}>
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <div className="min-w-0">
                      <h3 className="text-xs font-semibold">{t("dashboard.desktop.hotkeyLabel")}</h3>
                      <p className="text-[11px]" style={{ color: "var(--fictil-ink-muted)" }}>
                        {t("dashboard.desktop.hotkeyHint")}
                      </p>
                    </div>

                    <div className="flex flex-wrap items-center gap-1.5">
                      <button
                        type="button"
                        disabled={isPrefPending("pillHotkey")}
                        aria-pressed={recordingHotkey}
                        aria-label={
                          recordingHotkey
                            ? t("dashboard.desktop.hotkeyRecordingPrompt")
                            : t("dashboard.desktop.hotkeyRecordAria", {
                                hotkey: effectiveSettings.pillHotkey,
                              })
                        }
                        onClick={handleStartHotkeyRecord}
                        className="font-mono-tech inline-flex min-h-9 items-center gap-2 rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                        style={
                          recordingHotkey
                            ? {
                                backgroundColor: "var(--fictil-accent-soft)",
                                borderColor: "var(--fictil-accent)",
                                color: "var(--fictil-accent)",
                                boxShadow:
                                  "0 0 0 2px color-mix(in oklab, var(--fictil-accent) 22%, transparent)",
                              }
                            : {
                                backgroundColor: "var(--fictil-bg)",
                                borderColor: "var(--fictil-border-strong)",
                                color: "var(--fictil-ink)",
                              }
                        }
                      >
                        {recordingHotkey ? (
                          <>
                            <span
                              aria-hidden="true"
                              className="h-2 w-2 rounded-full motion-safe:animate-pulse"
                              style={{ backgroundColor: "var(--fictil-accent)" }}
                            />
                            <span>
                              {heldModifiers.length > 0
                                ? `${heldModifiers.join("+")}+…`
                                : t("dashboard.desktop.hotkeyRecordingPrompt")}
                            </span>
                          </>
                        ) : (
                          <>
                            <span>{effectiveSettings.pillHotkey}</span>
                            <span
                              className="rounded px-1.5 py-0.5 font-sans text-[10px] font-medium"
                              style={{
                                backgroundColor: "var(--fictil-surface-muted)",
                                color: "var(--fictil-ink-muted)",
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
                            backgroundColor: "var(--fictil-surface-muted)",
                            borderColor: "var(--fictil-border)",
                            color: "var(--fictil-ink)",
                          }}
                        >
                          {t("common.cancel")}
                        </button>
                      ) : (
                        effectiveSettings.pillHotkey !== DEFAULT_PILL_HOTKEY && (
                          <button
                            type="button"
                            disabled={isPrefPending("pillHotkey")}
                            onClick={() => commitPillHotkey(DEFAULT_PILL_HOTKEY)}
                            className="min-h-9 shrink-0 whitespace-nowrap rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-60"
                            style={{
                              backgroundColor: "var(--fictil-surface-muted)",
                              borderColor: "var(--fictil-border)",
                              color: "var(--fictil-ink-muted)",
                            }}
                          >
                            {t("dashboard.desktop.hotkeyResetDefault")}
                          </button>
                        )
                      )}
                    </div>
                  </div>

                  {recordingHotkey && (
                    <p className="text-[11px]" style={{ color: "var(--fictil-ink-muted)" }}>
                      {t("dashboard.desktop.hotkeyRecordingHint")}
                    </p>
                  )}

                  {hotkeyError && (
                    <p
                      role="alert"
                      className="text-xs font-medium"
                      style={{ color: "var(--fictil-danger)" }}
                    >
                      {hotkeyError}
                    </p>
                  )}

                  {settings.pillEnabled && pillState && !pillState.hotkey_registered && (
                    <div
                      role="alert"
                      className="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-xs font-medium"
                      style={{
                        backgroundColor: "var(--fictil-amber-soft)",
                        borderColor: "var(--fictil-amber)",
                        color: "var(--fictil-amber)",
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
              <section className="fictil-surface-elevated space-y-4 rounded-2xl p-5">
                <div className="flex items-start justify-between gap-4">
                  <div className="min-w-0">
                    <h2 className="text-sm font-semibold">{t("dashboard.border.title")}</h2>
                    <p className="mt-0.5 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                      {t("dashboard.border.description")}
                    </p>
                  </div>

                  <input
                    type="checkbox"
                    checked={effectiveSettings.borderVisible}
                    aria-busy={isPrefPending("borderVisible") || undefined}
                    aria-label={t("dashboard.border.visibleLabel")}
                    onChange={(e) => handleBorderVisibleToggle(e.target.checked)}
                    className="fictil-switch mt-0.5"
                    {...SWITCH_ATTRS}
                  />
                </div>

                <div
                  className="flex flex-wrap items-center justify-between gap-3 border-t pt-4 transition-opacity"
                  style={{
                    borderColor: "var(--fictil-border)",
                    opacity: effectiveSettings.borderVisible ? 1 : 0.5,
                  }}
                >
                  <div className="min-w-0">
                    <h3 className="text-xs font-semibold">{t("dashboard.border.widthLabel")}</h3>
                    <p className="text-[11px]" style={{ color: "var(--fictil-ink-muted)" }}>
                      {t("dashboard.border.widthRangeHint", {
                        min: MIN_BORDER_WIDTH_PX,
                        max: MAX_BORDER_WIDTH_PX,
                      })}
                    </p>
                  </div>

                  <div className="flex flex-wrap items-center gap-3">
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
                      disabled={!effectiveSettings.borderVisible}
                      aria-valuetext={`${borderWidthDraft}px`}
                      onChange={(e) => scheduleBorderWidthCommit(Number(e.target.value))}
                      onPointerUp={flushPendingBorderWidth}
                      onBlur={flushPendingBorderWidth}
                      className="fictil-slider w-32 sm:w-36"
                      style={
                        {
                          "--attr-min": MIN_BORDER_WIDTH_PX,
                          "--attr-max": MAX_BORDER_WIDTH_PX,
                          "--control-value": borderWidthDraft,
                        } as CSSProperties
                      }
                    />

                    <div className="fictil-stepper-shell inline-flex h-9 items-center rounded-lg px-2.5">
                      <label htmlFor={borderInputId} className="visually-hidden">
                        {t("dashboard.border.widthInputLabel")}
                      </label>
                      <input
                        id={borderInputId}
                        type="text"
                        inputMode="numeric"
                        pattern="[0-9]*"
                        disabled={!effectiveSettings.borderVisible}
                        value={borderWidthText}
                        onChange={(e) => handleBorderTextChange(e.target.value)}
                        onBlur={handleBorderTextCommit}
                        onKeyDown={handleBorderTextKeyDown}
                        className="font-mono-tech h-full w-6 bg-transparent text-right text-xs font-semibold disabled:cursor-not-allowed"
                        style={{ color: "var(--fictil-ink)" }}
                      />
                      <span
                        aria-hidden="true"
                        className="font-mono-tech pl-1 text-[11px]"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        px
                      </span>
                    </div>

                    {borderWidthDraft !== DEFAULT_BORDER_WIDTH_PX && (
                      <button
                        type="button"
                        disabled={!effectiveSettings.borderVisible}
                        onClick={() => commitBorderWidth(DEFAULT_BORDER_WIDTH_PX)}
                        className="min-h-9 shrink-0 whitespace-nowrap rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-50"
                        style={{
                          backgroundColor: "var(--fictil-surface-muted)",
                          borderColor: "var(--fictil-border)",
                          color: "var(--fictil-ink-muted)",
                        }}
                      >
                        {t("dashboard.border.resetWidth")}
                      </button>
                    )}
                  </div>
                </div>
              </section>
            </div>
          )}

          {/* Section 4: Runtimes & Storage */}
          {activeSection === "runtimes" && (
            <div className="space-y-5">
              {/* Local Data Directory (FictilRoot) */}
              <section className="fictil-surface-elevated space-y-3 rounded-2xl p-5">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="min-w-0 flex-1 space-y-1">
                    <div className="flex items-center gap-2">
                      <FolderIcon
                        className="h-4 w-4 shrink-0"
                        style={{ color: "var(--fictil-accent)" }}
                      />
                      <h2 className="text-sm font-semibold">
                        {t("dashboard.rootCardTitle")}
                      </h2>
                    </div>
                    <p
                      className="text-xs leading-relaxed"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("dashboard.rootHint")}
                    </p>
                  </div>

                  <div className="flex shrink-0 flex-wrap items-center gap-2">
                    <button
                      type="button"
                      disabled={!status.fictil_root}
                      aria-label={
                        copiedField === "root"
                          ? `${t("common.copied")} ${t("dashboard.rootCardTitle")}`
                          : `${t("common.copy")} ${t("dashboard.rootCardTitle")}`
                      }
                      onClick={() => void handleCopy(status.fictil_root ?? "", "root")}
                      className="fictil-glass-btn inline-flex min-h-9 items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold disabled:opacity-50"
                      style={
                        copiedField === "root"
                          ? { color: "var(--fictil-sage)" }
                          : undefined
                      }
                    >
                      {copiedField === "root" ? (
                        <CheckIcon className="h-3.5 w-3.5 shrink-0" />
                      ) : (
                        <CopyIcon />
                      )}
                      <span>
                        {copiedField === "root" ? t("common.copied") : t("common.copy")}
                      </span>
                    </button>
                    <button
                      type="button"
                      disabled={!status.fictil_root || openingRootDir}
                      onClick={() => void handleOpenFictilRootDir()}
                      className="fictil-glass-btn inline-flex min-h-9 items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold disabled:opacity-50"
                    >
                      <FolderIcon className="h-3.5 w-3.5 shrink-0" />
                      <span>{t("dashboard.openDataDir")}</span>
                    </button>
                  </div>
                </div>

                <p
                  className="font-mono-tech break-all rounded-xl px-3 py-2 text-xs font-medium"
                  style={{
                    backgroundColor: "var(--fictil-surface-muted)",
                    color: status.fictil_root
                      ? "var(--fictil-ink)"
                      : "var(--fictil-ink-muted)",
                  }}
                >
                  {status.fictil_root ?? t("dashboard.rootUnconfigured")}
                </p>
              </section>

              <section className="space-y-4">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2">
                      <h2 className="text-sm font-semibold">
                        {t("dashboard.toolchains.title")}
                      </h2>
                      <span
                        className="rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                        style={{
                          backgroundColor: "var(--fictil-sage-soft)",
                          color: "var(--fictil-sage)",
                        }}
                      >
                        {t("dashboard.toolchains.zeroPollutionBadge")}
                      </span>
                    </div>
                    <p
                      className="mt-1 text-xs leading-relaxed"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("dashboard.toolchains.subtitle")}
                    </p>
                  </div>

                  <div className="flex flex-wrap items-center gap-2">
                    <label
                      className="inline-flex cursor-pointer items-center gap-2 rounded-xl border px-3 py-1.5 text-xs"
                      style={{
                        borderColor: "var(--fictil-border)",
                        backgroundColor: "var(--fictil-surface)",
                      }}
                    >
                      <span style={{ color: "var(--fictil-ink-muted)" }}>
                        {t("dashboard.toolchains.clearCacheOnUninstall")}
                      </span>
                      <input
                        type="checkbox"
                        checked={clearCacheOnUninstall}
                        disabled={busyToolchainId !== null}
                        onChange={(e) => setClearCacheOnUninstall(e.target.checked)}
                        className="fictil-switch"
                        {...SWITCH_ATTRS}
                      />
                    </label>
                    <button
                      type="button"
                      disabled={toolchainsLoading || busyToolchainId !== null}
                      onClick={() => void refreshToolchains()}
                      className="inline-flex min-h-9 items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                      style={{
                        borderColor: "var(--fictil-border-strong)",
                        backgroundColor: "var(--fictil-surface)",
                        color: "var(--fictil-ink)",
                      }}
                    >
                      <RefreshIcon
                        className={`h-3.5 w-3.5 ${toolchainsLoading ? "motion-safe:animate-spin" : ""}`}
                      />
                      <span>{t("common.refresh")}</span>
                    </button>
                  </div>
                </div>

                {toolchainNotice && (
                  <div
                    role="status"
                    aria-live="polite"
                    className="flex items-center gap-2 rounded-xl border px-3.5 py-2.5 text-xs font-medium"
                    style={{
                      backgroundColor: "var(--fictil-sage-soft)",
                      borderColor: "var(--fictil-sage)",
                      color: "var(--fictil-sage)",
                    }}
                  >
                    <CheckIcon className="h-4 w-4 shrink-0" />
                    <span>{toolchainNotice}</span>
                  </div>
                )}

                {toolchains.length > 0 ? (
                  <div className="space-y-5">
                    {groupToolchainsByCategory(toolchains).map((group) => (
                      <div key={group.category} className="space-y-2.5">
                        <h3
                          className="text-xs font-semibold tracking-wide"
                          style={{ color: "var(--fictil-ink-muted)" }}
                        >
                          {t(`dashboard.toolchains.categories.${group.category}`)}
                        </h3>
                        <div className="grid gap-3 sm:grid-cols-2">
                          {group.items.map((tc) => {
                            const isBusy = busyToolchainId === tc.id;
                            return (
                              <article
                                key={tc.id}
                                className="fictil-surface-elevated flex flex-col justify-between gap-3 rounded-2xl p-4"
                              >
                                <div>
                                  <div className="flex items-start justify-between gap-2">
                                    <div className="min-w-0">
                                      <h4 className="truncate text-sm font-semibold">
                                        {tc.displayName}
                                      </h4>
                                      {tc.requiresLicenseAcceptance && (
                                        <span
                                          className="mt-1 inline-block rounded-md px-1.5 py-0.5 text-[10px] font-medium"
                                          style={{
                                            backgroundColor: "var(--fictil-amber-soft)",
                                            color: "var(--fictil-amber)",
                                          }}
                                        >
                                          {t("dashboard.toolchains.licenseRequiredBadge")}
                                        </span>
                                      )}
                                    </div>
                                    <span
                                      className="inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-semibold"
                                      style={
                                        tc.installed
                                          ? {
                                              backgroundColor: "var(--fictil-sage-soft)",
                                              color: "var(--fictil-sage)",
                                            }
                                          : {
                                              backgroundColor: "var(--fictil-surface-muted)",
                                              color: "var(--fictil-ink-muted)",
                                            }
                                      }
                                    >
                                      {tc.installed ? (
                                        <CheckIcon className="h-3 w-3" />
                                      ) : (
                                        <ClockIcon className="h-3 w-3" />
                                      )}
                                      {tc.installed
                                        ? t("dashboard.runtimes.installed")
                                        : t("dashboard.runtimes.notInstalled")}
                                    </span>
                                  </div>

                                  <dl className="mt-2.5 space-y-1 text-xs">
                                    <div className="flex justify-between gap-2">
                                      <dt style={{ color: "var(--fictil-ink-muted)" }}>
                                        {t("dashboard.runtimes.targetVersion")}
                                      </dt>
                                      <dd className="font-mono-tech font-medium">{tc.version}</dd>
                                    </div>
                                    <div className="flex justify-between gap-2">
                                      <dt style={{ color: "var(--fictil-ink-muted)" }}>
                                        {t("dashboard.toolchains.diskSize")}
                                      </dt>
                                      <dd className="font-mono-tech font-medium">
                                        {formatToolchainBytes(tc.diskBytes)}
                                        {tc.cacheBytes > 0 && (
                                          <span
                                            className="ml-1.5 text-[11px]"
                                            style={{ color: "var(--fictil-ink-muted)" }}
                                          >
                                            (+{formatToolchainBytes(tc.cacheBytes)}{" "}
                                            {t("dashboard.toolchains.cacheSuffix")})
                                          </span>
                                        )}
                                      </dd>
                                    </div>
                                  </dl>
                                </div>

                                <div className="space-y-2">
                                  <p
                                    className="font-mono-tech truncate rounded-lg px-2 py-1 text-[10px]"
                                    style={{
                                      backgroundColor: "var(--fictil-surface-muted)",
                                      color: "var(--fictil-ink-muted)",
                                    }}
                                    title={tc.binaryPath}
                                  >
                                    {tc.binaryPath}
                                  </p>
                                  {tc.installed ? (
                                    <button
                                      type="button"
                                      disabled={busyToolchainId !== null}
                                      onClick={() => void handleUninstallToolchain(tc)}
                                      className="inline-flex min-h-9 w-full items-center justify-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                                      style={{
                                        borderColor: "var(--fictil-border-strong)",
                                        backgroundColor: "var(--fictil-surface)",
                                        color: "var(--fictil-danger)",
                                      }}
                                    >
                                      {isBusy && (
                                        <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />
                                      )}
                                      <span>
                                        {isBusy
                                          ? t("dashboard.toolchains.uninstalling")
                                          : t("dashboard.toolchains.uninstall")}
                                      </span>
                                    </button>
                                  ) : (
                                    <button
                                      type="button"
                                      disabled={busyToolchainId !== null}
                                      onClick={() => void handleInstallToolchain(tc, false)}
                                      className="inline-flex min-h-9 w-full items-center justify-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                                      style={{
                                        backgroundColor: "var(--fictil-accent)",
                                        color: "var(--fictil-accent-ink)",
                                      }}
                                    >
                                      {isBusy ? (
                                        <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />
                                      ) : (
                                        <DownloadIcon className="h-3.5 w-3.5" />
                                      )}
                                      <span>
                                        {isBusy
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
                      </div>
                    ))}
                  </div>
                ) : (
                  <div className="grid gap-3 sm:grid-cols-2">
                    {runtimes.map((rt) => {
                      const isInstalling = installingRuntime === rt.kind;
                      return (
                        <article
                          key={rt.kind}
                          className="fictil-surface-elevated flex flex-col justify-between gap-3 rounded-2xl p-4"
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
                                        backgroundColor: "var(--fictil-sage-soft)",
                                        color: "var(--fictil-sage)",
                                      }
                                    : {
                                        backgroundColor: "var(--fictil-amber-soft)",
                                        color: "var(--fictil-amber)",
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
                                <dt style={{ color: "var(--fictil-ink-muted)" }}>
                                  {t("dashboard.runtimes.targetVersion")}
                                </dt>
                                <dd className="font-mono-tech font-medium">{rt.version}</dd>
                              </div>
                            </dl>
                          </div>

                          <div className="space-y-2">
                            <p
                              className="font-mono-tech truncate rounded-lg px-2 py-1 text-[10px]"
                              style={{
                                backgroundColor: "var(--fictil-surface-muted)",
                                color: "var(--fictil-ink-muted)",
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
                                  backgroundColor: "var(--fictil-accent)",
                                  color: "var(--fictil-accent-ink)",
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
                )}
              </section>

              <DiskSaverPanel
                usage={storageUsage}
                loading={storageLoading}
                error={storageError}
                onRefresh={onRefreshStorage}
                onCleaned={() => onRefreshStorage()}
              />

              {/* Proprietary Toolchain License Acceptance Modal (e.g. Microsoft MSVC + WinSDK) */}
              <StageOverlay
                open={licenseTarget !== null}
                variant="dialog"
                lightDismiss
                labelledBy={licenseDialogTitleId}
                initialFocusRef={licenseCancelBtnRef}
                onClose={() => {
                  setLicenseTarget(null);
                  setLicenseAgreed(false);
                }}
                panelStyle={{ maxWidth: "min(540px, 100%)" }}
              >
                {licenseTarget && (
                  <div className="space-y-4 p-5 sm:p-6">
                    <div className="flex items-start justify-between gap-3">
                      <div>
                        <h1 id={licenseDialogTitleId} className="text-base font-bold">
                          {t("dashboard.toolchains.licenseModal.title", {
                            name: licenseTarget.displayName,
                          })}
                        </h1>
                        <p
                          className="mt-1 text-xs leading-relaxed"
                          style={{ color: "var(--fictil-ink-muted)" }}
                        >
                          {currentLocale === "en"
                            ? (licenseTarget.licenseSummaryEn ??
                              t("dashboard.toolchains.licenseModal.defaultSummary"))
                            : (licenseTarget.licenseSummaryZh ??
                              t("dashboard.toolchains.licenseModal.defaultSummary"))}
                        </p>
                      </div>
                      <button
                        type="button"
                        aria-label={t("common.close")}
                        onClick={() => {
                          setLicenseTarget(null);
                          setLicenseAgreed(false);
                        }}
                        className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border"
                        style={{
                          borderColor: "var(--fictil-border)",
                          backgroundColor: "var(--fictil-surface-muted)",
                        }}
                      >
                        <CloseIcon className="h-4 w-4" />
                      </button>
                    </div>

                    {licenseTarget.licenseUrl && (
                      <div
                        className="rounded-xl border px-3.5 py-2.5 text-xs"
                        style={{
                          borderColor: "var(--fictil-border)",
                          backgroundColor: "var(--fictil-surface-muted)",
                        }}
                      >
                        <span
                          className="block font-semibold"
                          style={{ color: "var(--fictil-ink-muted)" }}
                        >
                          {t("dashboard.toolchains.licenseModal.officialTermsLabel")}
                        </span>
                        <span className="font-mono-tech mt-1 block break-all text-[11px]">
                          {licenseTarget.licenseUrl}
                        </span>
                      </div>
                    )}

                    <label
                      className="flex cursor-pointer items-start gap-2.5 rounded-xl border p-3 text-xs"
                      style={{
                        borderColor: "var(--fictil-border)",
                        backgroundColor: "var(--fictil-bg)",
                      }}
                    >
                      <input
                        type="checkbox"
                        checked={licenseAgreed}
                        onChange={(e) => setLicenseAgreed(e.target.checked)}
                        className="fictil-accent-check mt-0.5 h-4 w-4 shrink-0"
                      />
                      <span className="leading-relaxed">
                        {t("dashboard.toolchains.licenseModal.agreeCheckbox")}
                      </span>
                    </label>

                    <div className="flex items-center justify-end gap-2 pt-1">
                      <button
                        ref={licenseCancelBtnRef}
                        type="button"
                        onClick={() => {
                          setLicenseTarget(null);
                          setLicenseAgreed(false);
                        }}
                        className="min-h-9 rounded-xl border px-4 py-1.5 text-xs font-semibold"
                        style={{
                          borderColor: "var(--fictil-border-strong)",
                          backgroundColor: "var(--fictil-surface)",
                        }}
                      >
                        {t("common.cancel")}
                      </button>
                      <button
                        type="button"
                        disabled={!licenseAgreed || busyToolchainId !== null}
                        onClick={() => void handleInstallToolchain(licenseTarget, true)}
                        className="inline-flex min-h-9 items-center gap-1.5 rounded-xl px-4 py-1.5 text-xs font-semibold transition disabled:opacity-50"
                        style={{
                          backgroundColor: "var(--fictil-accent)",
                          color: "var(--fictil-accent-ink)",
                        }}
                      >
                        <DownloadIcon className="h-3.5 w-3.5" />
                        <span>{t("dashboard.toolchains.licenseModal.confirmInstall")}</span>
                      </button>
                    </div>
                  </div>
                )}
              </StageOverlay>
            </div>
          )}

          {/* Section 5: Advanced & Diagnostics */}
          {activeSection === "advanced" && (
            <div className="space-y-4">
              {/* 2-card diagnostic overview grid */}
              <div className="grid grid-cols-1 gap-3 lg:grid-cols-2">
                <section className="fictil-surface-elevated rounded-2xl p-4">
                  <div className="flex items-center justify-between gap-2">
                    <h2 className="text-sm font-semibold">{t("dashboard.daemonCardTitle")}</h2>
                    <span
                      className="inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-sage-soft)",
                        color: "var(--fictil-sage)",
                      }}
                    >
                      <CheckIcon className="h-3 w-3" />
                      {t("dashboard.statusRunning")}
                    </span>
                  </div>
                  <dl className="mt-3 grid grid-cols-2 gap-3 text-xs">
                    <div>
                      <dt style={{ color: "var(--fictil-ink-muted)" }}>{t("dashboard.pidLabel")}</dt>
                      <dd className="font-mono-tech mt-0.5 text-sm font-semibold">{status.pid}</dd>
                    </div>
                    <div>
                      <dt style={{ color: "var(--fictil-ink-muted)" }}>
                        {t("dashboard.clientsLabel")}
                      </dt>
                      <dd className="font-mono-tech mt-0.5 text-sm font-semibold">
                        {status.active_clients}
                      </dd>
                    </div>
                    <div>
                      <dt style={{ color: "var(--fictil-ink-muted)" }}>
                        {t("dashboard.runningAppsLabel")}
                      </dt>
                      <dd className="font-mono-tech mt-0.5 text-sm font-semibold">
                        {status.running_apps.length}
                      </dd>
                    </div>
                    <div>
                      <dt style={{ color: "var(--fictil-ink-muted)" }}>
                        {t("dashboard.prefs.idlePolicy")}
                      </dt>
                      <dd className="font-mono-tech mt-0.5 text-sm font-semibold">
                        {settings.idleExitSecs}
                        {t("dashboard.secondsUnit")}
                      </dd>
                    </div>
                  </dl>
                </section>

                <section className="fictil-surface-elevated rounded-2xl p-4">
                  <div className="flex items-center gap-2">
                    <GlobeIcon className="h-4 w-4 shrink-0" style={{ color: "var(--fictil-accent)" }} />
                    <h2 className="text-sm font-semibold">{t("dashboard.gatewayCardTitle")}</h2>
                  </div>
                  <dl className="mt-3 space-y-2 text-xs">
                    <div className="flex items-baseline justify-between gap-2">
                      <dt style={{ color: "var(--fictil-ink-muted)" }}>{t("dashboard.portLabel")}</dt>
                      <dd className="font-mono-tech text-sm font-semibold">
                        127.0.0.1:{status.gateway_port}
                      </dd>
                    </div>
                    <div>
                      <div className="flex items-center justify-between gap-2">
                        <dt style={{ color: "var(--fictil-ink-muted)" }}>{t("dashboard.pacLabel")}</dt>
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
                            color: copiedField === "pac" ? "var(--fictil-sage)" : "var(--fictil-accent)",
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
                        style={{ backgroundColor: "var(--fictil-surface-muted)" }}
                        title={status.pac_url}
                      >
                        {status.pac_url}
                      </dd>
                    </div>
                  </dl>
                </section>
              </div>

              {/* Optional FictilGuard System Network Shield Card */}
              <section className="fictil-surface-elevated rounded-2xl p-5">
                <div className="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
                  <div className="max-w-2xl">
                    <div className="flex flex-wrap items-center gap-2">
                      <ShieldKeyIcon
                        className="h-4 w-4 shrink-0"
                        style={{ color: "var(--fictil-accent)" }}
                      />
                      <h2 className="text-sm font-semibold">
                        {t("security.guard.title")}
                      </h2>
                      <span
                        className="inline-flex items-center rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                        style={
                          guardStatus?.pipeReachable
                            ? {
                                backgroundColor: "var(--fictil-sage-soft)",
                                color: "var(--fictil-sage)",
                              }
                            : {
                                backgroundColor: "var(--fictil-surface-muted)",
                                color: "var(--fictil-ink-muted)",
                              }
                        }
                      >
                        {guardStatus?.pipeReachable
                          ? t("security.guard.statusRunning")
                          : guardStatus?.installed
                            ? t("security.guard.statusInstalledStopped")
                            : t("security.guard.statusNotInstalled")}
                      </span>
                    </div>
                    <p
                      className="mt-1.5 text-xs leading-relaxed"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("security.guard.subtitle")}
                    </p>
                    {guardStatus?.pipeReachable && (
                      <p
                        className="font-mono-tech mt-1.5 text-[11px]"
                        style={{ color: "var(--fictil-sage)" }}
                      >
                        {t("security.guard.activeSummary", {
                          apps: guardStatus.activeApps,
                          filters: guardStatus.activeFilters,
                        })}
                      </p>
                    )}
                  </div>

                  <div className="flex shrink-0 items-center gap-2">
                    <button
                      type="button"
                      disabled={guardBusy}
                      aria-label={t("security.guard.refresh")}
                      onClick={() => void refreshGuardStatus()}
                      className="inline-flex h-9 w-9 items-center justify-center rounded-xl border disabled:opacity-60"
                      style={{
                        borderColor: "var(--fictil-border-strong)",
                        backgroundColor: "var(--fictil-surface)",
                      }}
                    >
                      <RefreshIcon className="h-4 w-4" />
                    </button>
                    <button
                      type="button"
                      disabled={guardBusy}
                      onClick={() =>
                        void handleToggleGuard(!guardStatus?.installed)
                      }
                      className="inline-flex min-h-9 items-center justify-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold transition disabled:opacity-60"
                      style={
                        guardStatus?.installed
                          ? {
                              border: "1px solid var(--fictil-border-strong)",
                              backgroundColor: "var(--fictil-surface)",
                              color: "var(--fictil-danger)",
                            }
                          : {
                              backgroundColor: "var(--fictil-accent)",
                              color: "var(--fictil-accent-ink)",
                            }
                      }
                    >
                      <span>
                        {guardBusy
                          ? guardStatus?.installed
                            ? t("security.guard.uninstalling")
                            : t("security.guard.installing")
                          : guardStatus?.installed
                            ? t("security.guard.uninstall")
                            : t("security.guard.install")}
                      </span>
                    </button>
                  </div>
                </div>
              </section>

              {/* Advanced Developer Mode (Host-Tool Mode Gate) */}
              <section className="fictil-surface-elevated rounded-2xl p-5">
                <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
                  <div className="max-w-2xl">
                    <h2 className="text-sm font-semibold">
                      {t("security.devMode.title")}
                    </h2>
                    <p
                      className="mt-1 text-xs leading-relaxed"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("security.devMode.subtitle")}
                    </p>
                  </div>
                  <label className="flex min-h-9 shrink-0 cursor-pointer items-center gap-2.5 text-xs font-semibold">
                    <input
                      type="checkbox"
                      checked={Boolean(effectiveSettings.advancedDeveloperMode)}
                      aria-busy={isPrefPending("advancedDeveloperMode") || undefined}
                      onChange={(e) =>
                        handleAdvancedDevModeToggle(e.target.checked)
                      }
                      className="fictil-switch"
                      {...SWITCH_ATTRS}
                    />
                    <span>{t("security.devMode.toggleLabel")}</span>
                  </label>
                </div>
                <p
                  className="mt-2.5 rounded-xl border px-3 py-2 text-[11px] leading-relaxed"
                  style={{
                    borderColor: "var(--fictil-border)",
                    backgroundColor: "var(--fictil-surface-muted)",
                    color: "var(--fictil-ink-muted)",
                  }}
                >
                  {t("security.devMode.warningNote")}
                </p>
              </section>

              {/* Sandbox Self-Check Card */}
              <section
                className="fictil-surface-elevated rounded-2xl border-l-4 p-5"
                style={{ borderLeftColor: "var(--fictil-accent)" }}
              >
                <div className="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
                  <div className="max-w-2xl">
                    <span
                      className="inline-block rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-accent-soft)",
                        color: "var(--fictil-accent)",
                      }}
                    >
                      {t("dashboard.verifyCard.badge")}
                    </span>
                    <h2 className="mt-1.5 text-sm font-semibold">
                      {t("dashboard.verifyCard.title")}
                    </h2>
                    <p
                      className="mt-1 text-xs leading-relaxed"
                      style={{ color: "var(--fictil-ink-muted)" }}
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
                      borderColor: "var(--fictil-accent)",
                      backgroundColor: "var(--fictil-surface)",
                      color: "var(--fictil-accent)",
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
                      backgroundColor: "var(--fictil-sage-soft)",
                      borderColor: "var(--fictil-sage)",
                    }}
                  >
                    <div
                      className="flex items-center gap-1.5 font-semibold"
                      style={{ color: "var(--fictil-sage)" }}
                    >
                      <CheckIcon className="h-4 w-4" />
                      <span>{t("dashboard.verifyCard.launchedTitle")}</span>
                    </div>
                    <dl className="mt-2 grid gap-2 sm:grid-cols-3">
                      <div>
                        <dt style={{ color: "var(--fictil-ink-muted)" }}>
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
                        <dt style={{ color: "var(--fictil-ink-muted)" }}>
                          {t("dashboard.verifyCard.runnerPidLabel")}
                        </dt>
                        <dd className="font-mono-tech mt-0.5 font-semibold">
                          {launchDemoResult.runner_pid}
                        </dd>
                      </div>
                      <div>
                        <dt style={{ color: "var(--fictil-ink-muted)" }}>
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
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("dashboard.verifyCard.relaunchHint")}
                    </p>
                  </div>
                )}
              </section>
            </div>
          )}

          {/* Section 6: About & Updates */}
          {activeSection === "about" && (
            <AboutSettingsSection
              appMeta={appMeta}
              updateState={updateState}
              settings={settings}
              status={status}
              runtimes={runtimes}
              appCount={appCount}
              runningAppCount={status.running_apps.length}
              onSettingsChange={onSettingsChange}
              onUpdateStateChange={onUpdateStateChange}
            />
          )}
        </div>
      </div>
    </div>
  );
}
