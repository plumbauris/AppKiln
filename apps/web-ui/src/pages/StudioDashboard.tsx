import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { AiSettingsModal } from "../components/AiSettingsModal";
import { AppCard } from "../components/AppCard";
import { AppPermissionsModal } from "../components/AppPermissionsModal";
import { AppSecretsModal } from "../components/AppSecretsModal";
import { CuratedGallery } from "../components/CuratedGallery";
import {
  AlertIcon,
  CloseIcon,
  HardDriveIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
  SparkIcon,
} from "../components/Icons";
import { ImportModal } from "../components/ImportModal";
import type { ImportModalTab } from "../components/ImportModal";
import { InstallAppModal } from "../components/InstallAppModal";
import { NetworkAlertToast } from "../components/NetworkAlertToast";
import { OmniCommandBar } from "../components/OmniCommandBar";
import { OnboardingDrawer } from "../components/OnboardingDrawer";
import { SettingsView } from "../components/SettingsView";
import { StageOverlay } from "../components/StageOverlay";
import { StudioAssistantPanel } from "../components/StudioAssistantPanel";
import type { StudioAssistantTroubleshootTrigger } from "../components/StudioAssistantPanel";
import { UninstallAppDialog } from "../components/UninstallAppDialog";
import type { SupportedLocale } from "../i18n";
import { hasActionableUpdate, shouldPollUpdateState } from "../lib/about";
import {
  buildPendingBannerItems,
  classifyHomeOmniAction,
  computeAppFilterCounts,
  filterAppsByTabAndQuery,
  hasConfiguredAiKey,
  reconcileActiveJobs,
  reconcileJobTrackingWithSummary,
} from "../lib/homeView";
import type {
  AppFilterTab,
  HomeOmniAction,
  OnboardingJobTrackingState,
  SettingsSection,
} from "../lib/homeView";
import {
  cancelOnboarding,
  disableWidget,
  enableWidget,
  exportFictilPackage,
  extractErrorMessage,
  formatBytes,
  getAppLogs,
  getAppMeta,
  getDaemonStatus,
  getPillState,
  getPillSummary,
  getStorageUsage,
  getThemeTokens,
  getUpdateState,
  importSource,
  isDesktopRuntime,
  isTerminalOnboardingPhase,
  launchApp,
  listApps,
  listRecipes,
  listWidgets,
  openCompanionWindow,
  retryOnboarding,
  saveFictilPackageFile,
  sendCompanionMessage,
  setWidgetLayer,
  setWidgetLocked,
  stopApp,
  syncAppUpstream,
  takePendingStudioAction,
} from "../lib/fictilApi";
import type {
  AppMeta,
  AppRecord,
  AppStorageEntry,
  CreateFromPromptResult,
  CuratedRecipeInfo,
  DaemonStatus,
  InstallAppResult,
  OnboardingJobSnapshot,
  OnboardingPhase,
  PillPendingApproval,
  PillStateSnapshot,
  PillSummary,
  RecipeCategory,
  RuntimeStatus,
  SecretRequirement,
  Settings,
  StorageBreakdown,
  StudioStartedJobRef,
  ThemeTokensResponse,
  UninstallAppResult,
  UpdateShortcutsResult,
  UpdateStateSnapshot,
  WidgetLayer,
  WidgetSummary,
} from "../lib/fictilApi";
import { reconcileStartedJobFromAssistant } from "../lib/studioAssistant";
import { EVENT_THEME_UPDATED } from "../lib/theme";

const APP_FILTER_ORDER: readonly AppFilterTab[] = [
  "all",
  "running",
  "ready",
  "pending",
] as const;

const WIDGET_SURFACE_HINT_STORAGE_KEY = "fictil.widgetSurfaceHintDismissed";

function indexWidgetsByApp(list: readonly WidgetSummary[]): Record<string, WidgetSummary> {
  const map: Record<string, WidgetSummary> = {};
  for (const item of list) {
    map[item.app_id] = item;
  }
  return map;
}

