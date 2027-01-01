import { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  CheckIcon,
  CopyIcon,
  LaunchIcon,
  LockIcon,
  MoreHorizontalIcon,
  PackageIcon,
  PinIcon,
  PlayIcon,
  RefreshIcon,
  ShieldKeyIcon,
  ShortcutIcon,
  SparkIcon,
  StopIcon,
  TerminalIcon,
  TrashIcon,
} from "./Icons";
import { formatBytes } from "../lib/kilnApi";
import type {
  AppRecord,
  OnboardingPhase,
  WidgetLayer,
  WidgetSummary,
} from "../lib/kilnApi";

export interface AppCardProps {
  app: AppRecord;
  iconDataUrl?: string | null;
  sizeBytes?: number | null;
  isRunning: boolean;
  isBusy: boolean;
  highlighted?: boolean;
  activeJobId?: string;
  viewJobId?: string;
  lastPhase?: OnboardingPhase["phase"];
  widget?: WidgetSummary | null;
  onLaunch: (app: AppRecord) => void;
  onStop: (app: AppRecord) => void;
  onCustomize: (app: AppRecord) => void;
  onLaunchAndCustomize: (app: AppRecord) => void;
  onInstall: (app: AppRecord) => void;
  onManageShortcuts: (app: AppRecord) => void;
  onEnableWidget?: (app: AppRecord) => void;
  onDisableWidget?: (app: AppRecord) => void;
  onToggleWidgetLayer?: (app: AppRecord, nextLayer: WidgetLayer) => void;
  onToggleWidgetLocked?: (app: AppRecord, nextLocked: boolean) => void;
  onSwitchWidgetToWindow?: (app: AppRecord) => void;
  onOpenProgress: (jobId: string, appId: string) => void;
  onRetryOnboarding: (appId: string) => void;
  onTroubleshootWithAi?: (
    app: AppRecord,
    phase?: OnboardingPhase["phase"],
  ) => void;
  onOpenLogs: (app: AppRecord) => void;
  onOpenSecrets: (app: AppRecord) => void;
  onUninstall: (app: AppRecord) => void;
}

