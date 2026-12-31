import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { AiSettingsModal } from "../components/AiSettingsModal";
import { AppSecretsModal } from "../components/AppSecretsModal";
import { DiskSaverPanel } from "../components/DiskSaverPanel";
import {
  AlertIcon,
  CheckIcon,
  ChevronDownIcon,
  ClockIcon,
  CloseIcon,
  CopyIcon,
  DownloadIcon,
  FolderIcon,
  GlobeIcon,
  HardDriveIcon,
  LaunchIcon,
  PackageIcon,
  PlayIcon,
  PlusIcon,
  RefreshIcon,
  SettingsIcon,
  ShieldKeyIcon,
  ShortcutIcon,
  SparkIcon,
  StopIcon,
  TerminalIcon,
  TrashIcon,
} from "../components/Icons";
import { ImportModal } from "../components/ImportModal";
import { InstallAppModal } from "../components/InstallAppModal";
import { OnboardingDrawer } from "../components/OnboardingDrawer";
import { UninstallAppDialog } from "../components/UninstallAppDialog";
import {
  bindDialogLightDismiss,
  cancelOnboarding,
  ensureRuntime,
  extractErrorMessage,
  formatBytes,
  getAppLogs,
  getDaemonStatus,
  getPillState,
  getStorageUsage,
  getThemeTokens,
  isTerminalOnboardingPhase,
  launchApp,
  launchM0DemoWindow,
  listApps,
  openCompanionWindow,
  pickFolder,
  refreshWallpaperTheme,
  retryOnboarding,
  saveSettings,
  setAutostart,
  stopApp,
  takePendingStudioAction,
} from "../lib/kilnApi";
import type {
  AppRecord,
  AppStorageEntry,
  DaemonStatus,
  ImportSourceType,
  InstallAppResult,
  LaunchDemoResult,
  MirrorPreset,
  OnboardingJobSnapshot,
  OnboardingPhase,
  PillStateSnapshot,
  RuntimeKind,
  RuntimeStatus,
  SecretRequirement,
  Settings,
  StorageBreakdown,
  ThemeMode,
  ThemeTokensResponse,
  UninstallAppResult,
  UpdateShortcutsResult,
} from "../lib/kilnApi";
import { EVENT_THEME_UPDATED, PILL_HOTKEY_PRESETS } from "../lib/theme";

interface StudioDashboardProps {
  status: DaemonStatus;
  settings: Settings;
  runtimes: RuntimeStatus[];
  refreshing: boolean;
  onRefresh: () => void;
  onStatusChange: (next: DaemonStatus) => void;
  onSettingsChange: (next: Settings) => void;
}

interface SecretsModalTarget {
  appId: string;
  appName?: string;
  jobId?: string;
  pendingSecrets?: SecretRequirement[];
}

interface InstallModalTarget {
  app: AppRecord;
  mode: "install" | "shortcuts";
}