interface StudioDashboardProps {
  status: DaemonStatus;
  settings: Settings;
  runtimes: RuntimeStatus[];
  refreshing: boolean;
  viewMode: "home" | "settings";
  settingsSection: SettingsSection;
  currentLocale: SupportedLocale;
  configuredSecretKeys: readonly string[];
  assistantOpen: boolean;
  onAssistantOpenChange: (open: boolean) => void;
  onAssistantStatusSummaryChange: (summary: {
    running: boolean;
    pendingApproval: boolean;
  }) => void;
  onViewModeChange: (next: "home" | "settings") => void;
  onSettingsSectionChange: (section: SettingsSection) => void;
  onLanguageSwitch: (nextLang: SupportedLocale) => Promise<void>;
  onRefresh: () => void;
  onStatusChange: (next: DaemonStatus) => void;
  onSettingsChange: (next: Settings) => void;
  onSecretKeysChange: (keys: string[]) => void;
  onActionableUpdateChange?: (hasUpdate: boolean) => void;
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

function prefersReducedMotion(): boolean {
  return (
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

function escapeAttrValue(value: string): string {
  if (typeof CSS !== "undefined" && typeof CSS.escape === "function") {
    return CSS.escape(value);
  }
  return value.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
}

function buildIconsByApp(summary: PillSummary): Record<string, string | null> {
  const icons: Record<string, string | null> = {};
  for (const entry of summary.apps) {
    icons[entry.id] = entry.icon_data_url ?? null;
  }
  return icons;
}

export function StudioDashboard({
  status,
  settings,
  runtimes,
  refreshing,
  viewMode,
  settingsSection,
  currentLocale,
  configuredSecretKeys,
  assistantOpen,
  onAssistantOpenChange,
  onAssistantStatusSummaryChange,
  onViewModeChange,
  onSettingsSectionChange,
  onLanguageSwitch,
  onRefresh,
  onStatusChange,
  onSettingsChange,
  onSecretKeysChange,
  onActionableUpdateChange,
}: StudioDashboardProps) {
  const { t } = useTranslation();

  // App Library state
  const [apps, setApps] = useState<AppRecord[]>([]);
  const [appsLoading, setAppsLoading] = useState(true);
  const [iconsByApp, setIconsByApp] = useState<Record<string, string | null>>({});
  const [widgetsByApp, setWidgetsByApp] = useState<Record<string, WidgetSummary>>({});
  const [showWidgetSurfaceHint, setShowWidgetSurfaceHint] = useState(false);
  const [jobTracking, setJobTracking] = useState<OnboardingJobTrackingState>({
    activeJobsByApp: {},
    lastJobsByApp: {},
  });
  const { activeJobsByApp, lastJobsByApp } = jobTracking;
  const [pillActiveJobs, setPillActiveJobs] = useState<OnboardingJobSnapshot[]>([]);
  const [pillPendingApprovals, setPillPendingApprovals] = useState<
    PillPendingApproval[]
  >([]);
  const [busyAppId, setBusyAppId] = useState<string | null>(null);
  const [highlightedAppId, setHighlightedAppId] = useState<string | null>(null);

  // Omni command bar & filtering state
  const [omniQuery, setOmniQuery] = useState("");
  const [omniSubmitting, setOmniSubmitting] = useState(false);
  const [omniElapsedSec, setOmniElapsedSec] = useState(0);
  const [omniError, setOmniError] = useState<string | null>(null);
  const [appFilter, setAppFilter] = useState<AppFilterTab>("all");

  // Curated Gallery state
  const [recipes, setRecipes] = useState<CuratedRecipeInfo[]>([]);
  const [recipesLoading, setRecipesLoading] = useState(true);
  const [recipesError, setRecipesError] = useState<string | null>(null);
  const [recipeCategory, setRecipeCategory] = useState<RecipeCategory | "all">("all");
  const [installingRecipeId, setInstallingRecipeId] = useState<string | null>(null);

  // Storage & desktop appearance state
  const [storageUsage, setStorageUsage] = useState<StorageBreakdown | null>(null);
  const [storageLoading, setStorageLoading] = useState(true);
  const [storageError, setStorageError] = useState<string | null>(null);
  const [themePreview, setThemePreview] = useState<ThemeTokensResponse | null>(null);
  const [pillState, setPillState] = useState<PillStateSnapshot | null>(null);
  const [appMeta, setAppMeta] = useState<AppMeta | null>(null);
  const [updateState, setUpdateState] = useState<UpdateStateSnapshot | null>(null);
  const [dismissedUpdateVersion, setDismissedUpdateVersion] = useState<
    string | null
  >(null);

  // Overlays state
  const [importOpen, setImportOpen] = useState(false);
  const [importInitialTab, setImportInitialTab] = useState<ImportModalTab | undefined>(
    undefined,
  );
  const [ecosystemNotice, setEcosystemNotice] = useState<{
    tone: "success" | "warning" | "info";
    text: string;
    conflictAppId?: string;
  } | null>(null);
  const [aiSettingsOpen, setAiSettingsOpen] = useState(false);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [drawerJobId, setDrawerJobId] = useState<string | null>(null);
  const [drawerAppId, setDrawerAppId] = useState<string | null>(null);
  const [secretsTarget, setSecretsTarget] = useState<SecretsModalTarget | null>(null);
  const [permissionsTarget, setPermissionsTarget] = useState<AppRecord | null>(null);
  const [installTarget, setInstallTarget] = useState<InstallModalTarget | null>(null);
  const [uninstallTarget, setUninstallTarget] = useState<AppRecord | null>(null);
  const [troubleshootTrigger, setTroubleshootTrigger] =
    useState<StudioAssistantTroubleshootTrigger | null>(null);

  // Logs modal state
  const [logsTarget, setLogsTarget] = useState<AppRecord | null>(null);
  const [logLines, setLogLines] = useState<string[]>([]);
  const [logsLoading, setLogsLoading] = useState(false);
  const [logsError, setLogsError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const appsSeqRef = useRef(0);
  const storageSeqRef = useRef(0);
  const recipesSeqRef = useRef(0);
  const summarySeqRef = useRef(0);
  const updateStateSeqRef = useRef(0);
  const pollInFlightRef = useRef(false);
  const updatePollInFlightRef = useRef(false);
  const omniSubmittingRef = useRef(false);
  const installingRecipeRef = useRef(false);
  const omniTimerRef = useRef<number | null>(null);
  const highlightTimerRef = useRef<number | null>(null);
  const pendingScrollToGalleryRef = useRef(false);
  const homeScrollRef = useRef<HTMLDivElement | null>(null);
  const troubleshootSeqRef = useRef(0);
  const logsTitleRef = useRef<HTMLHeadingElement | null>(null);
  const logsEndRef = useRef<HTMLDivElement | null>(null);
  const logsTitleId = useId();

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (omniTimerRef.current !== null) {
        window.clearInterval(omniTimerRef.current);
      }
      if (highlightTimerRef.current !== null) {
        window.clearTimeout(highlightTimerRef.current);
      }
    };
  }, []);

  const runningAppSet = useMemo(
    () => new Set(status.running_apps),
    [status.running_apps],
  );

  const omniAction = useMemo(
    () => classifyHomeOmniAction(omniQuery),
    [omniQuery],
  );
  const searchQuery = omniAction.kind === "search" ? omniAction.query : "";

  const filterCounts = useMemo(
    () => computeAppFilterCounts(apps, runningAppSet),
    [apps, runningAppSet],
  );

  const filteredApps = useMemo(
    () => filterAppsByTabAndQuery(apps, runningAppSet, appFilter, searchQuery),
    [apps, runningAppSet, appFilter, searchQuery],
  );

  const pendingItems = useMemo(
    () =>
      buildPendingBannerItems(
        pillPendingApprovals,
        pillActiveJobs,
        apps,
        currentLocale,
      ),
    [pillPendingApprovals, pillActiveJobs, apps, currentLocale],
  );

  const storageByApp = useMemo(() => {
    const map = new Map<string, AppStorageEntry>();
    for (const entry of storageUsage?.per_app_bytes ?? []) {
      map.set(entry.app_id, entry);
    }
    return map;
  }, [storageUsage]);

  const lastPhasesByApp = useMemo(() => {
    const map: Record<string, OnboardingPhase["phase"]> = {};
    for (const [appId, info] of Object.entries(lastJobsByApp)) {
      if (info.phase) {
        map[appId] = info.phase;
      }
    }
    return map;
  }, [lastJobsByApp]);

  const aiKeyConfigured = useMemo(
    () => hasConfiguredAiKey(settings, configuredSecretKeys),
    [settings, configuredSecretKeys],
  );
  const actionableUpdate = useMemo(
    () => hasActionableUpdate(updateState),
    [updateState],
  );
  const shouldPollUpdate = useMemo(
    () => shouldPollUpdateState(updateState),
    [updateState],
  );

  useEffect(() => {
    onActionableUpdateChange?.(actionableUpdate);
  }, [actionableUpdate, onActionableUpdateChange]);

  const applyUpdateState = useCallback((next: UpdateStateSnapshot) => {
    updateStateSeqRef.current += 1;
    setUpdateState(next);
  }, []);

  const applyPillSummary = useCallback((summary: PillSummary) => {
    setIconsByApp(buildIconsByApp(summary));
    setPillActiveJobs(summary.active_jobs);
    setPillPendingApprovals(summary.pending_approvals);
    setJobTracking((prev) =>
      reconcileJobTrackingWithSummary(prev, summary.active_jobs, summary.apps),
    );
  }, []);

  const refreshWidgets = useCallback(async () => {
    try {
      const list = await listWidgets();
      if (mountedRef.current) {
        setWidgetsByApp(indexWidgetsByApp(list));
      }
    } catch {
      // Non-fatal: widget state refreshes on next interaction or poll.
    }
  }, []);

  const refreshApps = useCallback(async () => {
    const seq = ++appsSeqRef.current;
    try {
      const list = await listApps();
      if (!mountedRef.current || appsSeqRef.current !== seq) return;
      setApps(list);
    } catch (err) {
      if (!mountedRef.current || appsSeqRef.current !== seq) return;
      setActionError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current && appsSeqRef.current === seq) {
        setAppsLoading(false);
      }
    }
  }, []);

  const refreshSummary = useCallback(async () => {
    const seq = ++summarySeqRef.current;
    try {
      const summary = await getPillSummary();
      if (!mountedRef.current || summarySeqRef.current !== seq) return;
      applyPillSummary(summary);
    } catch {
      // Non-fatal: icons/pending strip stay on previous snapshot until next poll.
    }
  }, [applyPillSummary]);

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

