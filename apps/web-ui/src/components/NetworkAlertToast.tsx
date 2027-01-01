import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { CloseIcon, ShieldKeyIcon } from "./Icons";
import {
  isDesktopRuntime,
  pollNetworkAlerts,
  resolveNetworkAlert,
} from "../lib/fictilApi";
import type { NetworkAlertAction, PendingNetworkAlert } from "../lib/fictilApi";

export interface NetworkAlertToastProps {
  /** Suppress rendering while a modal dialog is open so alerts never appear behind inert layers. */
  suppressed?: boolean;
  /** Compact layout for Fictil Pill popover. */
  compact?: boolean;
  pollIntervalMs?: number;
}

function announceToast(message: string, fallbackSetter: (msg: string) => void) {
  if (typeof document !== "undefined") {
    const docWithNotify = document as Document & {
      ariaNotify?: (text: string, opts?: { priority?: string }) => void;
    };
    if (typeof docWithNotify.ariaNotify === "function") {
      try {
        docWithNotify.ariaNotify(message, { priority: "normal" });
        return;
      } catch {
        // Fall through to live-region fallback.
      }
    }
  }
  fallbackSetter(message);
}

/**
 * Non-intrusive, persistent toast region surfacing live blocked outbound domain requests
 * with one-click Allow Once / Allow Always / Block Always actions (zero app restart).
 *
 * Follows Modern Web Guidance persistent-toast accessibility conventions:
 * - Never steals keyboard focus on appear
 * - Pre-populated live region / ariaNotify announcement with "Actions available" suffix
 * - Suppressed while a modal dialog is active
 */
export function NetworkAlertToast({
  suppressed = false,
  compact = false,
  pollIntervalMs = 2500,
}: NetworkAlertToastProps) {
  const { t } = useTranslation();
  const mountedRef = useRef(true);
  const announcedIdsRef = useRef<Set<string>>(new Set());

  const [alerts, setAlerts] = useState<PendingNetworkAlert[]>([]);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [liveAnnouncement, setLiveAnnouncement] = useState("");

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const refreshAlerts = useCallback(async () => {
    if (!isDesktopRuntime() || suppressed) return;
    try {
      const next = await pollNetworkAlerts();
      if (!mountedRef.current) return;
      setAlerts(next);

      for (const item of next) {
        if (!announcedIdsRef.current.has(item.id)) {
          announcedIdsRef.current.add(item.id);
          announceToast(
            t("security.alert.actionsAvailableAnnouncement", {
              app: item.appName,
              host: item.host,
            }),
            setLiveAnnouncement,
          );
        }
      }
    } catch {
      // Ignore transient IPC errors during daemon restart/idle.
    }
  }, [suppressed, t]);

  useEffect(() => {
    if (!isDesktopRuntime() || suppressed) return;
    void refreshAlerts();
    const timer = window.setInterval(() => {
      void refreshAlerts();
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  }, [pollIntervalMs, refreshAlerts, suppressed]);

  async function handleAction(
    alert: PendingNetworkAlert,
    action: NetworkAlertAction,
  ) {
    if (busyId) return;
    setBusyId(alert.id);
    try {
      await resolveNetworkAlert({
        alertId: alert.id,
        appId: alert.appId,
        host: alert.host,
        action,
      });
      if (mountedRef.current) {
        setAlerts((prev) => prev.filter((item) => item.id !== alert.id));
      }
    } catch {
      // Keep alert visible if resolution failed so user can retry.
    } finally {
      if (mountedRef.current) {
        setBusyId(null);
      }
    }
  }

  const visibleAlerts = suppressed ? [] : alerts.slice(0, compact ? 2 : 3);

  return (
    <>
      {/* Pre-populated screen-reader live region (fallback when ariaNotify is unavailable) */}
      <div className="sr-only" aria-live="polite" aria-atomic="true">
        {liveAnnouncement}
      </div>

      {visibleAlerts.length > 0 && (
        <div
          role="region"
          aria-label={t("security.alert.regionLabel")}
          className={
            compact
              ? "flex flex-col gap-1.5 px-3 py-1.5"
              : "pointer-events-none fixed right-4 bottom-4 z-30 flex w-[min(360px,calc(100vw-2rem))] flex-col gap-2"
          }
        >
          {visibleAlerts.map((alert) => {
            const isBusy = busyId === alert.id;
            return (
              <div
                key={alert.id}
                className="fictil-surface-elevated pointer-events-auto rounded-2xl border p-3 shadow-lg"
                style={{
                  borderColor:
                    "color-mix(in oklab, var(--fictil-amber) 45%, var(--fictil-border))",
                }}
              >
                <div className="flex items-start gap-2.5">
                  <ShieldKeyIcon
                    className="mt-0.5 h-4 w-4 shrink-0"
                    style={{ color: "var(--fictil-amber)" }}
                  />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center justify-between gap-2">
                      <p className="truncate text-xs font-semibold">
                        {t("security.alert.title", { app: alert.appName })}
                      </p>
                      <button
                        type="button"
                        disabled={isBusy}
                        aria-label={t("security.alert.dismiss")}
                        onClick={() => void handleAction(alert, "dismiss")}
                        className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-lg hover:opacity-75 disabled:opacity-50"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        <CloseIcon className="h-3.5 w-3.5" />
                      </button>
                    </div>
                    <p
                      className="font-mono-tech mt-0.5 truncate text-[11px]"
                      style={{ color: "var(--fictil-ink-muted)" }}
                      title={alert.host}
                    >
                      {t("security.alert.hostLine", { host: alert.host })}
                      {alert.count > 1
                        ? ` · ${t("security.alert.hitCount", { count: alert.count })}`
                        : ""}
                    </p>

                    <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
                      <button
                        type="button"
                        disabled={isBusy}
                        onClick={() => void handleAction(alert, "allow_once")}
                        className="rounded-lg border px-2 py-1 text-[11px] font-medium transition disabled:opacity-50"
                        style={{
                          borderColor: "var(--fictil-border-strong)",
                          backgroundColor: "var(--fictil-surface)",
                        }}
                      >
                        {t("security.alert.allowOnce")}
                      </button>
                      <button
                        type="button"
                        disabled={isBusy}
                        onClick={() => void handleAction(alert, "allow_always")}
                        className="rounded-lg px-2 py-1 text-[11px] font-semibold transition disabled:opacity-50"
                        style={{
                          backgroundColor: "var(--fictil-accent)",
                          color: "var(--fictil-accent-ink)",
                        }}
                      >
                        {t("security.alert.allowAlways")}
                      </button>
                      <button
                        type="button"
                        disabled={isBusy}
                        onClick={() => void handleAction(alert, "block_always")}
                        className="rounded-lg px-2 py-1 text-[11px] font-medium transition disabled:opacity-50"
                        style={{
                          backgroundColor: "var(--fictil-danger-soft)",
                          color: "var(--fictil-danger)",
                        }}
                      >
                        {t("security.alert.blockAlways")}
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </>
  );
}