export function StudioDashboard({
  status,
  settings,
  runtimes,
  refreshing,
  onRefresh,
  onStatusChange,
  onSettingsChange,
}: StudioDashboardProps) {
  const { t } = useTranslation();

  // App Library state
  const [apps, setApps] = useState<AppRecord[]>([]);
  const [appsLoading, setAppsLoading] = useState(true);
  const [appOrigins, setAppOrigins] = useState<Record<string, string>>({});
  const [activeJobsByApp, setActiveJobsByApp] = useState<Record<string, string>>({});
  const [lastJobsByApp, setLastJobsByApp] = useState<
    Record<string, { jobId: string; phase: OnboardingPhase["phase"] }>
  >({});
  const [busyAppId, setBusyAppId] = useState<string | null>(null);
  const [installTarget, setInstallTarget] = useState<InstallModalTarget | null>(null);
  const [uninstallTarget, setUninstallTarget] = useState<AppRecord | null>(null);

  // Storage & Disk Saver state
  const [storageUsage, setStorageUsage] = useState<StorageBreakdown | null>(null);
  const [storageLoading, setStorageLoading] = useState(true);
  const [storageError, setStorageError] = useState<string | null>(null);
  const storageSeqRef = useRef(0);
  const mountedRef = useRef(true);

  // Overlays state
  const [importOpen, setImportOpen] = useState(false);
  const [importInitialTab, setImportInitialTab] = useState<ImportSourceType | undefined>(
    undefined,
  );
  const [aiSettingsOpen, setAiSettingsOpen] = useState(false);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [drawerJobId, setDrawerJobId] = useState<string | null>(null);
  const [drawerAppId, setDrawerAppId] = useState<string | null>(null);
  const [secretsTarget, setSecretsTarget] = useState<SecretsModalTarget | null>(null);

  // M5 desktop appearance & Kiln Pill state
  const [themePreview, setThemePreview] = useState<ThemeTokensResponse | null>(null);
  const [refreshingWallpaper, setRefreshingWallpaper] = useState(false);
  const [pillState, setPillState] = useState<PillStateSnapshot | null>(null);
  const diagnosticsDetailsRef = useRef<HTMLDetailsElement | null>(null);
  const desktopAppearanceRef = useRef<HTMLElement | null>(null);

  // Logs modal state
  const [logsTarget, setLogsTarget] = useState<AppRecord | null>(null);
  const [logLines, setLogLines] = useState<string[]>([]);
  const [logsLoading, setLogsLoading] = useState(false);
  const [logsError, setLogsError] = useState<string | null>(null);
  const logsDialogRef = useRef<HTMLDialogElement | null>(null);
  const logsTitleRef = useRef<HTMLHeadingElement | null>(null);
  const logsEndRef = useRef<HTMLDivElement | null>(null);
  const logsTitleId = useId();

  // Diagnostics / M0 state
  const [launchingDemo, setLaunchingDemo] = useState(false);
  const [launchDemoResult, setLaunchDemoResult] = useState<LaunchDemoResult | null>(null);
  const [installingRuntime, setInstallingRuntime] = useState<RuntimeKind | null>(null);
  const [savingPrefs, setSavingPrefs] = useState(false);
  const [downloadDirDraft, setDownloadDirDraft] = useState(settings.downloadDir ?? "");
  const [copiedField, setCopiedField] = useState<"root" | "pac" | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  useEffect(() => {
    setDownloadDirDraft(settings.downloadDir ?? "");
  }, [settings.downloadDir]);

  const runningAppSet = new Set(status.running_apps);

  const storageByApp = useMemo(() => {
    const map = new Map<string, AppStorageEntry>();
    for (const entry of storageUsage?.per_app_bytes ?? []) {
      map.set(entry.app_id, entry);
    }
    return map;
  }, [storageUsage]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const refreshApps = useCallback(async () => {
    try {
      const list = await listApps();
      if (!mountedRef.current) return;
      setApps(list);
    } catch (err) {
      if (!mountedRef.current) return;
      setActionError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) {
        setAppsLoading(false);
      }
    }
  }, []);

  const refreshStorage = useCallback(async () => {
    const seq = ++storageSeqRef.current;
    setStorageLoading(true);
    setStorageError(null);
    try {
      const next = await getStorageUsage();
      if (!mountedRef.current || storageSeqRef.current !== seq) return;
      setStorageUsage(next);
    } catch (err) {
      if (!mountedRef.current || storageSeqRef.current !== seq) return;
      setStorageError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current && storageSeqRef.current === seq) {
        setStorageLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    void refreshApps();
    void refreshStorage();
  }, [refreshApps, refreshStorage]);

  const applyStudioAction = useCallback((action: string | null | undefined) => {
    if (!action) return;
    if (action === "open-recipes") {
      setImportInitialTab("recipe");
      setImportOpen(true);
    } else if (action === "open-import") {
      setImportInitialTab("git");
      setImportOpen(true);
    } else if (action === "open-settings") {
      if (diagnosticsDetailsRef.current) {
        diagnosticsDetailsRef.current.open = true;
      }
      const reduced =
        typeof window.matchMedia === "function" &&
        window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      window.requestAnimationFrame(() => {
        desktopAppearanceRef.current?.scrollIntoView({
          behavior: reduced ? "auto" : "smooth",
          block: "start",
        });
      });
    }
  }, []);

  // Subscribe to M5 desktop events and consume cold-start pending Studio action.
  useEffect(() => {
    let active = true;
    const unlisteners: Array<() => void> = [];

    void getThemeTokens()
      .then((res) => {
        if (active) setThemePreview(res);
      })
      .catch(() => {});

    void getPillState()
      .then((snapshot) => {
        if (active) setPillState(snapshot);
      })
      .catch(() => {});

    void takePendingStudioAction()
      .then((action) => {
        if (active && action) {
          applyStudioAction(action);
        }
      })
      .catch(() => {});

    const register = <T,>(eventName: string, handler: (payload: T) => void) => {
      void listen<T>(eventName, (event) => {
        if (active && event.payload !== undefined) {
          handler(event.payload);
        }
      })
        .then((fn) => {
          if (!active) fn();
          else unlisteners.push(fn);
        })
        .catch(() => {});
    };

    register<ThemeTokensResponse>(EVENT_THEME_UPDATED, (payload) => {
      setThemePreview(payload);
    });
    register<PillStateSnapshot>("kiln://pill-state", (payload) => {
      setPillState(payload);
    });
    register<Settings>("kiln://settings-updated", (payload) => {
      onSettingsChange(payload);
    });
    register<{ action?: string }>("kiln://studio-action", (payload) => {
      applyStudioAction(payload?.action);
    });

    return () => {
      active = false;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, [applyStudioAction, onSettingsChange]);

  // Poll daemon status & app list while any app is running or has an active onboarding job.
  const shouldPoll =
    status.running_apps.length > 0 || Object.keys(activeJobsByApp).length > 0;

  useEffect(() => {
    if (!shouldPoll) return;
    let active = true;
    const timer = window.setInterval(() => {
      void getDaemonStatus()
        .then((next) => {
          if (active) onStatusChange(next);
        })
        .catch(() => {
          // Ignore transient poll error; user can click Refresh.
        });
      void listApps()
        .then((list) => {
          if (!active) return;
          setApps(list);
          setActiveJobsByApp((prev) => {
            const importingIds = new Set(
              list.filter((app) => app.state === "importing").map((app) => app.id),
            );
            let changed = false;
            const next: Record<string, string> = {};
            for (const [id, jid] of Object.entries(prev)) {
              if (importingIds.has(id)) {
                next[id] = jid;
              } else {
                changed = true;
              }
            }
            return changed ? next : prev;
          });
        })
        .catch(() => {
          // Ignore transient poll error.
        });
    }, 2000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [shouldPoll, onStatusChange]);

  // Logs native dialog lifecycle
  useEffect(() => {
    const dialog = logsDialogRef.current;
    if (!dialog) return;
    if (logsTarget) {
      if (!dialog.open) {
        dialog.showModal();
        logsTitleRef.current?.focus({ preventScroll: true });
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [logsTarget]);

  useEffect(() => {
    const dialog = logsDialogRef.current;
    if (!dialog) return;
    const onDialogClose = () => {
      dialog.returnValue = "";
      if (logsTarget) setLogsTarget(null);
    };
    dialog.addEventListener("close", onDialogClose);
    const cleanup = bindDialogLightDismiss(dialog, () => dialog.close());
    return () => {
      dialog.removeEventListener("close", onDialogClose);
      cleanup?.();
    };
  }, [logsTarget]);

  useEffect(() => {
    if (logsTarget && logLines.length > 0) {
      logsEndRef.current?.scrollIntoView({ block: "end" });
    }
  }, [logsTarget, logLines.length]);

  const loadAppLogs = useCallback(async (appId: string) => {
    setLogsLoading(true);
    setLogsError(null);
    try {
      const lines = await getAppLogs(appId, 250);
      setLogLines(lines);
    } catch (err) {
      setLogsError(extractErrorMessage(err));
    } finally {
      setLogsLoading(false);
    }
  }, []);

  function handleOpenLogs(app: AppRecord) {
    setLogLines([]);
    setLogsError(null);
    setLogsTarget(app);
    void loadAppLogs(app.id);
  }

  function handleRefreshAll() {
    setActionError(null);
    onRefresh();
    void refreshApps();
    void refreshStorage();
  }

  function handleImported(jobId: string, appId: string) {
    setActiveJobsByApp((prev) => ({ ...prev, [appId]: jobId }));
    setLastJobsByApp((prev) => {
      if (!(appId in prev)) return prev;
      const copy = { ...prev };
      delete copy[appId];
      return copy;
    });
    setDrawerJobId(jobId);
    setDrawerAppId(appId);
    setDrawerOpen(true);
    void refreshApps();
  }

  async function handleRetryOnboarding(appId: string) {
    setActionError(null);
    setBusyAppId(appId);
    try {
      const res = await retryOnboarding(appId);
      handleImported(res.job_id, res.app_id);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setBusyAppId(null);
    }
  }

  const handleOnboardingUpdated = useCallback((snapshot: OnboardingJobSnapshot) => {
    if (snapshot.origin) {
      const origin = snapshot.origin;
      setAppOrigins((prev) =>
        prev[snapshot.app_id] === origin ? prev : { ...prev, [snapshot.app_id]: origin },
      );
    }
    if (isTerminalOnboardingPhase(snapshot.phase.phase)) {
      setActiveJobsByApp((prev) => {
        if (!(snapshot.app_id in prev)) return prev;
        const copy = { ...prev };
        delete copy[snapshot.app_id];
        return copy;
      });
      setLastJobsByApp((prev) => ({
        ...prev,
        [snapshot.app_id]: { jobId: snapshot.job_id, phase: snapshot.phase.phase },
      }));
    }
  }, []);

  const handleOnboardingCompleted = useCallback(
    (snapshot: OnboardingJobSnapshot) => {
      setActiveJobsByApp((prev) => {
        if (!(snapshot.app_id in prev)) return prev;
        const copy = { ...prev };
        delete copy[snapshot.app_id];
        return copy;
      });
      setLastJobsByApp((prev) => ({
        ...prev,
        [snapshot.app_id]: { jobId: snapshot.job_id, phase: snapshot.phase.phase },
      }));
      if (snapshot.origin) {
        const origin = snapshot.origin;
        setAppOrigins((prev) => ({ ...prev, [snapshot.app_id]: origin }));
      }
      void refreshApps();
      void refreshStorage();
      void getDaemonStatus()
        .then((next) => onStatusChange(next))
        .catch(() => {});
    },
    [onStatusChange, refreshApps, refreshStorage],
  );

  async function handleLaunchApp(app: AppRecord) {
    setActionError(null);
    setBusyAppId(app.id);
    try {
      const res = await launchApp(app.id, true);
      if (res.origin) {
        const origin = res.origin;
        setAppOrigins((prev) => ({ ...prev, [app.id]: origin }));
      }
      const nextStatus = await getDaemonStatus();
      onStatusChange(nextStatus);
      await refreshApps();
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setBusyAppId(null);
    }
  }

  async function handleStopApp(app: AppRecord) {
    setActionError(null);
    setBusyAppId(app.id);
    try {
      await stopApp(app.id);
      const nextStatus = await getDaemonStatus();
      onStatusChange(nextStatus);
      await refreshApps();
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setBusyAppId(null);
    }
  }

  async function handleOpenCompanion(app: AppRecord) {
    setActionError(null);
    setBusyAppId(app.id);
    try {
      await openCompanionWindow(app.id);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setBusyAppId(null);
    }
  }

  const handleInstalled = useCallback(
    (result: InstallAppResult) => {
      setApps((prev) =>
        prev.map((item) => (item.id === result.app.id ? result.app : item)),
      );
      void refreshApps();
      void refreshStorage();
    },
    [refreshApps, refreshStorage],
  );

  const handleShortcutsUpdated = useCallback(
    (result: UpdateShortcutsResult) => {
      setApps((prev) =>
        prev.map((item) => (item.id === result.app.id ? result.app : item)),
      );
      void refreshApps();
    },
    [refreshApps],
  );

  const handleUninstalled = useCallback(
    (result: UninstallAppResult) => {
      const removedId = result.app_id;
      setApps((prev) => prev.filter((item) => item.id !== removedId));
      setActiveJobsByApp((prev) => {
        if (!(removedId in prev)) return prev;
        const copy = { ...prev };
        delete copy[removedId];
        return copy;
      });
      setLastJobsByApp((prev) => {
        if (!(removedId in prev)) return prev;
        const copy = { ...prev };
        delete copy[removedId];
        return copy;
      });
      setAppOrigins((prev) => {
        if (!(removedId in prev)) return prev;
        const copy = { ...prev };
        delete copy[removedId];
        return copy;
      });
      void getDaemonStatus()
        .then((next) => {
          if (mountedRef.current) onStatusChange(next);
        })
        .catch(() => {});
      void refreshApps();
      void refreshStorage();
    },
    [onStatusChange, refreshApps, refreshStorage],
  );

  async function handleInstallRuntime(kind: RuntimeKind) {
    setActionError(null);
    setInstallingRuntime(kind);
    try {
      await ensureRuntime(kind);
      onRefresh();
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setInstallingRuntime(null);
    }
  }

  async function handleLaunchDemo() {
    setActionError(null);
    setLaunchingDemo(true);
    try {
      const result = await launchM0DemoWindow();
      setLaunchDemoResult(result);
      onRefresh();
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setLaunchingDemo(false);
    }
  }

  async function handleMirrorChange(preset: MirrorPreset) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ mirrorPreset: preset });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleProxyToggle(checked: boolean) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ inheritSystemProxy: checked });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleBorderVisibleToggle(checked: boolean) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ borderVisible: checked });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleBorderWidthChange(widthPx: 1 | 2) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ borderWidthPx: widthPx });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleSaveDownloadDir(rawDir: string | null) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const trimmed = rawDir?.trim() ?? "";
      const next = await saveSettings({ downloadDir: trimmed ? trimmed : null });
      onSettingsChange(next);
      setDownloadDirDraft(next.downloadDir ?? "");
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handlePickDownloadDir() {
    setActionError(null);
    try {
      const picked = await pickFolder(downloadDirDraft.trim() || settings.downloadDir);
      if (picked) {
        setDownloadDirDraft(picked);
        await handleSaveDownloadDir(picked);
      }
    } catch (err) {
      setActionError(extractErrorMessage(err));
    }
  }

  async function handleThemeModeChange(mode: ThemeMode) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ themeMode: mode });
      onSettingsChange(next);
      const latestTokens = await getThemeTokens().catch(() => null);
      if (latestTokens && mountedRef.current) {
        setThemePreview(latestTokens);
      }
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleRefreshWallpaperTheme() {
    setActionError(null);
    setRefreshingWallpaper(true);
    try {
      const res = await refreshWallpaperTheme();
      if (mountedRef.current) {
        setThemePreview(res);
      }
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) {
        setRefreshingWallpaper(false);
      }
    }
  }

  async function handlePillEnabledToggle(checked: boolean) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ pillEnabled: checked });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handlePillAutoHideToggle(checked: boolean) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ pillAutoHide: checked });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleAutostartToggle(checked: boolean) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await setAutostart(checked);
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleAutoTileToggle(checked: boolean) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ autoTileCompanion: checked });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handlePillHotkeyPreset(preset: string) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ pillHotkey: preset });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleCopy(value: string, field: "root" | "pac") {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedField(field);
      window.setTimeout(() => {
        setCopiedField((cur) => (cur === field ? null : cur));
      }, 1600);
    } catch {
      // Clipboard may be unavailable outside secure contexts.
    }
  }

  return (
    <div className="mx-auto max-w-5xl space-y-6 px-5 py-7 sm:py-9">
      {/* Studio Workspace Header */}
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <span
            className="inline-flex items-center gap-1.5 rounded-full px-3 py-1 text-xs font-semibold"
            style={{
              backgroundColor: "var(--kiln-sage-soft)",
              color: "var(--kiln-sage)",
            }}
          >
            <CheckIcon className="h-3.5 w-3.5" />
            <span>{t("dashboard.eyebrow")}</span>
          </span>
          <h1 className="mt-2.5 text-2xl font-bold tracking-tight sm:text-3xl">
            {t("dashboard.title")}
          </h1>
          <p className="mt-1 max-w-xl text-sm" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("dashboard.subtitle")}
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => setAiSettingsOpen(true)}
            className="inline-flex min-h-10 items-center gap-1.5 rounded-xl border px-3.5 py-2 text-sm font-medium transition"
            style={{
              borderColor: "var(--kiln-border-strong)",
              backgroundColor: "var(--kiln-surface)",
            }}
          >
            <SettingsIcon className="h-4 w-4" />
            <span>{t("dashboard.aiSettingsCta")}</span>
          </button>

          <button
            type="button"
            onClick={handleRefreshAll}
            disabled={refreshing}
            className="inline-flex min-h-10 items-center gap-1.5 rounded-xl border px-3.5 py-2 text-sm font-medium transition disabled:opacity-60"
            style={{
              borderColor: "var(--kiln-border-strong)",
              backgroundColor: "var(--kiln-surface)",
            }}
          >
            <RefreshIcon className={`h-4 w-4 ${refreshing ? "animate-spin" : ""}`} />
            <span>{refreshing ? t("common.refreshing") : t("common.refresh")}</span>
          </button>

          <button
            type="button"
            onClick={() => setImportOpen(true)}
            className="inline-flex min-h-10 items-center gap-1.5 rounded-xl px-4 py-2 text-sm font-semibold transition"
            style={{
              backgroundColor: "var(--kiln-accent)",
              color: "var(--kiln-accent-ink)",
            }}
          >
            <PlusIcon className="h-4 w-4" />
            <span>{t("dashboard.importCta")}</span>
          </button>
        </div>
      </div>

      {actionError && (
        <div
          role="alert"
          className="flex items-start gap-2.5 rounded-xl border px-4 py-3 text-sm"
          style={{
            backgroundColor: "var(--kiln-danger-soft)",
            borderColor: "var(--kiln-danger)",
            color: "var(--kiln-danger)",
          }}
        >
          <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
          <span className="min-w-0 flex-1 break-words">
            {t("common.errorPrefix")}: {actionError}
          </span>
          <button
            type="button"
            aria-label={t("common.close")}
            onClick={() => setActionError(null)}
            className="shrink-0 rounded-lg p-0.5"
          >
            <CloseIcon className="h-4 w-4" />
          </button>
        </div>
      )}

      {/* Primary Section: App Library */}
      <section className="space-y-4" aria-labelledby="app-library-heading">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 id="app-library-heading" className="text-lg font-semibold">
            {t("apps.sectionTitle")}
          </h2>
          <div className="flex flex-wrap items-center gap-2">
            {storageUsage && (
              <span
                className="font-mono-tech inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-xs font-medium"
                style={{
                  backgroundColor: "var(--kiln-surface-muted)",
                  color: "var(--kiln-ink-muted)",
                }}
              >
                <HardDriveIcon className="h-3.5 w-3.5 shrink-0" />
                <span>
                  {t("diskSaver.totalBadge", {
                    size: formatBytes(storageUsage.total_bytes),
                  })}
                </span>
              </span>
            )}
            <span
              className="rounded-full px-2.5 py-0.5 text-xs font-medium"
              style={{
                backgroundColor: "var(--kiln-surface-muted)",
                color: "var(--kiln-ink-muted)",
              }}
            >
              {t("apps.countLabel", { count: apps.length })}
            </span>
          </div>
        </div>

        {appsLoading ? (
          <div className="kiln-card flex items-center justify-center gap-2.5 rounded-2xl p-10 text-sm" style={{ color: "var(--kiln-ink-muted)" }}>
            <RefreshIcon className="h-4 w-4 animate-spin" style={{ color: "var(--kiln-accent)" }} />
            <span>{t("common.loading")}</span>
          </div>
        ) : apps.length === 0 ? (
          <div className="kiln-card flex flex-col items-center justify-center rounded-2xl px-6 py-12 text-center">
            <div
              className="flex h-12 w-12 items-center justify-center rounded-2xl"
              style={{
                backgroundColor: "var(--kiln-accent-soft)",
                color: "var(--kiln-accent)",
              }}
            >
              <PlusIcon className="h-6 w-6" />
            </div>
            <h3 className="mt-4 text-base font-semibold">{t("apps.emptyTitle")}</h3>
            <p className="mt-1.5 max-w-md text-sm" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("apps.emptyBody")}
            </p>
            <button
              type="button"
              onClick={() => setImportOpen(true)}
              className="mt-5 inline-flex min-h-11 items-center gap-2 rounded-xl px-5 py-2.5 text-sm font-semibold transition"
              style={{
                backgroundColor: "var(--kiln-accent)",
                color: "var(--kiln-accent-ink)",
              }}
            >
              <PlusIcon className="h-4 w-4" />
              <span>{t("apps.emptyCta")}</span>
            </button>
          </div>
        ) : (
          <div className="grid gap-4 md:grid-cols-2">
            {apps.map((app) => {
              const isRunning = runningAppSet.has(app.id);
              const isBusy = busyAppId === app.id;
              const isUninstalling = app.state === "uninstalling";
              const activeJobId = activeJobsByApp[app.id];
              const lastJob = lastJobsByApp[app.id];
              const viewJobId = activeJobId ?? lastJob?.jobId;
              const origin = appOrigins[app.id];
              const appStorage = storageByApp.get(app.id);
              const importingBadgeKey =
                app.state === "importing"
                  ? activeJobId
                    ? "importing"
                    : lastJob &&
                        (lastJob.phase === "unsupported" ||
                          lastJob.phase === "failed" ||
                          lastJob.phase === "cancelled")
                      ? lastJob.phase
                      : "incomplete"
                  : app.state;
              const stateBadgeLabel =
                app.state === "installed" && app.installedTag
                  ? `${t("apps.state.installed")} · ${app.installedTag}`
                  : app.state === "importing"
                    ? importingBadgeKey === "importing"
                      ? t("apps.state.importing")
                      : t(`apps.status.${importingBadgeKey}`)
                    : t(`apps.state.${app.state}`);
              const importingBadgeStyle =
                app.state === "installed"
                  ? {
                      backgroundColor: "var(--kiln-sage-soft)",
                      color: "var(--kiln-sage)",
                    }
                  : importingBadgeKey === "importing" || app.state === "uninstalling"
                    ? {
                        backgroundColor: "var(--kiln-amber-soft)",
                        color: "var(--kiln-amber)",
                      }
                    : importingBadgeKey === "unsupported" || importingBadgeKey === "failed"
                      ? {
                          backgroundColor: "var(--kiln-danger-soft)",
                          color: "var(--kiln-danger)",
                        }
                      : importingBadgeKey === "cancelled" || importingBadgeKey === "incomplete"
                        ? {
                            backgroundColor: "var(--kiln-surface-muted)",
                            color: "var(--kiln-ink-muted)",
                          }
                        : {
                            backgroundColor: "var(--kiln-accent-soft)",
                            color: "var(--kiln-accent)",
                          };

              return (
                <article
                  key={app.id}
                  className="kiln-card flex flex-col justify-between gap-4 rounded-2xl p-5"
                >
                  <div className="space-y-3">
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="min-w-0">
                        <h3 className="truncate text-base font-bold tracking-tight">
                          {app.name}
                        </h3>
                        <p
                          className="font-mono-tech mt-0.5 text-[11px]"
                          style={{ color: "var(--kiln-ink-muted)" }}
                        >
                          {t("apps.appIdLabel")}: {app.id}
                        </p>
                      </div>

                      <div className="flex flex-wrap items-center gap-1.5">
                        {app.state !== "importing" && (
                          <span
                            className="rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                            style={{
                              backgroundColor: "var(--kiln-surface-muted)",
                              color: "var(--kiln-ink-muted)",
                            }}
                          >
                            {t(`apps.kind.${app.kind}`)}
                          </span>
                        )}

                        <span
                          className="rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                          style={importingBadgeStyle}
                        >
                          {stateBadgeLabel}
                        </span>

                        {app.shortcutPaths.length > 0 && (
                          <span
                            className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-medium"
                            style={{
                              backgroundColor: "var(--kiln-surface-muted)",
                              color: "var(--kiln-ink-muted)",
                            }}
                          >
                            <ShortcutIcon className="h-3 w-3 shrink-0" />
                            <span>
                              {t("apps.shortcutCount", {
                                count: app.shortcutPaths.length,
                              })}
                            </span>
                          </span>
                        )}

                        {appStorage && (
                          <span
                            className="font-mono-tech inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-medium"
                            style={{
                              backgroundColor: "var(--kiln-surface-muted)",
                              color: "var(--kiln-ink-muted)",
                            }}
                          >
                            <span>
                              {t("apps.storageLabel", {
                                size: formatBytes(appStorage.total_bytes),
                              })}
                            </span>
                          </span>
                        )}

                        {isRunning && (
                          <span
                            className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                            style={{
                              backgroundColor: "var(--kiln-sage-soft)",
                              color: "var(--kiln-sage)",
                            }}
                          >
                            <CheckIcon className="h-3 w-3" />
                            <span>{t("apps.status.running")}</span>
                          </span>
                        )}
                      </div>
                    </div>

                    {origin && (
                      <p
                        className="font-mono-tech truncate rounded-lg px-2.5 py-1.5 text-[11px]"
                        style={{
                          backgroundColor: "var(--kiln-surface-muted)",
                          color: "var(--kiln-ink-muted)",
                        }}
                        title={origin}
                      >
                        {t("apps.originLabel")}: {origin}
                      </p>
                    )}
                  </div>

                  {/* Card Actions */}
                  <div className="border-t pt-3.5" style={{ borderColor: "var(--kiln-border)" }}>
                    <div className="flex flex-wrap items-center gap-2">
                      {app.state === "importing" && !activeJobId && (
                        <button
                          type="button"
                          disabled={isBusy}
                          onClick={() => void handleRetryOnboarding(app.id)}
                          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={{
                            backgroundColor: "var(--kiln-accent)",
                            color: "var(--kiln-accent-ink)",
                          }}
                        >
                          <RefreshIcon className={`h-3.5 w-3.5 ${isBusy ? "motion-safe:animate-spin" : ""}`} />
                          <span>
                            {isBusy
                              ? t("apps.actions.retryingOnboarding")
                              : t("apps.actions.retryOnboarding")}
                          </span>
                        </button>
                      )}

                      {viewJobId && app.state === "importing" && (
                        <button
                          type="button"
                          onClick={() => {
                            setDrawerJobId(viewJobId);
                            setDrawerAppId(app.id);
                            setDrawerOpen(true);
                          }}
                          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold"
                          style={
                            activeJobId
                              ? {
                                  backgroundColor: "var(--kiln-accent)",
                                  borderColor: "var(--kiln-accent)",
                                  color: "var(--kiln-accent-ink)",
                                }
                              : {
                                  backgroundColor: "var(--kiln-surface-muted)",
                                  borderColor: "var(--kiln-border)",
                                  color: "var(--kiln-ink)",
                                }
                          }
                        >
                          <RefreshIcon className="h-3.5 w-3.5" />
                          <span>{t("apps.actions.progress")}</span>
                        </button>
                      )}

                      {app.state !== "importing" && !isUninstalling && !isRunning && (
                        <button
                          type="button"
                          disabled={isBusy}
                          onClick={() => void handleLaunchApp(app)}
                          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={{
                            backgroundColor: "var(--kiln-accent)",
                            color: "var(--kiln-accent-ink)",
                          }}
                        >
                          <PlayIcon className="h-3.5 w-3.5" />
                          <span>
                            {isBusy ? t("apps.actions.launching") : t("apps.actions.launch")}
                          </span>
                        </button>
                      )}

                      {app.state === "draft" && (
                        <button
                          type="button"
                          disabled={isBusy}
                          onClick={() => setInstallTarget({ app, mode: "install" })}
                          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={{
                            borderColor: "var(--kiln-accent)",
                            backgroundColor: "var(--kiln-accent-soft)",
                            color: "var(--kiln-accent)",
                          }}
                        >
                          <PackageIcon className="h-3.5 w-3.5" />
                          <span>{t("apps.actions.install")}</span>
                        </button>
                      )}

                      {app.state === "installed" && (
                        <button
                          type="button"
                          disabled={isBusy}
                          onClick={() => setInstallTarget({ app, mode: "shortcuts" })}
                          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition disabled:opacity-60"
                          style={{
                            borderColor: "var(--kiln-border-strong)",
                            backgroundColor: "var(--kiln-surface)",
                          }}
                        >
                          <ShortcutIcon className="h-3.5 w-3.5" />
                          <span>{t("apps.actions.shortcuts")}</span>
                        </button>
                      )}

                      {isRunning && !isUninstalling && (
                        <button
                          type="button"
                          disabled={isBusy}
                          onClick={() => void handleLaunchApp(app)}
                          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={{
                            backgroundColor: "var(--kiln-accent)",
                            color: "var(--kiln-accent-ink)",
                          }}
                        >
                          <LaunchIcon className="h-3.5 w-3.5" />
                          <span>
                            {app.kind === "web"
                              ? t("apps.actions.openWindow")
                              : t("apps.actions.focusWindow")}
                          </span>
                        </button>
                      )}

                      {isRunning && !isUninstalling && (
                        <button
                          type="button"
                          disabled={isBusy}
                          onClick={() => void handleOpenCompanion(app)}
                          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={{
                            borderColor: "var(--kiln-accent)",
                            backgroundColor: "var(--kiln-accent-soft)",
                            color: "var(--kiln-accent)",
                          }}
                        >
                          <SparkIcon className="h-3.5 w-3.5" />
                          <span>{t("apps.actions.customize")}</span>
                        </button>
                      )}

                      {isRunning && !isUninstalling && (
                        <button
                          type="button"
                          disabled={isBusy}
                          onClick={() => void handleStopApp(app)}
                          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                          style={{
                            borderColor: "var(--kiln-danger)",
                            backgroundColor: "var(--kiln-surface)",
                            color: "var(--kiln-danger)",
                          }}
                        >
                          <StopIcon className="h-3.5 w-3.5" />
                          <span>
                            {isBusy ? t("apps.actions.stopping") : t("apps.actions.stop")}
                          </span>
                        </button>
                      )}

                      <button
                        type="button"
                        disabled={isUninstalling}
                        onClick={() => handleOpenLogs(app)}
                        className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition disabled:opacity-60"
                        style={{
                          borderColor: "var(--kiln-border)",
                          backgroundColor: "var(--kiln-surface-muted)",
                        }}
                      >
                        <TerminalIcon className="h-3.5 w-3.5" />
                        <span>{t("apps.actions.logs")}</span>
                      </button>

                      <button
                        type="button"
                        disabled={isUninstalling}
                        onClick={() =>
                          setSecretsTarget({
                            appId: app.id,
                            appName: app.name,
                          })
                        }
                        className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition disabled:opacity-60"
                        style={{
                          borderColor: "var(--kiln-border)",
                          backgroundColor: "var(--kiln-surface-muted)",
                        }}
                      >
                        <ShieldKeyIcon className="h-3.5 w-3.5" />
                        <span>{t("apps.actions.secrets")}</span>
                      </button>

                      <button
                        type="button"
                        disabled={isBusy}
                        onClick={() => setUninstallTarget(app)}
                        className="ms-auto inline-flex min-h-9 items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-60"
                        style={{
                          borderColor: "var(--kiln-border)",
                          color: "var(--kiln-danger)",
                        }}
                      >
                        <TrashIcon className="h-3.5 w-3.5" />
                        <span>
                          {isUninstalling
                            ? t("apps.actions.retryUninstall")
                            : t("apps.actions.uninstall")}
                        </span>
                      </button>
                    </div>
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </section>

      {/* Secondary Collapsible Section: M0 Diagnostics, Runtimes & Preferences */}
      <details ref={diagnosticsDetailsRef} className="kiln-card rounded-2xl">
        <summary className="kiln-summary flex items-center justify-between gap-4 px-5 py-4">
          <div className="flex items-center gap-2.5">
            <ChevronDownIcon className="kiln-chevron h-4 w-4 shrink-0" />
            <div>
              <span className="block text-sm font-semibold">
                {t("dashboard.diagnosticsToggle")}
              </span>
              <span className="block text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("dashboard.diagnosticsSubtitle")}
              </span>
            </div>
          </div>
          <div className="hidden items-center gap-2 sm:flex">
            {storageUsage && (
              <span
                className="font-mono-tech inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                style={{
                  backgroundColor: "var(--kiln-surface-muted)",
                  color: "var(--kiln-ink)",
                }}
              >
                <HardDriveIcon className="h-3 w-3 shrink-0" />
                <span>{formatBytes(storageUsage.total_bytes)}</span>
              </span>
            )}
            <span
              className="font-mono-tech rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
              style={{
                backgroundColor: "var(--kiln-sage-soft)",
                color: "var(--kiln-sage)",
              }}
            >
              PID {status.pid} · :{status.gateway_port}
            </span>
          </div>
        </summary>

        <div className="space-y-6 border-t px-5 py-5" style={{ borderColor: "var(--kiln-border)" }}>
          {/* Infrastructure KPI Grid */}
          <div className="grid gap-4 md:grid-cols-3">
            <section className="rounded-2xl border p-4" style={{ borderColor: "var(--kiln-border)", backgroundColor: "var(--kiln-bg)" }}>
              <div className="flex items-center justify-between gap-2">
                <h3 className="text-sm font-semibold">{t("dashboard.daemonCardTitle")}</h3>
                <span
                  className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-semibold"
                  style={{
                    backgroundColor: "var(--kiln-sage-soft)",
                    color: "var(--kiln-sage)",
                  }}
                >
                  <CheckIcon className="h-3 w-3" />
                  {t("dashboard.statusRunning")}
                </span>
              </div>
              <dl className="mt-3 grid grid-cols-3 gap-3 text-xs">
                <div>
                  <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.pidLabel")}</dt>
                  <dd className="font-mono-tech mt-1 text-base font-semibold">{status.pid}</dd>
                </div>
                <div>
                  <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.clientsLabel")}</dt>
                  <dd className="font-mono-tech mt-1 text-base font-semibold">
                    {status.active_clients}
                  </dd>
                </div>
                <div>
                  <dt style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("dashboard.runningAppsLabel")}
                  </dt>
                  <dd className="font-mono-tech mt-1 text-base font-semibold">
                    {status.running_apps.length}
                  </dd>
                </div>
              </dl>
            </section>

            <section className="rounded-2xl border p-4" style={{ borderColor: "var(--kiln-border)", backgroundColor: "var(--kiln-bg)" }}>
              <div className="flex items-center gap-2">
                <GlobeIcon className="h-4 w-4" style={{ color: "var(--kiln-accent)" }} />
                <h3 className="text-sm font-semibold">{t("dashboard.gatewayCardTitle")}</h3>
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
                      onClick={() => void handleCopy(status.pac_url, "pac")}
                      className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium"
                      style={{ color: "var(--kiln-accent)" }}
                    >
                      <CopyIcon />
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

            <section className="rounded-2xl border p-4" style={{ borderColor: "var(--kiln-border)", backgroundColor: "var(--kiln-bg)" }}>
              <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <FolderIcon className="h-4 w-4" style={{ color: "var(--kiln-accent)" }} />
                  <h3 className="text-sm font-semibold">{t("dashboard.rootCardTitle")}</h3>
                </div>
                {status.kiln_root && (
                  <button
                    type="button"
                    onClick={() => void handleCopy(status.kiln_root ?? "", "root")}
                    className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium"
                    style={{ color: "var(--kiln-accent)" }}
                  >
                    <CopyIcon />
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
              <p className="mt-2 text-[11px] leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("dashboard.rootHint")}
              </p>
            </section>
          </div>

          {/* Portable Runtimes with One-Click Install */}
          <section className="space-y-3">
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <h3 className="text-sm font-semibold">{t("dashboard.runtimes.title")}</h3>
              <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("dashboard.runtimes.subtitle")}
              </p>
            </div>
            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              {runtimes.map((rt) => {
                const isInstalling = installingRuntime === rt.kind;
                return (
                  <article
                    key={rt.kind}
                    className="flex flex-col justify-between gap-3 rounded-2xl border p-4"
                    style={{ borderColor: "var(--kiln-border)", backgroundColor: "var(--kiln-bg)" }}
                  >
                    <div>
                      <div className="flex items-start justify-between gap-2">
                        <h4 className="text-sm font-semibold">
                          {t(`dashboard.runtimes.labels.${rt.kind}`)}
                        </h4>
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
                            <dd className="font-mono-tech font-medium">{rt.installed_version}</dd>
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
                            <RefreshIcon className="h-3.5 w-3.5 animate-spin" />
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

          {/* Disk Saver Storage Breakdown & Cleanup */}
          <DiskSaverPanel
            usage={storageUsage}
            loading={storageLoading}
            error={storageError}
            onRefresh={() => void refreshStorage()}
            onCleaned={() => {
              void refreshStorage();
            }}
          />

          {/* M0 Verification Window */}
          <section
            className="rounded-2xl border border-l-4 p-4 sm:p-5"
            style={{
              borderColor: "var(--kiln-border)",
              borderLeftColor: "var(--kiln-accent)",
              backgroundColor: "var(--kiln-bg)",
            }}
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
                <h3 className="mt-1.5 text-sm font-semibold">
                  {t("dashboard.verifyCard.title")}
                </h3>
                <p className="mt-1 text-xs leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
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
                <LaunchIcon className="h-4 w-4" />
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
                    <dd className="font-mono-tech mt-0.5 font-semibold">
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
                    <dd className="font-mono-tech mt-0.5 truncate" title={launchDemoResult.index_path}>
                      {launchDemoResult.index_path}
                    </dd>
                  </div>
                </dl>
              </div>
            )}
          </section>

          {/* Preferences Strip */}
          <section className="flex flex-wrap items-center justify-between gap-4 border-t pt-4" style={{ borderColor: "var(--kiln-border)" }}>
            <div>
              <h3 className="text-sm font-semibold">{t("dashboard.prefs.title")}</h3>
              <p className="mt-0.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("dashboard.prefs.idlePolicy")}:{" "}
                <span className="font-mono-tech font-medium">
                  {settings.idleExitSecs}
                  {t("dashboard.secondsUnit")}
                </span>
              </p>
            </div>

            <div className="flex flex-wrap items-center gap-4">
              <fieldset className="flex items-center gap-1.5 border-0 p-0">
                <legend className="visually-hidden">{t("dashboard.prefs.mirrorLabel")}</legend>
                {(["global", "china"] as const).map((preset) => {
                  const active = settings.mirrorPreset === preset;
                  return (
                    <button
                      key={preset}
                      type="button"
                      disabled={savingPrefs}
                      aria-pressed={active}
                      onClick={() => void handleMirrorChange(preset)}
                      className="rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                      style={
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
                            }
                      }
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
              </fieldset>

              <label className="flex cursor-pointer items-center gap-2 text-xs font-medium">
                <input
                  type="checkbox"
                  checked={settings.inheritSystemProxy}
                  disabled={savingPrefs}
                  onChange={(e) => void handleProxyToggle(e.target.checked)}
                  className="kiln-accent-check h-4 w-4"
                />
                <span>{t("dashboard.prefs.proxyToggle")}</span>
              </label>
            </div>
          </section>

          {/* Live Sandbox Micro-Border Settings */}
          <section
            className="flex flex-wrap items-center justify-between gap-4 border-t pt-4"
            style={{ borderColor: "var(--kiln-border)" }}
          >
            <div className="min-w-0">
              <h3 className="text-sm font-semibold">{t("dashboard.border.title")}</h3>
              <p className="mt-0.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("dashboard.border.description")}
              </p>
            </div>

            <div className="flex flex-wrap items-center gap-4">
              <label className="flex cursor-pointer items-center gap-2.5 text-xs font-medium">
                <input
                  type="checkbox"
                  checked={settings.borderVisible}
                  disabled={savingPrefs}
                  onChange={(e) => void handleBorderVisibleToggle(e.target.checked)}
                  className="kiln-switch"
                  {...({ switch: "" } as Record<string, string>)}
                />
                <span>{t("dashboard.border.visibleLabel")}</span>
              </label>

              <fieldset className="flex items-center gap-1.5 border-0 p-0">
                <legend className="visually-hidden">{t("dashboard.border.widthLabel")}</legend>
                {([1, 2] as const).map((widthPx) => {
                  const active = settings.borderWidthPx === widthPx;
                  return (
                    <button
                      key={widthPx}
                      type="button"
                      disabled={savingPrefs}
                      aria-pressed={active}
                      onClick={() => void handleBorderWidthChange(widthPx)}
                      className="rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                      style={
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
                            }
                      }
                    >
                      {t(`dashboard.border.width${widthPx}px`)}
                    </button>
                  );
                })}
              </fieldset>
            </div>
          </section>

          {/* App Downloads Directory Settings */}
          <section
            className="space-y-2.5 border-t pt-4"
            style={{ borderColor: "var(--kiln-border)" }}
          >
            <div className="flex flex-wrap items-start justify-between gap-2">
              <div className="min-w-0">
                <h3 className="text-sm font-semibold">{t("dashboard.downloads.title")}</h3>
                <p className="mt-0.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("dashboard.downloads.description")}
                </p>
              </div>
              {settings.downloadDir && (
                <button
                  type="button"
                  disabled={savingPrefs}
                  onClick={() => void handleSaveDownloadDir(null)}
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
                    void handleSaveDownloadDir(downloadDirDraft);
                  }
                }}
                className="kiln-input font-mono-tech min-w-[240px] flex-1 rounded-xl px-3 py-2 text-xs"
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
                disabled={savingPrefs || downloadDirDraft.trim() === (settings.downloadDir ?? "")}
                onClick={() => void handleSaveDownloadDir(downloadDirDraft)}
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

          {/* M5 Malleable Desktop & Appearance Settings */}
          <section
            ref={desktopAppearanceRef}
            className="space-y-4 border-t pt-5"
            style={{ borderColor: "var(--kiln-border)" }}
          >
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div>
                <h3 className="text-sm font-semibold">{t("dashboard.desktop.title")}</h3>
                <p className="mt-0.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("dashboard.desktop.description")}
                </p>
              </div>
              {pillState && (
                <span
                  className="kiln-soft-badge rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                >
                  {pillState.backdrop_support === "win11_backdrop"
                    ? t("dashboard.desktop.backdropWin11")
                    : t("dashboard.desktop.backdropWin10")}
                </span>
              )}
            </div>

            {/* Theme Mode & Wallpaper Sampling Preview */}
            <div
              className="flex flex-col gap-3 rounded-2xl border p-4"
              style={{
                borderColor: "var(--kiln-border)",
                backgroundColor: "var(--kiln-bg)",
              }}
            >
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
                        className="rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                        style={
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
                              }
                        }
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
                    className={`h-3.5 w-3.5 ${refreshingWallpaper ? "animate-spin" : ""}`}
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
                  <div className="flex items-center gap-1.5" aria-label={t("dashboard.desktop.previewLabel")}>
                    <span
                      aria-hidden="true"
                      className="h-5 w-5 rounded-full border"
                      style={{
                        backgroundColor: themePreview.tokens.accentLight,
                        borderColor: "var(--kiln-border-strong)",
                      }}
                    />
                    <span
                      aria-hidden="true"
                      className="h-5 w-5 rounded-full border"
                      style={{
                        backgroundColor: themePreview.tokens.accentDark,
                        borderColor: "var(--kiln-border-strong)",
                      }}
                    />
                    {themePreview.tokens.sampledRgb && (
                      <span
                        aria-hidden="true"
                        className="h-5 w-5 rounded-full border"
                        style={{
                          backgroundColor: `rgb(${themePreview.tokens.sampledRgb.join(", ")})`,
                          borderColor: "var(--kiln-border-strong)",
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
            </div>

            {/* Desktop Behavior Switches */}
            <div className="grid gap-3 md:grid-cols-2">
              <label
                className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3.5"
                style={{ borderColor: "var(--kiln-border)", backgroundColor: "var(--kiln-bg)" }}
              >
                <span className="min-w-0">
                  <span className="block text-xs font-semibold">
                    {t("dashboard.desktop.pillEnabledLabel")}
                  </span>
                  <span className="mt-0.5 block text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("dashboard.desktop.pillEnabledHint")}
                  </span>
                </span>
                <input
                  type="checkbox"
                  checked={settings.pillEnabled}
                  disabled={savingPrefs}
                  onChange={(e) => void handlePillEnabledToggle(e.target.checked)}
                  className="kiln-switch mt-0.5"
                  {...({ switch: "" } as Record<string, string>)}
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
                  <span className="mt-0.5 block text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("dashboard.desktop.pillAutoHideHint")}
                  </span>
                </span>
                <input
                  type="checkbox"
                  checked={settings.pillAutoHide}
                  disabled={savingPrefs || !settings.pillEnabled}
                  onChange={(e) => void handlePillAutoHideToggle(e.target.checked)}
                  className="kiln-switch mt-0.5"
                  {...({ switch: "" } as Record<string, string>)}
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
                  <span className="mt-0.5 block text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("dashboard.desktop.autostartHint")}
                  </span>
                </span>
                <input
                  type="checkbox"
                  checked={settings.autostartEnabled}
                  disabled={savingPrefs}
                  onChange={(e) => void handleAutostartToggle(e.target.checked)}
                  className="kiln-switch mt-0.5"
                  {...({ switch: "" } as Record<string, string>)}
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
                  <span className="mt-0.5 block text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("dashboard.desktop.autoTileHint")}
                  </span>
                </span>
                <input
                  type="checkbox"
                  checked={settings.autoTileCompanion}
                  disabled={savingPrefs}
                  onChange={(e) => void handleAutoTileToggle(e.target.checked)}
                  className="kiln-switch mt-0.5"
                  {...({ switch: "" } as Record<string, string>)}
                />
              </label>
            </div>

            {/* Global Hotkey Presets & Conflict Warning */}
            <div className="space-y-2">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div>
                  <h4 className="text-xs font-semibold">{t("dashboard.desktop.hotkeyLabel")}</h4>
                  <p className="text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("dashboard.desktop.hotkeyHint")}
                  </p>
                </div>
                <fieldset className="flex flex-wrap items-center gap-1.5 border-0 p-0">
                  <legend className="visually-hidden">
                    {t("dashboard.desktop.hotkeyLabel")}
                  </legend>
                  {PILL_HOTKEY_PRESETS.map((preset) => {
                    const active = settings.pillHotkey === preset;
                    return (
                      <button
                        key={preset}
                        type="button"
                        disabled={savingPrefs}
                        aria-pressed={active}
                        onClick={() => void handlePillHotkeyPreset(preset)}
                        className="font-mono-tech rounded-lg border px-2.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                        style={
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
                              }
                        }
                      >
                        {preset}
                      </button>
                    );
                  })}
                </fieldset>
              </div>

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
        </div>
      </details>

      {/* Modals & Drawers */}
      <ImportModal
        open={importOpen}
        initialTab={importInitialTab}
        onClose={() => {
          setImportOpen(false);
          setImportInitialTab(undefined);
        }}
        onImported={handleImported}
      />

      <OnboardingDrawer
        open={drawerOpen}
        jobId={drawerJobId}
        appId={drawerAppId}
        onClose={() => setDrawerOpen(false)}
        onOpenSecrets={(jobId, appId, pendingSecrets) => {
          const match = apps.find((a) => a.id === appId);
          setSecretsTarget({
            appId,
            appName: match?.name,
            jobId,
            pendingSecrets,
          });
        }}
        onOpenAiSettings={() => setAiSettingsOpen(true)}
        onJobUpdated={handleOnboardingUpdated}
        onCompleted={handleOnboardingCompleted}
        onRetry={handleRetryOnboarding}
      />

      {secretsTarget && (
        <AppSecretsModal
          open={Boolean(secretsTarget)}
          appId={secretsTarget.appId}
          appName={secretsTarget.appName}
          jobId={secretsTarget.jobId}
          pendingSecrets={secretsTarget.pendingSecrets}
          onClose={() => setSecretsTarget(null)}
          onSaved={() => {
            void refreshApps();
          }}
          onCancelOnboarding={
            secretsTarget.jobId
              ? () => {
                  const jid = secretsTarget.jobId;
                  if (jid) {
                    void cancelOnboarding(jid)
                      .then(() => refreshApps())
                      .catch((err) => setActionError(extractErrorMessage(err)));
                    setDrawerJobId(jid);
                    setDrawerAppId(secretsTarget.appId);
                    setDrawerOpen(true);
                  }
                }
              : undefined
          }
        />
      )}

      <AiSettingsModal
        open={aiSettingsOpen}
        settings={settings}
        onClose={() => setAiSettingsOpen(false)}
        onSettingsChange={onSettingsChange}
      />

      <InstallAppModal
        open={Boolean(installTarget)}
        app={installTarget?.app ?? null}
        mode={installTarget?.mode ?? "install"}
        onClose={() => setInstallTarget(null)}
        onInstalled={handleInstalled}
        onShortcutsUpdated={handleShortcutsUpdated}
      />

      <UninstallAppDialog
        open={Boolean(uninstallTarget)}
        app={uninstallTarget}
        appSizeBytes={
          uninstallTarget
            ? (storageByApp.get(uninstallTarget.id)?.total_bytes ?? null)
            : null
        }
        onClose={() => setUninstallTarget(null)}
        onUninstalled={handleUninstalled}
      />

      {/* Redacted App Logs Viewer Dialog */}
      <dialog
        ref={logsDialogRef}
        aria-labelledby={logsTitleId}
        className="kiln-dialog"
        {...({ closedby: "any" } as Record<string, string>)}
      >
        <div
          className="flex items-start justify-between gap-4 border-b px-5 py-4"
          style={{ borderColor: "var(--kiln-border)" }}
        >
          <div className="min-w-0">
            <h1 ref={logsTitleRef} id={logsTitleId} tabIndex={-1} className="truncate text-base font-bold">
              {t("apps.logsModal.title")}
            </h1>
            {logsTarget && (
              <p className="font-mono-tech mt-0.5 truncate text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                {logsTarget.name} ({logsTarget.id})
              </p>
            )}
          </div>
          <div className="flex shrink-0 items-center gap-2">
            {logsTarget && (
              <button
                type="button"
                disabled={logsLoading}
                onClick={() => void loadAppLogs(logsTarget.id)}
                className="inline-flex min-h-9 items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium disabled:opacity-60"
                style={{
                  borderColor: "var(--kiln-border-strong)",
                  backgroundColor: "var(--kiln-surface)",
                }}
              >
                <RefreshIcon className={`h-3.5 w-3.5 ${logsLoading ? "animate-spin" : ""}`} />
                <span>{t("apps.logsModal.refresh")}</span>
              </button>
            )}
            <button
              type="button"
              aria-label={t("common.close")}
              onClick={() => logsDialogRef.current?.close()}
              className="inline-flex h-9 w-9 items-center justify-center rounded-xl border"
              style={{
                borderColor: "var(--kiln-border)",
                backgroundColor: "var(--kiln-surface-muted)",
              }}
            >
              <CloseIcon className="h-4 w-4" />
            </button>
          </div>
        </div>

        <div className="min-h-0 flex-1 overflow-y-auto p-5">
          {logsError ? (
            <div
              role="alert"
              className="rounded-xl border px-3.5 py-2.5 text-xs"
              style={{
                backgroundColor: "var(--kiln-danger-soft)",
                borderColor: "var(--kiln-danger)",
                color: "var(--kiln-danger)",
              }}
            >
              {logsError}
            </div>
          ) : logsLoading && logLines.length === 0 ? (
            <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("apps.logsModal.loading")}
            </p>
          ) : logLines.length === 0 ? (
            <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("apps.logsModal.empty")}
            </p>
          ) : (
            <div
              className="font-mono-tech max-h-[60dvh] overflow-auto whitespace-pre-wrap break-words rounded-xl border p-3.5 text-[11px] leading-relaxed"
              style={{
                backgroundColor: "var(--kiln-surface-muted)",
                borderColor: "var(--kiln-border)",
              }}
            >
              {logLines.map((line, i) => (
                <div key={i}>{line}</div>
              ))}
              <div ref={logsEndRef} />
            </div>
          )}
        </div>
      </dialog>
    </div>
  );
}