  const refreshRecipes = useCallback(async () => {
    const seq = ++recipesSeqRef.current;
    setRecipesLoading(true);
    setRecipesError(null);
    try {
      const list = await listRecipes();
      if (!mountedRef.current || recipesSeqRef.current !== seq) return;
      setRecipes(list);
    } catch (err) {
      if (!mountedRef.current || recipesSeqRef.current !== seq) return;
      setRecipesError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current && recipesSeqRef.current === seq) {
        setRecipesLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    void refreshApps();
    void refreshWidgets();
    void refreshSummary();
    void refreshStorage();
    void refreshRecipes();
  }, [refreshApps, refreshWidgets, refreshSummary, refreshStorage, refreshRecipes]);

  // Load app metadata & update state on desktop, and recapture after the daemon's 8s startup check.
  useEffect(() => {
    if (!isDesktopRuntime()) return;
    let active = true;

    void getAppMeta()
      .then((meta) => {
        if (active && mountedRef.current) {
          setAppMeta(meta);
        }
      })
      .catch(() => {});

    const initialSeq = ++updateStateSeqRef.current;
    void getUpdateState()
      .then((snapshot) => {
        if (
          active &&
          mountedRef.current &&
          initialSeq === updateStateSeqRef.current
        ) {
          setUpdateState(snapshot);
        }
      })
      .catch(() => {});

    const delayedTimer = window.setTimeout(() => {
      const seq = ++updateStateSeqRef.current;
      void getUpdateState()
        .then((snapshot) => {
          if (active && mountedRef.current && seq === updateStateSeqRef.current) {
            setUpdateState(snapshot);
          }
        })
        .catch(() => {});
    }, 9500);

    return () => {
      active = false;
      window.clearTimeout(delayedTimer);
    };
  }, []);

  // Poll update state every 400ms only while checking or downloading.
  useEffect(() => {
    if (!isDesktopRuntime() || !shouldPollUpdate) return;
    let active = true;

    const timer = window.setInterval(() => {
      if (updatePollInFlightRef.current) return;
      updatePollInFlightRef.current = true;
      const seq = ++updateStateSeqRef.current;
      void getUpdateState()
        .then((snapshot) => {
          if (active && mountedRef.current && seq === updateStateSeqRef.current) {
            setUpdateState(snapshot);
          }
        })
        .catch(() => {})
        .finally(() => {
          updatePollInFlightRef.current = false;
        });
    }, 400);

    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [shouldPollUpdate]);

  const scrollToGallery = useCallback(() => {
    const target = document.getElementById("curated-gallery");
    if (!target) return false;
    target.scrollIntoView({
      behavior: prefersReducedMotion() ? "auto" : "smooth",
      block: "start",
    });
    return true;
  }, []);

  useEffect(() => {
    if (viewMode !== "home" || !pendingScrollToGalleryRef.current) return;
    const raf = window.requestAnimationFrame(() => {
      if (scrollToGallery()) {
        pendingScrollToGalleryRef.current = false;
      }
    });
    return () => window.cancelAnimationFrame(raf);
  }, [viewMode, scrollToGallery]);

  const applyStudioAction = useCallback(
    (action: string | null | undefined) => {
      if (!action) return;
      if (action === "open-settings") {
        onSettingsSectionChange("appearance");
        onViewModeChange("settings");
      } else if (action === "open-recipes") {
        pendingScrollToGalleryRef.current = true;
        onViewModeChange("home");
        window.requestAnimationFrame(() => {
          if (scrollToGallery()) {
            pendingScrollToGalleryRef.current = false;
          }
        });
      } else if (action === "open-import") {
        onViewModeChange("home");
        setImportInitialTab(undefined);
        setImportOpen(true);
      }
    },
    [onSettingsSectionChange, onViewModeChange, scrollToGallery],
  );

  // Subscribe to desktop events and consume cold-start pending Studio action.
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
    register<PillStateSnapshot>("fictil://pill-state", (payload) => {
      setPillState(payload);
    });
    register<{ action?: string }>("fictil://studio-action", (payload) => {
      applyStudioAction(payload?.action);
    });

    return () => {
      active = false;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, [applyStudioAction]);

  // Poll status, apps, icons, and pending approvals/jobs while activity is in flight.
  const hasPendingAppState = useMemo(
    () =>
      apps.some(
        (app) => app.state === "importing" || app.state === "uninstalling",
      ),
    [apps],
  );
  const hasActiveWidget = useMemo(
    () => Object.values(widgetsByApp).some((w) => w.active),
    [widgetsByApp],
  );
  const shouldPoll =
    status.running_apps.length > 0 ||
    hasActiveWidget ||
    hasPendingAppState ||
    Object.keys(activeJobsByApp).length > 0 ||
    pillPendingApprovals.length > 0;

  useEffect(() => {
    if (!shouldPoll) return;
    let active = true;

    const timer = window.setInterval(() => {
      if (pollInFlightRef.current) return;
      pollInFlightRef.current = true;
      const appsSeq = ++appsSeqRef.current;
      const summarySeq = ++summarySeqRef.current;

      void Promise.allSettled([
        getDaemonStatus(),
        listApps(),
        getPillSummary(),
        listWidgets(),
      ])
        .then(([statusRes, appsRes, summaryRes, widgetsRes]) => {
          if (!active || !mountedRef.current) return;
          if (statusRes.status === "fulfilled") {
            onStatusChange(statusRes.value);
          }
          if (widgetsRes.status === "fulfilled") {
            setWidgetsByApp(indexWidgetsByApp(widgetsRes.value));
          }

          let importingIds: Set<string> | undefined;
          if (
            appsRes.status === "fulfilled" &&
            appsSeqRef.current === appsSeq
          ) {
            const list = appsRes.value;
            setApps(list);
            importingIds = new Set(
              list
                .filter((app) => app.state === "importing")
                .map((app) => app.id),
            );
          }

          if (
            summaryRes.status === "fulfilled" &&
            summarySeqRef.current === summarySeq
          ) {
            applyPillSummary(summaryRes.value);
          } else if (
            summarySeqRef.current === summarySeq &&
            appsSeqRef.current === appsSeq &&
            importingIds
          ) {
            setJobTracking((prev) => {
              const nextActive = reconcileActiveJobs(
                prev.activeJobsByApp,
                null,
                importingIds,
              );
              if (nextActive === prev.activeJobsByApp) {
                return prev;
              }
              return {
                activeJobsByApp: nextActive,
                lastJobsByApp: prev.lastJobsByApp,
              };
            });
          }
        })
        .finally(() => {
          pollInFlightRef.current = false;
        });
    }, 2000);

    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [shouldPoll, onStatusChange, applyPillSummary]);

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
      if (mountedRef.current) {
        setLogLines(lines);
      }
    } catch (err) {
      if (mountedRef.current) {
        setLogsError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setLogsLoading(false);
      }
    }
  }, []);

  const handleOpenLogs = useCallback(
    (app: AppRecord) => {
      setLogLines([]);
      setLogsError(null);
      setLogsTarget(app);
      void loadAppLogs(app.id);
    },
    [loadAppLogs],
  );

  const handleRefreshAll = useCallback(() => {
    setActionError(null);
    onRefresh();
    void refreshApps();
    void refreshWidgets();
    void refreshSummary();
    void refreshStorage();
    void refreshRecipes();
  }, [
    onRefresh,
    refreshApps,
    refreshWidgets,
    refreshSummary,
    refreshStorage,
    refreshRecipes,
  ]);

  const handleOpenProgress = useCallback((jobId: string, appId: string) => {
    setDrawerJobId(jobId);
    setDrawerAppId(appId);
    setDrawerOpen(true);
  }, []);

  const handleTroubleshootApp = useCallback(
    (appId: string, phase?: OnboardingPhase["phase"]) => {
      setDrawerOpen(false);
      onAssistantOpenChange(true);
      troubleshootSeqRef.current += 1;
      setTroubleshootTrigger({
        seq: troubleshootSeqRef.current,
        appId,
        phase,
      });
    },
    [onAssistantOpenChange],
  );

  const handleAssistantStateMutated = useCallback(
    (startedJob?: StudioStartedJobRef | null) => {
      if (startedJob) {
        setJobTracking((prev) =>
          reconcileStartedJobFromAssistant(prev, startedJob),
        );
      }
      onRefresh();
      void refreshApps();
      void refreshSummary();
      void refreshStorage();
    },
    [onRefresh, refreshApps, refreshSummary, refreshStorage],
  );

  const handleImported = useCallback(
    (jobId: string, appId: string) => {
      if (jobId) {
        setJobTracking((prev) => {
          let nextLast = prev.lastJobsByApp;
          if (appId in prev.lastJobsByApp) {
            nextLast = { ...prev.lastJobsByApp };
            delete nextLast[appId];
          }
          return {
            activeJobsByApp: { ...prev.activeJobsByApp, [appId]: jobId },
            lastJobsByApp: nextLast,
          };
        });
        setDrawerJobId(jobId);
        setDrawerAppId(appId);
        setDrawerOpen(true);
      }
      void refreshApps();
      void refreshSummary();
    },
    [refreshApps, refreshSummary],
  );

  const handleOmniQueryChange = useCallback((next: string) => {
    setOmniQuery(next);
    setOmniError(null);
  }, []);