export function AppCard({
  app,
  iconDataUrl,
  sizeBytes,
  isRunning,
  isBusy,
  highlighted = false,
  activeJobId,
  viewJobId,
  lastPhase,
  widget,
  onLaunch,
  onStop,
  onCustomize,
  onLaunchAndCustomize,
  onInstall,
  onManageShortcuts,
  onEnableWidget,
  onDisableWidget,
  onToggleWidgetLayer,
  onToggleWidgetLocked,
  onSwitchWidgetToWindow,
  onOpenProgress,
  onRetryOnboarding,
  onTroubleshootWithAi,
  onOpenLogs,
  onOpenSecrets,
  onUninstall,
}: AppCardProps) {
  const { t } = useTranslation();
  const menuId = useId();
  const menuRef = useRef<HTMLDivElement | null>(null);
  const copyTimerRef = useRef<number | null>(null);
  const [copiedId, setCopiedId] = useState(false);
  const [failedIconUrl, setFailedIconUrl] = useState<string | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  const isUninstalling = app.state === "uninstalling";
  const isWebPinnable =
    app.kind === "web" &&
    (app.state === "draft" || app.state === "installed");
  const isWidgetActive = Boolean(isWebPinnable && widget?.active);
  const showImageIcon = Boolean(iconDataUrl && failedIconUrl !== iconDataUrl);
  const initialGlyph = app.name.trim().charAt(0).toUpperCase() || "?";
  const formattedSize =
    typeof sizeBytes === "number" && Number.isFinite(sizeBytes) && sizeBytes > 0
      ? formatBytes(sizeBytes)
      : null;

  const importingBadgeKey =
    app.state === "importing"
      ? activeJobId
        ? "importing"
        : lastPhase === "unsupported" ||
            lastPhase === "failed" ||
            lastPhase === "cancelled"
          ? lastPhase
          : "incomplete"
      : app.state;

  const statusLabel = isUninstalling
    ? t("apps.state.uninstalling")
    : isWidgetActive
      ? widget?.layer === "top"
        ? t("widgets.badge.pinnedTop")
        : t("widgets.badge.pinnedDesktop")
      : isRunning
        ? t("apps.status.running")
        : app.state === "installed"
          ? app.installedTag
            ? `${t("apps.state.installed")} · ${app.installedTag}`
            : t("apps.state.installed")
          : app.state === "importing"
            ? importingBadgeKey === "importing"
              ? t("apps.state.importing")
              : t(`apps.status.${importingBadgeKey}`)
            : t("apps.state.draft");

  const statusStyle = isUninstalling
    ? {
        backgroundColor: "var(--kiln-amber-soft)",
        color: "var(--kiln-amber)",
      }
    : isWidgetActive
      ? widget?.layer === "top"
        ? {
            backgroundColor: "var(--kiln-accent-soft)",
            color: "var(--kiln-accent)",
          }
        : {
            backgroundColor: "var(--kiln-sage-soft)",
            color: "var(--kiln-sage)",
          }
      : isRunning || app.state === "installed"
      ? {
          backgroundColor: "var(--kiln-sage-soft)",
          color: "var(--kiln-sage)",
        }
      : app.state === "draft"
        ? {
            backgroundColor: "var(--kiln-accent-soft)",
            color: "var(--kiln-accent)",
          }
        : importingBadgeKey === "importing"
          ? {
              backgroundColor: "var(--kiln-amber-soft)",
              color: "var(--kiln-amber)",
            }
          : importingBadgeKey === "unsupported" || importingBadgeKey === "failed"
            ? {
                backgroundColor: "var(--kiln-danger-soft)",
                color: "var(--kiln-danger)",
              }
            : {
                backgroundColor: "var(--kiln-surface-muted)",
                color: "var(--kiln-ink-muted)",
              };

  function closePopover() {
    try {
      menuRef.current?.hidePopover?.();
    } catch {
      // Ignore if popover is already closed or unsupported.
    }
  }

  async function handleCopyId() {
    if (typeof navigator === "undefined" || !navigator.clipboard?.writeText) {
      return;
    }
    try {
      await navigator.clipboard.writeText(app.id);
      setCopiedId(true);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        setCopiedId(false);
        copyTimerRef.current = null;
      }, 1500);
    } catch {
      // Clipboard may be unavailable outside secure contexts.
    }
  }

  const menuItemClass =
    "flex w-full items-center gap-2.5 rounded-xl px-3 py-2 text-left text-xs font-medium transition hover:bg-[var(--kiln-surface-muted)] disabled:cursor-not-allowed disabled:opacity-50";

  return (
    <article
      data-app-card-id={app.id}
      className={`kiln-surface-elevated flex flex-col justify-between gap-4 rounded-2xl p-4 sm:p-5 transition${highlighted ? " kiln-card-pulse" : ""}`}
    >
      {/* Top row: Icon + Name/Meta + Overflow popover */}
      <div className="flex items-start gap-3.5">
        <div
          className="kiln-app-icon-frame relative flex h-12 w-12 shrink-0 items-center justify-center rounded-2xl"
          style={
            showImageIcon
              ? undefined
              : {
                  backgroundColor: "var(--kiln-accent-soft)",
                  color: "var(--kiln-accent)",
                }
          }
        >
          {showImageIcon ? (
            <img
              src={iconDataUrl!}
              alt=""
              onError={() => setFailedIconUrl(iconDataUrl ?? null)}
              className="h-9 w-9 rounded-xl object-contain"
            />
          ) : (
            <span
              aria-hidden="true"
              className="text-lg font-bold tracking-tight select-none"
            >
              {initialGlyph}
            </span>
          )}

          {isRunning && !isUninstalling && (
            <span
              aria-hidden="true"
              className="kiln-status-breathe absolute -right-0.5 -bottom-0.5 h-3 w-3 rounded-full"
              style={{
                backgroundColor: "var(--kiln-sage)",
                border: "2px solid var(--kiln-surface)",
                forcedColorAdjust: "none",
              }}
            />
          )}
        </div>

        <div className="min-w-0 flex-1 space-y-1.5">
          <h3
            className="truncate text-[15px] font-bold tracking-tight"
            title={app.name}
          >
            {app.name}
          </h3>

          <div className="flex flex-wrap items-center gap-1.5">
            <span
              className="inline-flex items-center rounded-full px-2 py-0.5 text-[11px] font-semibold"
              style={statusStyle}
            >
              {statusLabel}
            </span>

            {app.state !== "importing" && (
              <span
                className="inline-flex items-center rounded-full px-2 py-0.5 text-[11px] font-medium"
                style={{
                  backgroundColor: "var(--kiln-surface-muted)",
                  color: "var(--kiln-ink-muted)",
                }}
              >
                {t(`apps.kind.${app.kind}`)}
              </span>
            )}

            {isWidgetActive && widget?.requires_backend && (
              <span
                className="inline-flex items-center rounded-full px-2 py-0.5 text-[11px] font-medium"
                style={{
                  backgroundColor: "var(--kiln-amber-soft)",
                  color: "var(--kiln-amber)",
                }}
              >
                {t("widgets.badge.backendService")}
              </span>
            )}

            {formattedSize && (
              <span
                className="font-mono-tech inline-flex items-center rounded-full px-2 py-0.5 text-[11px] font-medium"
                style={{
                  backgroundColor: "var(--kiln-surface-muted)",
                  color: "var(--kiln-ink-muted)",
                }}
              >
                {formattedSize}
              </span>
            )}

            {app.shortcutPaths.length > 0 && (
              <span
                className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium"
                style={{
                  backgroundColor: "var(--kiln-surface-muted)",
                  color: "var(--kiln-ink-muted)",
                }}
              >
                <ShortcutIcon className="h-3 w-3 shrink-0" />
                <span>
                  {t("home.card.shortcutCount", {
                    count: app.shortcutPaths.length,
                  })}
                </span>
              </span>
            )}
          </div>
        </div>

        <div className="shrink-0">
          <button
            type="button"
            aria-label={t("home.card.moreActionsAria", { name: app.name })}
            popoverTarget={menuId}
            className="kiln-win-btn flex h-8 w-8 items-center justify-center rounded-xl"
          >
            <MoreHorizontalIcon className="h-4 w-4" />
          </button>

          <div
            ref={menuRef}
            id={menuId}
            popover="auto"
            className="kiln-overflow-panel min-w-[200px] rounded-2xl p-1.5"
          >
            {isWebPinnable && !isWidgetActive && onEnableWidget && (
              <button
                type="button"
                disabled={isBusy}
                onClick={() => {
                  closePopover();
                  onEnableWidget(app);
                }}
                className={`${menuItemClass} flex-col items-start gap-0.5`}
                style={{ color: "var(--kiln-ink)" }}
              >
                <span className="flex items-center gap-2.5">
                  <PinIcon
                    className="h-4 w-4 shrink-0"
                    style={{ color: "var(--kiln-accent)" }}
                  />
                  <span>{t("widgets.actions.pinToDesktop")}</span>
                </span>
                {widget?.requires_backend && (
                  <span
                    className="ps-6 text-[10px] font-normal leading-snug"
                    style={{ color: "var(--kiln-amber)" }}
                  >
                    {t("widgets.backendHintShort")}
                  </span>
                )}
              </button>
            )}

            {isWidgetActive && onSwitchWidgetToWindow && (
              <button
                type="button"
                disabled={isBusy}
                onClick={() => {
                  closePopover();
                  onSwitchWidgetToWindow(app);
                }}
                className={menuItemClass}
                style={{ color: "var(--kiln-ink)" }}
              >
                <LaunchIcon
                  className="h-4 w-4 shrink-0"
                  style={{ color: "var(--kiln-accent)" }}
                />
                <span>{t("widgets.actions.switchToWindow")}</span>
              </button>
            )}

            {(app.state === "draft" || app.state === "installed") &&
              !isRunning &&
              !isWidgetActive && (
                <button
                  type="button"
                  disabled={isBusy}
                  onClick={() => {
                    closePopover();
                    onLaunchAndCustomize(app);
                  }}
                  className={menuItemClass}
                  style={{ color: "var(--kiln-ink)" }}
                >
                  <SparkIcon
                    className="h-4 w-4 shrink-0"
                    style={{ color: "var(--kiln-accent)" }}
                  />
                  <span>{t("home.card.launchAndCustomize")}</span>
                </button>
              )}

            {app.state === "installed" && (
              <button
                type="button"
                disabled={isBusy}
                onClick={() => {
                  closePopover();
                  onManageShortcuts(app);
                }}
                className={menuItemClass}
                style={{ color: "var(--kiln-ink)" }}
              >
                <ShortcutIcon
                  className="h-4 w-4 shrink-0"
                  style={{ color: "var(--kiln-ink-muted)" }}
                />
                <span>{t("apps.actions.shortcuts")}</span>
              </button>
            )}

            {app.state === "draft" && isRunning && (
              <button
                type="button"
                disabled={isBusy}
                onClick={() => {
                  closePopover();
                  onInstall(app);
                }}
                className={menuItemClass}
                style={{ color: "var(--kiln-ink)" }}
              >
                <PackageIcon
                  className="h-4 w-4 shrink-0"
                  style={{ color: "var(--kiln-accent)" }}
                />
                <span>{t("install.title")}</span>
              </button>
            )}

            {!isUninstalling && (
              <>
                {onTroubleshootWithAi && (
                  <button
                    type="button"
                    onClick={() => {
                      closePopover();
                      onTroubleshootWithAi(app, lastPhase);
                    }}
                    className={menuItemClass}
                    style={{ color: "var(--kiln-ink)" }}
                  >
                    <SparkIcon
                      className="h-4 w-4 shrink-0"
                      style={{ color: "var(--kiln-accent)" }}
                    />
                    <span>{t("studioAssistant.troubleshoot.menuAction")}</span>
                  </button>
                )}

                <button
                  type="button"
                  onClick={() => {
                    closePopover();
                    onOpenLogs(app);
                  }}
                  className={menuItemClass}
                  style={{ color: "var(--kiln-ink)" }}
                >
                  <TerminalIcon
                    className="h-4 w-4 shrink-0"
                    style={{ color: "var(--kiln-ink-muted)" }}
                  />
                  <span>{t("apps.actions.logs")}</span>
                </button>

                <button
                  type="button"
                  onClick={() => {
                    closePopover();
                    onOpenSecrets(app);
                  }}
                  className={menuItemClass}
                  style={{ color: "var(--kiln-ink)" }}
                >
                  <ShieldKeyIcon
                    className="h-4 w-4 shrink-0"
                    style={{ color: "var(--kiln-ink-muted)" }}
                  />
                  <span>{t("apps.actions.secrets")}</span>
                </button>
              </>
            )}

            <button
              type="button"
              onClick={() => {
                void handleCopyId();
              }}
              className={menuItemClass}
              style={{
                color: copiedId ? "var(--kiln-sage)" : "var(--kiln-ink)",
              }}
            >
              {copiedId ? (
                <CheckIcon className="h-4 w-4 shrink-0" />
              ) : (
                <CopyIcon
                  className="h-4 w-4 shrink-0"
                  style={{ color: "var(--kiln-ink-muted)" }}
                />
              )}
              <span className="font-mono-tech">
                {copiedId
                  ? t("home.card.copiedAppId")
                  : t("home.card.copyAppId")}
              </span>
            </button>

            <hr
              aria-hidden="true"
              className="my-1 border-0 border-t"
              style={{ borderColor: "var(--kiln-border)" }}
            />

            <button
              type="button"
              disabled={isBusy}
              onClick={() => {
                closePopover();
                onUninstall(app);
              }}
              className={menuItemClass}
              style={{ color: "var(--kiln-danger)" }}
            >
              <TrashIcon className="h-4 w-4 shrink-0" />
              <span>
                {isUninstalling
                  ? t("apps.actions.retryUninstall")
                  : t("apps.actions.uninstall")}
              </span>
            </button>
          </div>
        </div>
      </div>

      {/* Bottom row: unified-height primary actions */}
      <div className="flex flex-wrap items-center gap-2">
        {isUninstalling ? (
          <button
            type="button"
            disabled
            className="inline-flex h-9 w-full items-center justify-center gap-1.5 rounded-xl border px-3 text-xs font-semibold opacity-70"
            style={{
              backgroundColor: "var(--kiln-amber-soft)",
              borderColor: "color-mix(in oklab, var(--kiln-amber) 35%, transparent)",
              color: "var(--kiln-amber)",
            }}
          >
            <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />
            <span>{t("home.card.uninstalling")}</span>
          </button>
        ) : isWidgetActive ? (
          <>
            <button
              type="button"
              disabled={isBusy}
              onClick={() => onCustomize(app)}
              className="inline-flex h-9 min-w-0 flex-1 items-center justify-center gap-1.5 rounded-xl px-3 text-xs font-semibold transition disabled:opacity-55"
              style={{
                backgroundColor: "var(--kiln-accent)",
                color: "var(--kiln-accent-ink)",
              }}
            >
              <SparkIcon className="h-3.5 w-3.5 shrink-0" />
              <span className="truncate">{t("apps.actions.customize")}</span>
            </button>

            {onToggleWidgetLayer && (
              <button
                type="button"
                disabled={isBusy}
                aria-pressed={widget?.layer === "top"}
                aria-label={
                  widget?.layer === "top"
                    ? t("widgets.actions.setDesktop")
                    : t("widgets.actions.setTop")
                }
                title={
                  widget?.layer === "top"
                    ? t("widgets.actions.setDesktop")
                    : t("widgets.actions.setTop")
                }
                onClick={() =>
                  onToggleWidgetLayer(
                    app,
                    widget?.layer === "top" ? "desktop" : "top",
                  )
                }
                className="kiln-glass-btn inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl disabled:opacity-55"
                style={
                  widget?.layer === "top"
                    ? {
                        backgroundColor: "var(--kiln-accent-soft)",
                        color: "var(--kiln-accent)",
                      }
                    : undefined
                }
              >
                <PinIcon filled={widget?.layer === "top"} className="h-3.5 w-3.5" />
              </button>
            )}

            {onToggleWidgetLocked && (
              <button
                type="button"
                disabled={isBusy}
                aria-pressed={Boolean(widget?.locked)}
                aria-label={
                  widget?.locked
                    ? t("widgets.actions.unlock")
                    : t("widgets.actions.lock")
                }
                title={
                  widget?.locked
                    ? t("widgets.actions.unlock")
                    : t("widgets.actions.lock")
                }
                onClick={() => onToggleWidgetLocked(app, !widget?.locked)}
                className="kiln-glass-btn inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl disabled:opacity-55"
                style={
                  widget?.locked
                    ? {
                        backgroundColor: "var(--kiln-amber-soft)",
                        color: "var(--kiln-amber)",
                      }
                    : undefined
                }
              >
                <LockIcon locked={Boolean(widget?.locked)} className="h-3.5 w-3.5" />
              </button>
            )}

            {onDisableWidget && (
              <button
                type="button"
                disabled={isBusy}
                onClick={() => onDisableWidget(app)}
                aria-label={t("widgets.actions.unpinFromDesktop")}
                title={t("widgets.actions.unpinFromDesktop")}
                className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border transition disabled:opacity-55"
                style={{
                  borderColor:
                    "color-mix(in oklab, var(--kiln-danger) 42%, transparent)",
                  backgroundColor: "var(--kiln-danger-soft)",
                  color: "var(--kiln-danger)",
                }}
              >
                <StopIcon className="h-3.5 w-3.5" />
              </button>
            )}
          </>
        ) : isRunning ? (
          <>
            <button
              type="button"
              disabled={isBusy}
              onClick={() => onLaunch(app)}
              className="inline-flex h-9 min-w-0 flex-1 items-center justify-center gap-1.5 rounded-xl px-3 text-xs font-semibold transition disabled:opacity-55"
              style={{
                backgroundColor: "var(--kiln-accent)",
                color: "var(--kiln-accent-ink)",
              }}
            >
              <LaunchIcon className="h-3.5 w-3.5 shrink-0" />
              <span className="truncate">
                {app.kind === "web"
                  ? t("apps.actions.openWindow")
                  : t("apps.actions.focusWindow")}
              </span>
            </button>

            <button
              type="button"
              disabled={isBusy}
              onClick={() => onCustomize(app)}
              className="kiln-glass-btn-accent inline-flex h-9 min-w-0 flex-1 items-center justify-center gap-1.5 rounded-xl px-3 text-xs font-semibold disabled:opacity-55"
            >
              <SparkIcon className="h-3.5 w-3.5 shrink-0" />
              <span className="truncate">{t("apps.actions.customize")}</span>
            </button>

            <button
              type="button"
              disabled={isBusy}
              onClick={() => onStop(app)}
              aria-label={t("apps.actions.stop")}
              title={t("apps.actions.stop")}
              className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border transition disabled:opacity-55"
              style={{
                borderColor:
                  "color-mix(in oklab, var(--kiln-danger) 42%, transparent)",
                backgroundColor: "var(--kiln-danger-soft)",
                color: "var(--kiln-danger)",
              }}
            >
              <StopIcon className="h-3.5 w-3.5" />
            </button>
          </>
        ) : app.state === "installed" ? (
          <>
            <button
              type="button"
              disabled={isBusy}
              onClick={() => onLaunch(app)}
              className="inline-flex h-9 min-w-0 flex-1 items-center justify-center gap-1.5 rounded-xl px-3 text-xs font-semibold transition disabled:opacity-55"
              style={{
                backgroundColor: "var(--kiln-accent)",
                color: "var(--kiln-accent-ink)",
              }}
            >
              <PlayIcon className="h-3.5 w-3.5 shrink-0" />
              <span className="truncate">{t("apps.actions.launch")}</span>
            </button>
            {isWebPinnable && onEnableWidget && (
              <button
                type="button"
                disabled={isBusy}
                aria-label={t("widgets.actions.pinToDesktop")}
                title={
                  widget?.requires_backend
                    ? `${t("widgets.actions.pinToDesktop")} · ${t("widgets.backendHintShort")}`
                    : t("widgets.actions.pinToDesktop")
                }
                onClick={() => onEnableWidget(app)}
                className="kiln-glass-btn-accent inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl disabled:opacity-55"
              >
                <PinIcon className="h-3.5 w-3.5" />
              </button>
            )}
          </>
        ) : app.state === "draft" ? (
          <>
            <button
              type="button"
              disabled={isBusy}
              onClick={() => onLaunch(app)}
              className="inline-flex h-9 min-w-0 flex-1 items-center justify-center gap-1.5 rounded-xl px-3 text-xs font-semibold transition disabled:opacity-55"
              style={{
                backgroundColor: "var(--kiln-accent)",
                color: "var(--kiln-accent-ink)",
              }}
            >
              <PlayIcon className="h-3.5 w-3.5 shrink-0" />
              <span className="truncate">{t("apps.actions.launch")}</span>
            </button>

            <button
              type="button"
              disabled={isBusy}
              onClick={() => onInstall(app)}
              className="kiln-glass-btn-accent inline-flex h-9 shrink-0 items-center justify-center gap-1.5 rounded-xl px-3 text-xs font-semibold disabled:opacity-55"
            >
              <PackageIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{t("apps.actions.install")}</span>
            </button>

            {isWebPinnable && onEnableWidget && (
              <button
                type="button"
                disabled={isBusy}
                aria-label={t("widgets.actions.pinToDesktop")}
                title={
                  widget?.requires_backend
                    ? `${t("widgets.actions.pinToDesktop")} · ${t("widgets.backendHintShort")}`
                    : t("widgets.actions.pinToDesktop")
                }
                onClick={() => onEnableWidget(app)}
                className="kiln-glass-btn inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl disabled:opacity-55"
                style={{ color: "var(--kiln-accent)" }}
              >
                <PinIcon className="h-3.5 w-3.5" />
              </button>
            )}
          </>
        ) : activeJobId ? (
          <button
            type="button"
            onClick={() => onOpenProgress(activeJobId, app.id)}
            className="inline-flex h-9 min-w-0 flex-1 items-center justify-center gap-1.5 rounded-xl border px-3 text-xs font-semibold transition"
            style={{
              backgroundColor: "var(--kiln-amber-soft)",
              borderColor:
                "color-mix(in oklab, var(--kiln-amber) 36%, transparent)",
              color: "var(--kiln-amber)",
            }}
          >
            <RefreshIcon className="h-3.5 w-3.5 shrink-0 motion-safe:animate-spin" />
            <span className="truncate">{t("apps.actions.progress")}</span>
          </button>
        ) : (
          <>
            <button
              type="button"
              disabled={isBusy}
              onClick={() => onRetryOnboarding(app.id)}
              className="inline-flex h-9 min-w-0 flex-1 items-center justify-center gap-1.5 whitespace-nowrap rounded-xl px-3 text-xs font-semibold transition disabled:opacity-55"
              style={{
                backgroundColor: "var(--kiln-accent)",
                color: "var(--kiln-accent-ink)",
              }}
            >
              <RefreshIcon className="h-3.5 w-3.5 shrink-0" />
              <span className="truncate">{t("apps.actions.retryOnboarding")}</span>
            </button>

            {onTroubleshootWithAi && (
              <button
                type="button"
                onClick={() => onTroubleshootWithAi(app, lastPhase)}
                className="kiln-glass-btn-accent inline-flex h-9 shrink-0 items-center justify-center gap-1 whitespace-nowrap rounded-xl px-2.5 text-xs font-semibold"
              >
                <SparkIcon className="h-3.5 w-3.5 shrink-0" />
                <span>{t("studioAssistant.troubleshoot.cardAction")}</span>
              </button>
            )}

            {viewJobId && (
              <button
                type="button"
                onClick={() => onOpenProgress(viewJobId, app.id)}
                className="kiln-glass-btn inline-flex h-9 shrink-0 items-center justify-center whitespace-nowrap rounded-xl px-2.5 text-xs font-semibold"
              >
                {t("apps.actions.progress")}
              </button>
            )}
          </>
        )}
      </div>
    </article>
  );
}