  const handleOmniSubmitImport = useCallback(
    async (
      action: Extract<HomeOmniAction, { kind: "git" | "local_dir" | "zip" }>,
    ) => {
      if (omniSubmittingRef.current) return;
      omniSubmittingRef.current = true;
      setOmniError(null);
      setOmniSubmitting(true);
      setOmniElapsedSec(0);
      if (omniTimerRef.current !== null) {
        window.clearInterval(omniTimerRef.current);
      }
      omniTimerRef.current = window.setInterval(() => {
        if (mountedRef.current) {
          setOmniElapsedSec((prev) => prev + 1);
        }
      }, 1000);

      try {
        const res = await importSource(
          action.kind === "git"
            ? { sourceType: "git", url: action.url }
            : action.kind === "zip"
              ? { sourceType: "zip", path: action.path }
              : { sourceType: "local_dir", path: action.path },
        );
        if (!mountedRef.current) return;
        setOmniQuery("");
        handleImported(res.job_id, res.app_id);
      } catch (err) {
        if (mountedRef.current) {
          setOmniError(extractErrorMessage(err));
        }
      } finally {
        omniSubmittingRef.current = false;
        if (omniTimerRef.current !== null) {
          window.clearInterval(omniTimerRef.current);
          omniTimerRef.current = null;
        }
        if (mountedRef.current) {
          setOmniSubmitting(false);
          setOmniElapsedSec(0);
        }
      }
    },
    [handleImported],
  );

  const handleRetryOnboarding = useCallback(
    async (appId: string) => {
      setActionError(null);
      setBusyAppId(appId);
      try {
        const res = await retryOnboarding(appId);
        if (mountedRef.current) {
          handleImported(res.job_id, res.app_id);
        }
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [handleImported],
  );

  const handleInstallRecipe = useCallback(
    async (recipe: CuratedRecipeInfo) => {
      if (installingRecipeRef.current) return;
      installingRecipeRef.current = true;
      setActionError(null);
      setInstallingRecipeId(recipe.id);
      try {
        const res = await importSource({
          sourceType: "recipe",
          recipeId: recipe.id,
        });
        if (mountedRef.current) {
          handleImported(res.job_id, res.app_id);
        }
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        installingRecipeRef.current = false;
        if (mountedRef.current) {
          setInstallingRecipeId(null);
        }
      }
    },
    [handleImported],
  );

  const handleOnboardingUpdated = useCallback((snapshot: OnboardingJobSnapshot) => {
    if (isTerminalOnboardingPhase(snapshot.phase.phase)) {
      setJobTracking((prev) => {
        let nextActive = prev.activeJobsByApp;
        if (snapshot.app_id in prev.activeJobsByApp) {
          nextActive = { ...prev.activeJobsByApp };
          delete nextActive[snapshot.app_id];
        }
        const existingLast = prev.lastJobsByApp[snapshot.app_id];
        if (
          nextActive === prev.activeJobsByApp &&
          existingLast?.jobId === snapshot.job_id &&
          existingLast?.phase === snapshot.phase.phase
        ) {
          return prev;
        }
        return {
          activeJobsByApp: nextActive,
          lastJobsByApp: {
            ...prev.lastJobsByApp,
            [snapshot.app_id]: {
              jobId: snapshot.job_id,
              phase: snapshot.phase.phase,
            },
          },
        };
      });
      setPillActiveJobs((prev) =>
        prev.filter((job) => job.job_id !== snapshot.job_id),
      );
      setPillPendingApprovals((prev) =>
        prev.filter(
          (item) =>
            !(
              item.source === "onboarding" &&
              (item.job_id === snapshot.job_id ||
                item.app_id === snapshot.app_id)
            ),
        ),
      );
    }
  }, []);

  const handleOnboardingCompleted = useCallback(
    (snapshot: OnboardingJobSnapshot) => {
      handleOnboardingUpdated(snapshot);
      void refreshApps();
      void refreshSummary();
      void refreshStorage();
      void getDaemonStatus()
        .then((next) => {
          if (mountedRef.current) onStatusChange(next);
        })
        .catch(() => {});
    },
    [
      handleOnboardingUpdated,
      onStatusChange,
      refreshApps,
      refreshSummary,
      refreshStorage,
    ],
  );

  const handleLaunchApp = useCallback(
    async (app: AppRecord) => {
      setActionError(null);
      setBusyAppId(app.id);
      try {
        await launchApp(app.id, true);
        const nextStatus = await getDaemonStatus();
        if (mountedRef.current) {
          onStatusChange(nextStatus);
        }
        await Promise.all([refreshApps(), refreshSummary()]);
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [onStatusChange, refreshApps, refreshSummary],
  );

  const handleStopApp = useCallback(
    async (app: AppRecord) => {
      setActionError(null);
      setBusyAppId(app.id);
      try {
        await stopApp(app.id);
        const nextStatus = await getDaemonStatus();
        if (mountedRef.current) {
          onStatusChange(nextStatus);
        }
        await Promise.all([refreshApps(), refreshWidgets(), refreshSummary()]);
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [onStatusChange, refreshApps, refreshWidgets, refreshSummary],
  );

  const maybeShowWidgetSurfaceHint = useCallback(() => {
    try {
      if (window.localStorage.getItem(WIDGET_SURFACE_HINT_STORAGE_KEY) !== "1") {
        setShowWidgetSurfaceHint(true);
      }
    } catch {
      setShowWidgetSurfaceHint(true);
    }
  }, []);

  const handleDismissWidgetSurfaceHint = useCallback(() => {
    setShowWidgetSurfaceHint(false);
    try {
      window.localStorage.setItem(WIDGET_SURFACE_HINT_STORAGE_KEY, "1");
    } catch {
      // Ignore storage write failure in restricted contexts.
    }
  }, []);

  const handleEnableWidget = useCallback(
    async (app: AppRecord) => {
      setActionError(null);
      setBusyAppId(app.id);
      try {
        const updated = await enableWidget(app.id);
        if (mountedRef.current) {
          setWidgetsByApp((prev) => ({ ...prev, [updated.app_id]: updated }));
          maybeShowWidgetSurfaceHint();
        }
        const nextStatus = await getDaemonStatus();
        if (mountedRef.current) {
          onStatusChange(nextStatus);
        }
        await Promise.all([refreshApps(), refreshWidgets(), refreshSummary()]);
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [
      maybeShowWidgetSurfaceHint,
      onStatusChange,
      refreshApps,
      refreshWidgets,
      refreshSummary,
    ],
  );

  const handleDisableWidget = useCallback(
    async (app: AppRecord) => {
      setActionError(null);
      setBusyAppId(app.id);
      try {
        const updated = await disableWidget(app.id);
        if (mountedRef.current) {
          setWidgetsByApp((prev) => ({ ...prev, [updated.app_id]: updated }));
        }
        const nextStatus = await getDaemonStatus();
        if (mountedRef.current) {
          onStatusChange(nextStatus);
        }
        await Promise.all([refreshApps(), refreshWidgets(), refreshSummary()]);
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [onStatusChange, refreshApps, refreshWidgets, refreshSummary],
  );

  const handleToggleWidgetLayer = useCallback(
    async (app: AppRecord, nextLayer: WidgetLayer) => {
      setActionError(null);
      setBusyAppId(app.id);
      try {
        const updated = await setWidgetLayer(app.id, nextLayer);
        if (mountedRef.current) {
          setWidgetsByApp((prev) => ({ ...prev, [updated.app_id]: updated }));
        }
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [],
  );

  const handleToggleWidgetLocked = useCallback(
    async (app: AppRecord, nextLocked: boolean) => {
      setActionError(null);
      setBusyAppId(app.id);
      try {
        const updated = await setWidgetLocked(app.id, nextLocked);
        if (mountedRef.current) {
          setWidgetsByApp((prev) => ({ ...prev, [updated.app_id]: updated }));
        }
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [],
  );

  const handleSwitchWidgetToWindow = useCallback(
    async (app: AppRecord) => {
      setActionError(null);
      setBusyAppId(app.id);
      try {
        await launchApp(app.id, true, true);
        const nextStatus = await getDaemonStatus();
        if (mountedRef.current) {
          onStatusChange(nextStatus);
        }
        await Promise.all([refreshApps(), refreshWidgets(), refreshSummary()]);
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [onStatusChange, refreshApps, refreshWidgets, refreshSummary],
  );

  const handleOpenCompanionById = useCallback(async (appId: string) => {
    setActionError(null);
    setBusyAppId(appId);
    try {
      await openCompanionWindow(appId);
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setBusyAppId(null);
      }
    }
  }, []);

  const handleExportPackage = useCallback(
    async (app: AppRecord) => {
      setActionError(null);
      setEcosystemNotice(null);
      try {
        const outPath = await saveFictilPackageFile(app.name);
        if (!outPath || !mountedRef.current) return;
        setBusyAppId(app.id);
        const report = await exportFictilPackage(app.id, outPath);
        if (mountedRef.current) {
          setEcosystemNotice({
            tone: "success",
            text: t("ecosystem.exportSuccess", {
              name: app.name,
              files: report.meta.fileCount,
              size: formatBytes(report.totalBytes),
              path: report.outputPath,
            }),
          });
        }
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [t],
  );

  const handleSyncUpstream = useCallback(
    async (app: AppRecord) => {
      setActionError(null);
      setEcosystemNotice(null);
      setBusyAppId(app.id);
      try {
        const report = await syncAppUpstream(app.id);
        if (!mountedRef.current) return;
        if (report.status === "already_up_to_date") {
          setEcosystemNotice({
            tone: "info",
            text: t("ecosystem.syncUpToDate", { name: app.name }),
          });
        } else if (report.status === "merged") {
          if (report.rebuildWarning) {
            setEcosystemNotice({
              tone: "warning",
              text: t("ecosystem.syncMergedRebuildFailed", {
                name: app.name,
                count: report.changedFiles.length,
                reason: report.rebuildWarning,
              }),
              conflictAppId: app.id,
            });
          } else if (report.rebuilt) {
            setEcosystemNotice({
              tone: "success",
              text: t("ecosystem.syncMergedRebuilt", {
                name: app.name,
                count: report.changedFiles.length,
              }),
            });
          } else {
            setEcosystemNotice({
              tone: "success",
              text: t("ecosystem.syncMerged", {
                name: app.name,
                count: report.changedFiles.length,
              }),
            });
          }
        } else {
          setEcosystemNotice({
            tone: "warning",
            text: t("ecosystem.syncConflicts", {
              name: app.name,
              count: report.conflictFiles.length,
              files: report.conflictFiles.join(", "),
            }),
            conflictAppId: app.id,
          });
        }
        await Promise.all([refreshApps(), refreshSummary()]);
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [refreshApps, refreshSummary, t],
  );

  const handleCreatedFromPrompt = useCallback(
    async (result: CreateFromPromptResult) => {
      setActionError(null);
      setEcosystemNotice({
        tone: "info",
        text: t("ecosystem.promptCreatedBanner", { name: result.name }),
      });
      await Promise.all([refreshApps(), refreshWidgets(), refreshSummary()]);
      try {
        if (result.is_widget) {
          await enableWidget(result.app_id);
        } else {
          await launchApp(result.app_id, true);
        }
        await openCompanionWindow(result.app_id);
        if (aiKeyConfigured) {
          void sendCompanionMessage({
            appId: result.app_id,
            prompt: result.prompt,
          }).catch(() => {});
        }
        const nextStatus = await getDaemonStatus();
        if (mountedRef.current) {
          onStatusChange(nextStatus);
        }
        await Promise.all([refreshApps(), refreshWidgets(), refreshSummary()]);
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      }
    },
    [
      aiKeyConfigured,
      onStatusChange,
      refreshApps,
      refreshSummary,
      refreshWidgets,
      t,
    ],
  );

  const handleLaunchAndCustomize = useCallback(
    async (app: AppRecord) => {
      setActionError(null);
      setBusyAppId(app.id);
      try {
        await launchApp(app.id, true);
        const nextStatus = await getDaemonStatus();
        if (mountedRef.current) {
          onStatusChange(nextStatus);
        }
        await openCompanionWindow(app.id);
        await Promise.all([refreshApps(), refreshSummary()]);
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [onStatusChange, refreshApps, refreshSummary],
  );

  const handleFocusLibraryApp = useCallback(
    (app: AppRecord) => {
      setAppFilter("all");
      const needle = searchQuery.trim().toLowerCase();
      if (
        needle &&
        !app.name.toLowerCase().includes(needle) &&
        !app.id.toLowerCase().includes(needle)
      ) {
        setOmniQuery("");
      }

      setHighlightedAppId(app.id);
      if (highlightTimerRef.current !== null) {
        window.clearTimeout(highlightTimerRef.current);
      }
      highlightTimerRef.current = window.setTimeout(() => {
        if (mountedRef.current) {
          setHighlightedAppId((current) => (current === app.id ? null : current));
        }
        highlightTimerRef.current = null;
      }, 1600);

      window.requestAnimationFrame(() => {
        const card = document.querySelector<HTMLElement>(
          `[data-app-card-id="${escapeAttrValue(app.id)}"]`,
        );
        card?.scrollIntoView({
          behavior: prefersReducedMotion() ? "auto" : "smooth",
          block: "center",
        });
      });
    },
    [searchQuery],
  );

  const handleClearFilters = useCallback(() => {
    setAppFilter("all");
    if (omniAction.kind === "search") {
      setOmniQuery("");
    }
  }, [omniAction.kind]);

  const handleInstalled = useCallback(
    (result: InstallAppResult) => {
      setApps((prev) =>
        prev.map((item) => (item.id === result.app.id ? result.app : item)),
      );
      void refreshApps();
      void refreshSummary();
      void refreshStorage();
    },
    [refreshApps, refreshSummary, refreshStorage],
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
      setIconsByApp((prev) => {
        if (!(removedId in prev)) return prev;
        const copy = { ...prev };
        delete copy[removedId];
        return copy;
      });
      setJobTracking((prev) => {
        const hasActive = removedId in prev.activeJobsByApp;
        const hasLast = removedId in prev.lastJobsByApp;
        if (!hasActive && !hasLast) return prev;
        const nextActive = hasActive
          ? { ...prev.activeJobsByApp }
          : prev.activeJobsByApp;
        if (hasActive) delete nextActive[removedId];
        const nextLast = hasLast
          ? { ...prev.lastJobsByApp }
          : prev.lastJobsByApp;
        if (hasLast) delete nextLast[removedId];
        return {
          activeJobsByApp: nextActive,
          lastJobsByApp: nextLast,
        };
      });
      setPillActiveJobs((prev) =>
        prev.filter((job) => job.app_id !== removedId),
      );
      setPillPendingApprovals((prev) =>
        prev.filter((item) => item.app_id !== removedId),
      );
      void getDaemonStatus()
        .then((next) => {
          if (mountedRef.current) onStatusChange(next);
        })
        .catch(() => {});
      void refreshApps();
      void refreshSummary();
      void refreshStorage();
    },
    [onStatusChange, refreshApps, refreshSummary, refreshStorage],
  );

  return (
    <>
      <div className="flex h-full min-h-0 w-full flex-1 overflow-hidden">
        {viewMode === "settings" ? (
          <div className="min-h-0 flex-1 overflow-hidden">
            <SettingsView
              activeSection={settingsSection}
              onSelectSection={onSettingsSectionChange}
              status={status}
              settings={settings}
              runtimes={runtimes}
              storageUsage={storageUsage}
              storageLoading={storageLoading}
              storageError={storageError}
              themePreview={themePreview}
              pillState={pillState}
              configuredSecretKeys={configuredSecretKeys}
              currentLocale={currentLocale}
              appMeta={appMeta}
              updateState={updateState}
              appCount={apps.length}
              onLanguageSwitch={onLanguageSwitch}
              onSettingsChange={onSettingsChange}
              onUpdateStateChange={applyUpdateState}
              onSecretKeysChange={onSecretKeysChange}
              onThemePreviewChange={setThemePreview}
              onRefreshAll={handleRefreshAll}
              onRefreshStorage={() => void refreshStorage()}
            />
          </div>
        ) : (
          <div
            ref={homeScrollRef}
            className="fictil-scroll min-h-0 flex-1 overflow-y-auto"
          >
            <div className="mx-auto max-w-6xl space-y-7 px-5 py-6 sm:px-8 sm:py-7">
          {actionError && (
            <div
              role="alert"
              className="flex items-start gap-2.5 rounded-2xl border px-4 py-3 text-sm"
              style={{
                backgroundColor: "var(--fictil-danger-soft)",
                borderColor: "var(--fictil-danger)",
                color: "var(--fictil-danger)",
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

          {/* 1. Omni Command Bar */}
          <OmniCommandBar
            value={omniQuery}
            onChange={handleOmniQueryChange}
            submitting={omniSubmitting}
            elapsedSec={omniElapsedSec}
            error={omniError}
            onSubmitImport={(action) => void handleOmniSubmitImport(action)}
            onOpenImportModal={() => {
              setImportInitialTab(undefined);
              setImportOpen(true);
            }}
          />

          {/* 1b. Gentle Software Update Banner (dismissible per version for current session) */}
          {actionableUpdate &&
            updateState?.availableRelease &&
            dismissedUpdateVersion !== updateState.availableRelease.version && (
              <section
                aria-label={t("home.updateBanner.ariaLabel")}
                className="fictil-surface-elevated flex flex-wrap items-center justify-between gap-2.5 rounded-2xl border px-3.5 py-2"
                style={{
                  borderColor:
                    "color-mix(in oklab, var(--fictil-accent) 32%, var(--fictil-border))",
                  backgroundColor:
                    "color-mix(in oklab, var(--fictil-accent-soft) 52%, var(--fictil-surface))",
                }}
              >
                <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs">
                  <SparkIcon
                    className="h-3.5 w-3.5 shrink-0"
                    style={{ color: "var(--fictil-accent)" }}
                  />
                  <span className="font-semibold">
                    {updateState.status === "ready_to_install"
                      ? t("home.updateBanner.readyToInstall", {
                          version: updateState.availableRelease.version,
                        })
                      : t("home.updateBanner.available", {
                          version: updateState.availableRelease.version,
                        })}
                  </span>
                  {updateState.availableRelease.isPrerelease && (
                    <span
                      className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-amber-soft)",
                        color: "var(--fictil-amber)",
                      }}
                    >
                      {t("home.updateBanner.prereleaseBadge")}
                    </span>
                  )}
                </div>

                <div className="flex shrink-0 items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => {
                      onSettingsSectionChange("about");
                      onViewModeChange("settings");
                    }}
                    className="inline-flex min-h-7 items-center rounded-lg px-2.5 py-1 text-xs font-semibold transition"
                    style={{
                      backgroundColor: "var(--fictil-accent)",
                      color: "var(--fictil-accent-ink)",
                    }}
                  >
                    {t("home.updateBanner.viewAction")}
                  </button>
                  <button
                    type="button"
                    aria-label={t("home.updateBanner.dismissAria")}
                    onClick={() =>
                      setDismissedUpdateVersion(
                        updateState.availableRelease?.version ?? null,
                      )
                    }
                    className="inline-flex h-7 w-7 items-center justify-center rounded-lg transition hover:bg-[var(--fictil-surface)]"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    <CloseIcon className="h-3.5 w-3.5" />
                  </button>
                </div>
              </section>
            )}

          {/* 2. Conditional Pending Attention Strip */}
          {pendingItems.length > 0 && (
            <section
              aria-label={t("home.pendingBanner.title")}
              className="fictil-surface-elevated space-y-2.5 rounded-2xl px-4 py-3"
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2 text-xs font-semibold">
                  <SparkIcon
                    className="h-3.5 w-3.5 shrink-0"
                    style={{ color: "var(--fictil-amber)" }}
                  />
                  <span>{t("home.pendingBanner.title")}</span>
                </div>
                {pendingItems.length > 3 && (
                  <span
                    className="rounded-full px-2 py-0.5 text-[11px] font-medium"
                    style={{
                      backgroundColor: "var(--fictil-surface-muted)",
                      color: "var(--fictil-ink-muted)",
                    }}
                  >
                    {t("home.pendingBanner.moreCount", {
                      count: pendingItems.length - 3,
                    })}
                  </span>
                )}
              </div>

              <div className="flex flex-wrap items-center gap-2">
                {pendingItems.slice(0, 3).map((item) => {
                  const isApproval =
                    item.kind === "onboarding_approval" ||
                    item.kind === "companion_approval" ||
                    item.kind === "studio_assistant_approval";
                  const badgeText =
                    item.kind === "companion_approval"
                      ? t("home.pendingBanner.companionApprovalBadge")
                      : item.kind === "studio_assistant_approval"
                        ? t("home.pendingBanner.studioAssistantApprovalBadge")
                        : item.kind === "onboarding_approval"
                          ? t("home.pendingBanner.approvalBadge")
                          : t("home.pendingBanner.assemblingBadge");
                  const activeJob =
                    item.kind === "onboarding_job" && item.jobId
                      ? pillActiveJobs.find((job) => job.job_id === item.jobId)
                      : undefined;
                  const detailText =
                    item.kind === "onboarding_job"
                      ? activeJob?.phase.phase === "self_healing"
                        ? t("onboarding.phases.self_healing", {
                            round: activeJob.phase.round,
                            maxRounds: activeJob.phase.max_rounds,
                          })
                        : t(`onboarding.phases.${item.label}`, {
                            defaultValue: item.label,
                          })
                      : item.label;

                  return (
                    <button
                      key={item.id}
                      type="button"
                      disabled={
                        item.kind === "studio_assistant_approval"
                          ? false
                          : item.kind === "companion_approval"
                            ? busyAppId === item.appId
                            : !item.jobId
                      }
                      onClick={() => {
                        if (item.kind === "studio_assistant_approval") {
                          onAssistantOpenChange(true);
                        } else if (item.kind === "companion_approval") {
                          void handleOpenCompanionById(item.appId);
                        } else if (item.jobId) {
                          handleOpenProgress(item.jobId, item.appId);
                        }
                      }}
                      className="fictil-glass-btn inline-flex min-h-9 max-w-full items-center gap-2 rounded-xl px-3 py-1.5 text-left text-xs disabled:opacity-60"
                    >
                      <span
                        className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                        style={
                          isApproval
                            ? {
                                backgroundColor: "var(--fictil-amber-soft)",
                                color: "var(--fictil-amber)",
                              }
                            : {
                                backgroundColor: "var(--fictil-accent-soft)",
                                color: "var(--fictil-accent)",
                              }
                        }
                      >
                        {badgeText}
                      </span>
                      <span className="shrink-0 font-semibold">{item.appName}</span>
                      <span
                        className="min-w-0 max-w-[200px] truncate"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {detailText}
                      </span>
                    </button>
                  );
                })}
              </div>
            </section>
          )}

          {/* 3. My Apps Section */}
          <section className="space-y-4" aria-labelledby="app-library-heading">
            {ecosystemNotice && (
              <div
                role="status"
                aria-live="polite"
                className="fictil-surface-elevated flex flex-wrap items-center justify-between gap-2.5 rounded-2xl border px-3.5 py-2.5 text-xs"
                style={{
                  borderColor:
                    ecosystemNotice.tone === "warning"
                      ? "color-mix(in oklab, var(--fictil-amber) 45%, var(--fictil-border))"
                      : ecosystemNotice.tone === "success"
                        ? "color-mix(in oklab, var(--fictil-sage) 45%, var(--fictil-border))"
                        : "color-mix(in oklab, var(--fictil-accent) 32%, var(--fictil-border))",
                  backgroundColor:
                    ecosystemNotice.tone === "warning"
                      ? "var(--fictil-amber-soft)"
                      : ecosystemNotice.tone === "success"
                        ? "var(--fictil-sage-soft)"
                        : "var(--fictil-accent-soft)",
                }}
              >
                <span className="min-w-0 flex-1 break-words leading-relaxed font-medium">
                  {ecosystemNotice.text}
                </span>
                <div className="flex shrink-0 items-center gap-1.5">
                  {ecosystemNotice.conflictAppId && (
                    <button
                      type="button"
                      onClick={() => {
                        const targetId = ecosystemNotice.conflictAppId;
                        if (targetId) void handleOpenCompanionById(targetId);
                      }}
                      className="inline-flex min-h-7 items-center gap-1 rounded-lg px-2.5 py-1 text-xs font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-accent)",
                        color: "var(--fictil-accent-ink)",
                      }}
                    >
                      <SparkIcon className="h-3.5 w-3.5 shrink-0" />
                      <span>{t("ecosystem.syncOpenCompanion")}</span>
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => setEcosystemNotice(null)}
                    className="fictil-glass-btn shrink-0 rounded-lg px-2.5 py-1 text-xs font-semibold"
                  >
                    {t("ecosystem.dismiss")}
                  </button>
                </div>
              </div>
            )}
            {showWidgetSurfaceHint && (
              <div
                role="status"
                className="fictil-surface-elevated flex flex-wrap items-center justify-between gap-2.5 rounded-2xl border px-3.5 py-2.5 text-xs"
                style={{
                  borderColor:
                    "color-mix(in oklab, var(--fictil-accent) 28%, var(--fictil-border))",
                  backgroundColor:
                    "color-mix(in oklab, var(--fictil-accent-soft) 40%, var(--fictil-surface))",
                }}
              >
                <span className="min-w-0 flex-1 leading-relaxed">
                  {t("widgets.surfaceStorageHint")}
                </span>
                <button
                  type="button"
                  onClick={handleDismissWidgetSurfaceHint}
                  className="fictil-glass-btn shrink-0 rounded-lg px-2.5 py-1 text-xs font-semibold"
                >
                  {t("widgets.dismissHint")}
                </button>
              </div>
            )}
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex flex-wrap items-center gap-2.5">
                <h1
                  id="app-library-heading"
                  className="text-xl font-bold tracking-tight"
                >
                  {t("home.library.title")}
                </h1>

                <div
                  role="group"
                  aria-label={t("home.filters.label")}
                  className="flex flex-wrap items-center gap-1.5 sm:ms-1"
                >
                  {APP_FILTER_ORDER.map((tab) => {
                    const active = appFilter === tab;
                    const count = filterCounts[tab];
                    return (
                      <button
                        key={tab}
                        type="button"
                        aria-pressed={active}
                        onClick={() => setAppFilter(tab)}
                        className="inline-flex items-center gap-1.5 rounded-full px-3 py-1 text-xs font-semibold transition"
                        style={
                          active
                            ? {
                                backgroundColor: "var(--fictil-accent)",
                                color: "var(--fictil-accent-ink)",
                              }
                            : {
                                backgroundColor: "var(--fictil-surface-muted)",
                                color: "var(--fictil-ink-muted)",
                              }
                        }
                      >
                        {tab === "running" && count > 0 && (
                          <span
                            aria-hidden="true"
                            className="h-1.5 w-1.5 shrink-0 rounded-full"
                            style={{
                              backgroundColor: active
                                ? "var(--fictil-accent-ink)"
                                : "var(--fictil-sage)",
                              forcedColorAdjust: "none",
                            }}
                          />
                        )}
                        <span>{t(`home.filters.${tab}`)}</span>
                        <span className="font-mono-tech opacity-80">{count}</span>
                      </button>
                    );
                  })}
                </div>
              </div>

              <div className="flex items-center gap-2">
                {storageUsage && (
                  <button
                    type="button"
                    aria-label={t("home.library.storageCtaAria", {
                      size: formatBytes(storageUsage.total_bytes),
                    })}
                    onClick={() => {
                      onSettingsSectionChange("runtimes");
                      onViewModeChange("settings");
                    }}
                    className="fictil-glass-btn font-mono-tech inline-flex h-8 items-center gap-1.5 rounded-full px-3 text-xs font-medium"
                  >
                    <HardDriveIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{formatBytes(storageUsage.total_bytes)}</span>
                  </button>
                )}

                <button
                  type="button"
                  disabled={refreshing}
                  aria-label={t("common.refresh")}
                  title={t("common.refresh")}
                  onClick={handleRefreshAll}
                  className="fictil-win-btn inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-xl disabled:opacity-60"
                >
                  <RefreshIcon
                    className={`h-4 w-4 ${refreshing ? "motion-safe:animate-spin" : ""}`}
                  />
                </button>
              </div>
            </div>

            {appsLoading ? (
              <div
                className="fictil-surface-elevated flex items-center justify-center gap-2.5 rounded-2xl p-10 text-sm"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                <RefreshIcon
                  className="h-4 w-4 motion-safe:animate-spin"
                  style={{ color: "var(--fictil-accent)" }}
                />
                <span>{t("common.loading")}</span>
              </div>
            ) : apps.length === 0 ? (
              <div className="fictil-surface-elevated flex flex-col items-center justify-center rounded-2xl px-6 py-12 text-center">
                <div
                  className="flex h-12 w-12 items-center justify-center rounded-2xl"
                  style={{
                    backgroundColor: "var(--fictil-accent-soft)",
                    color: "var(--fictil-accent)",
                  }}
                >
                  <SparkIcon className="h-6 w-6" />
                </div>
                <h2 className="mt-4 text-base font-semibold">
                  {t("home.library.emptyTitle")}
                </h2>
                <p
                  className="mt-1.5 max-w-md text-sm leading-relaxed"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("home.library.emptyBody")}
                </p>
                <button
                  type="button"
                  onClick={() => {
                    setImportInitialTab(undefined);
                    setImportOpen(true);
                  }}
                  className="mt-5 inline-flex min-h-10 items-center gap-1.5 rounded-xl px-4 py-2 text-sm font-semibold transition"
                  style={{
                    backgroundColor: "var(--fictil-accent)",
                    color: "var(--fictil-accent-ink)",
                  }}
                >
                  <PlusIcon className="h-4 w-4" />
                  <span>{t("home.omni.moreImportCta")}</span>
                </button>
              </div>
            ) : filteredApps.length === 0 ? (
              <div className="fictil-surface-elevated flex flex-col items-center justify-center rounded-2xl px-6 py-10 text-center">
                <div
                  className="flex h-11 w-11 items-center justify-center rounded-2xl"
                  style={{
                    backgroundColor: "var(--fictil-surface-muted)",
                    color: "var(--fictil-ink-muted)",
                  }}
                >
                  <SearchIcon className="h-5 w-5" />
                </div>
                <h2 className="mt-3 text-sm font-semibold">
                  {t("home.library.noMatchTitle")}
                </h2>
                <p
                  className="mt-1 max-w-sm text-xs leading-relaxed"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("home.library.noMatchBody")}
                </p>
                <button
                  type="button"
                  onClick={handleClearFilters}
                  className="fictil-glass-btn mt-4 inline-flex h-9 items-center justify-center rounded-xl px-4 text-xs font-semibold"
                >
                  {t("home.filters.clearFilters")}
                </button>
              </div>
            ) : (
              <div className="grid grid-cols-[repeat(auto-fill,minmax(290px,1fr))] gap-4">
                {filteredApps.map((app) => {
                  const activeJobId = activeJobsByApp[app.id];
                  const lastJob = lastJobsByApp[app.id];
                  return (
                    <AppCard
                      key={app.id}
                      app={app}
                      iconDataUrl={iconsByApp[app.id]}
                      sizeBytes={storageByApp.get(app.id)?.total_bytes ?? null}
                      isRunning={runningAppSet.has(app.id)}
                      isBusy={busyAppId === app.id}
                      highlighted={highlightedAppId === app.id}
                      activeJobId={activeJobId}
                      viewJobId={activeJobId ?? lastJob?.jobId}
                      lastPhase={lastJob?.phase}
                      widget={widgetsByApp[app.id] ?? null}
                      onLaunch={(target) => void handleLaunchApp(target)}
                      onStop={(target) => void handleStopApp(target)}
                      onCustomize={(target) =>
                        void handleOpenCompanionById(target.id)
                      }
                      onLaunchAndCustomize={(target) =>
                        void handleLaunchAndCustomize(target)
                      }
                      onEnableWidget={(target) =>
                        void handleEnableWidget(target)
                      }
                      onDisableWidget={(target) =>
                        void handleDisableWidget(target)
                      }
                      onToggleWidgetLayer={(target, nextLayer) =>
                        void handleToggleWidgetLayer(target, nextLayer)
                      }
                      onToggleWidgetLocked={(target, nextLocked) =>
                        void handleToggleWidgetLocked(target, nextLocked)
                      }
                      onSwitchWidgetToWindow={(target) =>
                        void handleSwitchWidgetToWindow(target)
                      }
                      onInstall={(target) =>
                        setInstallTarget({ app: target, mode: "install" })
                      }
                      onManageShortcuts={(target) =>
                        setInstallTarget({ app: target, mode: "shortcuts" })
                      }
                      onOpenProgress={handleOpenProgress}
                      onRetryOnboarding={(appId) =>
                        void handleRetryOnboarding(appId)
                      }
                      onTroubleshootWithAi={(target, phase) =>
                        handleTroubleshootApp(target.id, phase)
                      }
                      onOpenLogs={handleOpenLogs}
                      onOpenSecrets={(target) =>
                        setSecretsTarget({
                          appId: target.id,
                          appName: target.name,
                        })
                      }
                      onOpenPermissions={(target) => setPermissionsTarget(target)}
                      onExportPackage={(target) => void handleExportPackage(target)}
                      onSyncUpstream={(target) => void handleSyncUpstream(target)}
                      onUninstall={(target) => setUninstallTarget(target)}
                    />
                  );
                })}
              </div>
            )}
          </section>

          {/* 4. Curated Gallery */}
          <CuratedGallery
            recipes={recipes}
            loading={recipesLoading}
            error={recipesError}
            category={recipeCategory}
            query={searchQuery}
            installingRecipeId={installingRecipeId}
            apps={apps}
            activeJobsByApp={activeJobsByApp}
            onCategoryChange={setRecipeCategory}
            onRetryLoad={() => void refreshRecipes()}
            onInstallRecipe={(recipe) => void handleInstallRecipe(recipe)}
            onFocusLibraryApp={handleFocusLibraryApp}
            onOpenProgress={handleOpenProgress}
            onRetryOnboarding={(appId) => void handleRetryOnboarding(appId)}
          />
            </div>
          </div>
        )}
        <StudioAssistantPanel
          open={viewMode === "home" && assistantOpen}
          apps={apps}
          appsLoaded={!appsLoading}
          activeJobs={activeJobsByApp}
          lastPhases={lastPhasesByApp}
          settings={settings}
          aiKeyConfigured={aiKeyConfigured}
          troubleshootTrigger={troubleshootTrigger}
          onClose={() => onAssistantOpenChange(false)}
          onOpenAiSettings={() => {
            onSettingsSectionChange("ai");
            onViewModeChange("settings");
          }}
          onSettingsChange={onSettingsChange}
          onStateMutated={handleAssistantStateMutated}
          onStatusSummaryChange={onAssistantStatusSummaryChange}
        />
      </div>

      {/* Preserved StageOverlay Modals & Drawers */}
      <ImportModal
        open={importOpen}
        initialTab={importInitialTab}
        onClose={() => {
          setImportOpen(false);
          setImportInitialTab(undefined);
        }}
        onImported={handleImported}
        onCreatedFromPrompt={(result) => void handleCreatedFromPrompt(result)}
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
        onTroubleshootWithAi={(targetAppId, phase) =>
          handleTroubleshootApp(targetAppId, phase)
        }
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
                      .then(() => {
                        void refreshApps();
                        void refreshSummary();
                      })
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

      {permissionsTarget && (
        <AppPermissionsModal
          open={Boolean(permissionsTarget)}
          appId={permissionsTarget.id}
          appName={permissionsTarget.name}
          advancedDeveloperMode={Boolean(settings.advancedDeveloperMode)}
          onClose={() => setPermissionsTarget(null)}
        />
      )}

      <NetworkAlertToast
        suppressed={Boolean(
          importOpen ||
            drawerOpen ||
            aiSettingsOpen ||
            secretsTarget ||
            permissionsTarget ||
            installTarget ||
            uninstallTarget ||
            logsTarget,
        )}
      />

      <AiSettingsModal
        open={aiSettingsOpen}
        settings={settings}
        onClose={() => setAiSettingsOpen(false)}
        onSettingsChange={onSettingsChange}
        onSecretKeysChange={onSecretKeysChange}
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
      <StageOverlay
        open={Boolean(logsTarget)}
        variant="dialog"
        canDismiss
        lightDismiss
        labelledBy={logsTitleId}
        initialFocusRef={logsTitleRef}
        onClose={() => setLogsTarget(null)}
      >
        <div
          className="flex shrink-0 items-start justify-between gap-4 border-b px-5 py-4"
          style={{ borderColor: "var(--fictil-border)" }}
        >
          <div className="min-w-0">
            <h1
              ref={logsTitleRef}
              id={logsTitleId}
              tabIndex={-1}
              className="truncate text-base font-bold"
            >
              {t("apps.logsModal.title")}
            </h1>
            {logsTarget && (
              <p
                className="font-mono-tech mt-0.5 truncate text-xs"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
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
                  borderColor: "var(--fictil-border-strong)",
                  backgroundColor: "var(--fictil-surface)",
                }}
              >
                <RefreshIcon
                  className={`h-3.5 w-3.5 ${logsLoading ? "motion-safe:animate-spin" : ""}`}
                />
                <span>{t("apps.logsModal.refresh")}</span>
              </button>
            )}
            <button
              type="button"
              aria-label={t("common.close")}
              onClick={() => setLogsTarget(null)}
              className="inline-flex h-9 w-9 items-center justify-center rounded-xl border"
              style={{
                borderColor: "var(--fictil-border)",
                backgroundColor: "var(--fictil-surface-muted)",
              }}
            >
              <CloseIcon className="h-4 w-4" />
            </button>
          </div>
        </div>

        <div className="fictil-scroll min-h-0 flex-1 overflow-y-auto p-5">
          {logsError ? (
            <div
              role="alert"
              className="rounded-xl border px-3.5 py-2.5 text-xs"
              style={{
                backgroundColor: "var(--fictil-danger-soft)",
                borderColor: "var(--fictil-danger)",
                color: "var(--fictil-danger)",
              }}
            >
              {logsError}
            </div>
          ) : logsLoading && logLines.length === 0 ? (
            <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("apps.logsModal.loading")}
            </p>
          ) : logLines.length === 0 ? (
            <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("apps.logsModal.empty")}
            </p>
          ) : (
            <div
              className="fictil-scroll font-mono-tech max-h-[55dvh] overflow-auto whitespace-pre-wrap break-words rounded-xl border p-3.5 text-[11px] leading-relaxed"
              style={{
                backgroundColor: "var(--fictil-surface-muted)",
                borderColor: "var(--fictil-border)",
              }}
            >
              {logLines.map((line, i) => (
                <div key={i}>{line}</div>
              ))}
              <div ref={logsEndRef} />
            </div>
          )}
        </div>
      </StageOverlay>
    </>
  );
}
