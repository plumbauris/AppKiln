import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  CloseIcon,
  FolderIcon,
  GlobeIcon,
  LockIcon,
  PlusIcon,
  RefreshIcon,
  ShieldKeyIcon,
  TrashIcon,
} from "./Icons";
import { StageOverlay } from "./StageOverlay";
import {
  extractErrorMessage,
  getAppPermissions,
  getGuardStatus,
  grantAppFolder,
  installFictilGuard,
  listNetworkAuditEvents,
  normalizeDomainPatternInput,
  pickFolder,
  revokeAppFolder,
  runSecurityAudit,
  uninstallFictilGuard,
  updateAppPermissions,
} from "../lib/fictilApi";
import type {
  AppPermissionsView,
  AuditRiskLevel,
  FolderAccessMode,
  GuardStatus,
  IsolationLevel,
  NetworkAuditEvent,
  NetworkPolicy,
} from "../lib/fictilApi";

export interface AppPermissionsModalProps {
  open: boolean;
  appId: string;
  appName?: string;
  advancedDeveloperMode?: boolean;
  onClose: () => void;
}

const RISK_BADGE_STYLES: Record<
  AuditRiskLevel,
  { backgroundColor: string; color: string }
> = {
  green: {
    backgroundColor: "var(--fictil-sage-soft)",
    color: "var(--fictil-sage)",
  },
  yellow: {
    backgroundColor: "var(--fictil-amber-soft)",
    color: "var(--fictil-amber)",
  },
  red: {
    backgroundColor: "var(--fictil-danger-soft)",
    color: "var(--fictil-danger)",
  },
};

export function AppPermissionsModal({
  open,
  appId,
  appName,
  advancedDeveloperMode = false,
  onClose,
}: AppPermissionsModalProps) {
  const { t, i18n } = useTranslation();
  const titleId = useId();
  const domainInputId = useId();
  const hostConfirmDescId = useId();
  const hostConfirmCheckId = useId();
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const hostCancelBtnRef = useRef<HTMLButtonElement | null>(null);
  const mountedRef = useRef(true);

  const [perms, setPerms] = useState<AppPermissionsView | null>(null);
  const [auditEvents, setAuditEvents] = useState<NetworkAuditEvent[]>([]);
  const [guardStatus, setGuardStatus] = useState<GuardStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [auditing, setAuditing] = useState(false);
  const [guardBusy, setGuardBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [folderMode, setFolderMode] = useState<FolderAccessMode>("read_only");
  const [domainInput, setDomainInput] = useState("");
  const [domainError, setDomainError] = useState<string | null>(null);
  const [pendingHostLevel, setPendingHostLevel] = useState<
    "host_user" | "host_admin" | null
  >(null);
  const [hostConfirmChecked, setHostConfirmChecked] = useState(false);

  const isZh = i18n.language.toLowerCase().startsWith("zh");

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const loadAll = useCallback(async () => {
    if (!appId) return;
    setLoading(true);
    setError(null);
    try {
      const [nextPerms, events, guard] = await Promise.all([
        getAppPermissions(appId),
        listNetworkAuditEvents(appId, 40),
        getGuardStatus(),
      ]);
      if (!mountedRef.current) return;
      setPerms(nextPerms);
      setAuditEvents(events);
      setGuardStatus(guard);
    } catch (err) {
      if (mountedRef.current) {
        setError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setLoading(false);
      }
    }
  }, [appId]);

  useEffect(() => {
    if (open) {
      setPendingHostLevel(null);
      setHostConfirmChecked(false);
      void loadAll();
    }
  }, [open, loadAll]);

  useEffect(() => {
    if (pendingHostLevel) {
      window.requestAnimationFrame(() => {
        hostCancelBtnRef.current?.focus();
      });
    }
  }, [pendingHostLevel]);

  async function handleIsolationChange(next: IsolationLevel) {
    if (!perms || saving || perms.isolationLevel === next) return;
    if (next === "host_user" || next === "host_admin") {
      setPendingHostLevel(next);
      setHostConfirmChecked(false);
      return;
    }
    setPendingHostLevel(null);
    setHostConfirmChecked(false);
    setSaving(true);
    setError(null);
    try {
      const updated = await updateAppPermissions({
        appId,
        isolationLevel: next,
      });
      if (mountedRef.current) setPerms(updated);
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function handleConfirmHostIsolation() {
    if (!perms || !pendingHostLevel || !hostConfirmChecked || saving) return;
    const targetLevel = pendingHostLevel;
    setSaving(true);
    setError(null);
    try {
      const updated = await updateAppPermissions({
        appId,
        isolationLevel: targetLevel,
      });
      if (mountedRef.current) {
        setPerms(updated);
        setPendingHostLevel(null);
        setHostConfirmChecked(false);
      }
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function handleNetworkPolicyChange(next: NetworkPolicy) {
    if (!perms || saving) return;
    setSaving(true);
    setError(null);
    try {
      const updated = await updateAppPermissions({
        appId,
        networkPolicy: next,
      });
      if (mountedRef.current) setPerms(updated);
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function handleAddDomain(e: FormEvent) {
    e.preventDefault();
    if (!perms || saving) return;
    const normalized = normalizeDomainPatternInput(domainInput);
    if (!normalized) {
      setDomainError(t("security.modal.invalidDomain"));
      return;
    }
    setDomainError(null);
    setSaving(true);
    setError(null);
    try {
      const nextDomains = perms.allowedDomains.includes(normalized)
        ? perms.allowedDomains
        : [...perms.allowedDomains, normalized];
      const nextPolicy: NetworkPolicy =
        perms.networkPolicy === "offline" ? "allowlist" : perms.networkPolicy;
      const updated = await updateAppPermissions({
        appId,
        networkPolicy: nextPolicy,
        allowedDomains: nextDomains,
      });
      if (mountedRef.current) {
        setPerms(updated);
        setDomainInput("");
      }
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function handleRemoveAllowedDomain(domain: string) {
    if (!perms || saving) return;
    setSaving(true);
    setError(null);
    try {
      const updated = await updateAppPermissions({
        appId,
        allowedDomains: perms.allowedDomains.filter((d) => d !== domain),
      });
      if (mountedRef.current) setPerms(updated);
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function handleRemoveBlockedDomain(domain: string) {
    if (!perms || saving) return;
    setSaving(true);
    setError(null);
    try {
      const updated = await updateAppPermissions({
        appId,
        blockedDomains: perms.blockedDomains.filter((d) => d !== domain),
      });
      if (mountedRef.current) setPerms(updated);
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function handlePickAndGrantFolder() {
    if (saving) return;
    setError(null);
    try {
      const picked = await pickFolder();
      if (!picked || !mountedRef.current) return;
      setSaving(true);
      const updated = await grantAppFolder(appId, picked, folderMode);
      if (mountedRef.current) setPerms(updated);
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function handleToggleFolderMode(
    path: string,
    currentMode: FolderAccessMode,
  ) {
    if (saving) return;
    const nextMode: FolderAccessMode =
      currentMode === "read_only" ? "read_write" : "read_only";
    setSaving(true);
    setError(null);
    try {
      const updated = await grantAppFolder(appId, path, nextMode);
      if (mountedRef.current) setPerms(updated);
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function handleRevokeFolder(path: string) {
    if (saving) return;
    setSaving(true);
    setError(null);
    try {
      const updated = await revokeAppFolder(appId, path);
      if (mountedRef.current) setPerms(updated);
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function handleRunAudit() {
    if (auditing) return;
    setAuditing(true);
    setError(null);
    try {
      const report = await runSecurityAudit(appId);
      if (mountedRef.current) {
        setPerms((prev) => (prev ? { ...prev, securityAudit: report } : prev));
      }
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setAuditing(false);
    }
  }

  async function handleToggleGuard(install: boolean) {
    if (guardBusy) return;
    setGuardBusy(true);
    setError(null);
    try {
      const next = install
        ? await installFictilGuard()
        : await uninstallFictilGuard();
      if (mountedRef.current) {
        setGuardStatus(next);
        await loadAll();
      }
    } catch (err) {
      if (mountedRef.current) setError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setGuardBusy(false);
    }
  }

  const audit = perms?.securityAudit ?? null;

  return (
    <StageOverlay
      open={open}
      variant="dialog"
      canDismiss
      lightDismiss
      labelledBy={titleId}
      initialFocusRef={titleRef}
      panelClassName="max-w-2xl"
      onClose={onClose}
    >
      {/* Header */}
      <div
        className="flex shrink-0 items-start justify-between gap-4 border-b px-5 py-4"
        style={{ borderColor: "var(--fictil-border)" }}
      >
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <ShieldKeyIcon
              className="h-5 w-5 shrink-0"
              style={{ color: "var(--fictil-accent)" }}
            />
            <h1
              ref={titleRef}
              id={titleId}
              tabIndex={-1}
              className="truncate text-base font-bold"
            >
              {t("security.modal.title")}
            </h1>
          </div>
          <p
            className="mt-0.5 truncate text-xs"
            style={{ color: "var(--fictil-ink-muted)" }}
          >
            {appName ? `${appName} (${appId})` : appId} ·{" "}
            {t("security.modal.subtitle")}
          </p>
        </div>

        <div className="flex shrink-0 items-center gap-2">
          <button
            type="button"
            disabled={loading}
            aria-label={t("common.refresh")}
            onClick={() => void loadAll()}
            className="inline-flex h-9 w-9 items-center justify-center rounded-xl border disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-border)",
              backgroundColor: "var(--fictil-surface-muted)",
            }}
          >
            <RefreshIcon
              className={`h-4 w-4 ${loading ? "motion-safe:animate-spin" : ""}`}
            />
          </button>
          <button
            type="button"
            aria-label={t("common.close")}
            onClick={onClose}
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

      {/* Scrollable Body */}
      <div className="fictil-scroll min-h-0 flex-1 space-y-5 overflow-y-auto p-5">
        {error && (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
            style={{
              backgroundColor: "var(--fictil-danger-soft)",
              borderColor: "var(--fictil-danger)",
              color: "var(--fictil-danger)",
            }}
          >
            <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
            <span className="break-words">{error}</span>
          </div>
        )}

        {loading && !perms ? (
          <div
            className="flex items-center gap-2 py-8 text-xs"
            style={{ color: "var(--fictil-ink-muted)" }}
          >
            <RefreshIcon className="h-4 w-4 motion-safe:animate-spin" />
            <span>{t("security.modal.loading")}</span>
          </div>
        ) : perms ? (
          <>
            {/* 1. Isolation Level & Optional Guard */}
            <section className="space-y-2.5">
              <div className="flex items-center gap-2">
                <LockIcon
                  className="h-4 w-4 shrink-0"
                  style={{ color: "var(--fictil-accent)" }}
                />
                <h2 className="text-sm font-semibold">
                  {t("security.modal.isolationSection")}
                </h2>
              </div>

              <div className="grid gap-2 sm:grid-cols-2">
                {(
                  advancedDeveloperMode ||
                  perms.isolationLevel === "host_user" ||
                  perms.isolationLevel === "host_admin"
                    ? ([
                        "appcontainer",
                        "userland_compat",
                        "host_user",
                        "host_admin",
                      ] as const)
                    : (["appcontainer", "userland_compat"] as const)
                ).map((level) => {
                  const selected = perms.isolationLevel === level;
                  const isHostDanger =
                    level === "host_user" || level === "host_admin";
                  return (
                    <button
                      key={level}
                      type="button"
                      disabled={saving}
                      aria-pressed={selected}
                      onClick={() => void handleIsolationChange(level)}
                      className="rounded-xl border p-3 text-left transition disabled:opacity-60"
                      style={{
                        borderColor: selected
                          ? isHostDanger
                            ? "var(--fictil-danger)"
                            : "var(--fictil-accent)"
                          : isHostDanger
                            ? "color-mix(in oklab, var(--fictil-danger) 42%, var(--fictil-border))"
                            : "var(--fictil-border)",
                        backgroundColor: selected
                          ? isHostDanger
                            ? "var(--fictil-danger-soft)"
                            : "var(--fictil-accent-soft)"
                          : "var(--fictil-surface-muted)",
                      }}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span
                          className="text-xs font-semibold"
                          style={
                            isHostDanger
                              ? { color: "var(--fictil-danger)" }
                              : undefined
                          }
                        >
                          {t(`security.modal.isolation.${level}`)}
                        </span>
                        {selected && (
                          <CheckIcon
                            className="h-4 w-4 shrink-0"
                            style={{
                              color: isHostDanger
                                ? "var(--fictil-danger)"
                                : "var(--fictil-accent)",
                            }}
                          />
                        )}
                      </div>
                      <p
                        className="mt-1 text-[11px] leading-relaxed"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {t(`security.modal.isolation.${level}Desc`)}
                      </p>
                    </button>
                  );
                })}
              </div>

              {pendingHostLevel && (
                <div
                  role="alert"
                  className="space-y-3 rounded-xl border p-3.5 text-xs"
                  style={{
                    backgroundColor: "var(--fictil-danger-soft)",
                    borderColor: "var(--fictil-danger)",
                  }}
                >
                  <div className="flex items-start gap-2">
                    <AlertIcon
                      className="mt-0.5 h-4 w-4 shrink-0"
                      style={{ color: "var(--fictil-danger)" }}
                    />
                    <div className="min-w-0 space-y-1">
                      <p
                        className="font-bold"
                        style={{ color: "var(--fictil-danger)" }}
                      >
                        {t("security.modal.hostConfirm.title")}
                      </p>
                      <p
                        id={hostConfirmDescId}
                        className="leading-relaxed"
                        style={{ color: "var(--fictil-ink)" }}
                      >
                        {pendingHostLevel === "host_admin"
                          ? t("security.modal.hostConfirm.bodyAdmin")
                          : t("security.modal.hostConfirm.bodyUser")}
                      </p>
                    </div>
                  </div>

                  <div className="flex items-start gap-2">
                    <input
                      id={hostConfirmCheckId}
                      type="checkbox"
                      checked={hostConfirmChecked}
                      onChange={(e) => setHostConfirmChecked(e.target.checked)}
                      className="fictil-accent-check mt-0.5 h-4 w-4 shrink-0"
                    />
                    <label
                      htmlFor={hostConfirmCheckId}
                      className="cursor-pointer leading-relaxed font-medium"
                      style={{ color: "var(--fictil-ink)" }}
                    >
                      {t("security.modal.hostConfirm.checkbox")}
                    </label>
                  </div>

                  <div className="flex flex-wrap items-center justify-end gap-2">
                    <button
                      type="button"
                      disabled={!hostConfirmChecked || saving}
                      aria-describedby={hostConfirmDescId}
                      onClick={() => void handleConfirmHostIsolation()}
                      className="inline-flex min-h-8 items-center justify-center rounded-lg px-3 py-1.5 text-xs font-semibold text-white transition disabled:opacity-50"
                      style={{ backgroundColor: "var(--fictil-danger)" }}
                    >
                      {t("security.modal.hostConfirm.confirm")}
                    </button>
                    <button
                      ref={hostCancelBtnRef}
                      type="button"
                      disabled={saving}
                      onClick={() => {
                        setPendingHostLevel(null);
                        setHostConfirmChecked(false);
                      }}
                      className="inline-flex min-h-8 items-center justify-center rounded-lg border px-3 py-1.5 text-xs font-semibold"
                      style={{
                        borderColor: "var(--fictil-border-strong)",
                        backgroundColor: "var(--fictil-surface)",
                        color: "var(--fictil-ink)",
                      }}
                    >
                      {t("security.modal.hostConfirm.cancel")}
                    </button>
                  </div>
                </div>
              )}

              {perms.degradedReason === "fictil_guard_not_installed" && (
                <div
                  className="flex flex-col gap-2.5 rounded-xl border p-3 text-xs sm:flex-row sm:items-center sm:justify-between"
                  style={{
                    backgroundColor: "var(--fictil-amber-soft)",
                    borderColor:
                      "color-mix(in oklab, var(--fictil-amber) 45%, transparent)",
                  }}
                >
                  <p className="leading-relaxed" style={{ color: "var(--fictil-ink)" }}>
                    {t("security.modal.degradedBanner")}
                  </p>
                  <button
                    type="button"
                    disabled={guardBusy}
                    onClick={() => void handleToggleGuard(true)}
                    className="inline-flex min-h-8 shrink-0 items-center justify-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold disabled:opacity-60"
                    style={{
                      backgroundColor: "var(--fictil-accent)",
                      color: "var(--fictil-accent-ink)",
                    }}
                  >
                    {guardBusy
                      ? t("security.guard.installing")
                      : t("security.guard.install")}
                  </button>
                </div>
              )}
            </section>

            {/* 2. File Access & Host Folder Grants */}
            <section className="space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <FolderIcon
                    className="h-4 w-4 shrink-0"
                    style={{ color: "var(--fictil-accent)" }}
                  />
                  <h2 className="text-sm font-semibold">
                    {t("security.modal.filesSection")}
                  </h2>
                </div>
                <div className="flex items-center gap-2">
                  <select
                    aria-label={t("security.modal.addFolderModeLabel")}
                    value={folderMode}
                    onChange={(e) =>
                      setFolderMode(e.target.value as FolderAccessMode)
                    }
                    className="h-8 rounded-lg border px-2 text-xs"
                    style={{
                      borderColor: "var(--fictil-border-strong)",
                      backgroundColor: "var(--fictil-surface)",
                      color: "var(--fictil-ink)",
                    }}
                  >
                    <option value="read_only">
                      {t("security.modal.folderMode.read_only")}
                    </option>
                    <option value="read_write">
                      {t("security.modal.folderMode.read_write")}
                    </option>
                  </select>
                  <button
                    type="button"
                    disabled={saving}
                    onClick={() => void handlePickAndGrantFolder()}
                    className="inline-flex h-8 items-center gap-1 rounded-lg px-3 text-xs font-semibold disabled:opacity-60"
                    style={{
                      backgroundColor: "var(--fictil-accent)",
                      color: "var(--fictil-accent-ink)",
                    }}
                  >
                    <PlusIcon className="h-3.5 w-3.5" />
                    <span>{t("security.modal.addFolder")}</span>
                  </button>
                </div>
              </div>

              <p
                className="text-xs leading-relaxed"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("security.modal.filesHint")}
              </p>

              {perms.grantedFolders.length === 0 ? (
                <div
                  className="rounded-xl border border-dashed px-3.5 py-3 text-xs"
                  style={{
                    borderColor: "var(--fictil-border)",
                    color: "var(--fictil-ink-muted)",
                  }}
                >
                  {t("security.modal.folderEmpty")}
                </div>
              ) : (
                <ul className="space-y-1.5">
                  {perms.grantedFolders.map((folder) => (
                    <li
                      key={folder.path}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3 py-2 text-xs"
                      style={{
                        borderColor: "var(--fictil-border)",
                        backgroundColor: "var(--fictil-surface-muted)",
                      }}
                    >
                      <span
                        className="font-mono-tech min-w-0 flex-1 truncate"
                        title={folder.path}
                      >
                        {folder.path}
                      </span>
                      <div className="flex shrink-0 items-center gap-1.5">
                        <button
                          type="button"
                          disabled={saving}
                          onClick={() =>
                            void handleToggleFolderMode(folder.path, folder.mode)
                          }
                          className="rounded-lg border px-2 py-1 text-[11px] font-medium"
                          style={{
                            borderColor: "var(--fictil-border-strong)",
                            backgroundColor: "var(--fictil-surface)",
                          }}
                        >
                          {t(`security.modal.folderMode.${folder.mode}`)}
                        </button>
                        <button
                          type="button"
                          disabled={saving}
                          aria-label={`${t("security.modal.revokeFolder")} ${folder.path}`}
                          onClick={() => void handleRevokeFolder(folder.path)}
                          className="inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] font-medium"
                          style={{ color: "var(--fictil-danger)" }}
                        >
                          <TrashIcon className="h-3.5 w-3.5" />
                          <span>{t("security.modal.revokeFolder")}</span>
                        </button>
                      </div>
                    </li>
                  ))}
                </ul>
              )}
            </section>

            {/* 3. Network Access & Live Allowlist */}
            <section className="space-y-2.5">
              <div className="flex items-center gap-2">
                <GlobeIcon
                  className="h-4 w-4 shrink-0"
                  style={{ color: "var(--fictil-accent)" }}
                />
                <h2 className="text-sm font-semibold">
                  {t("security.modal.networkSection")}
                </h2>
              </div>
              <p
                className="text-xs leading-relaxed"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("security.modal.networkHint")}
              </p>

              <div className="grid gap-2 sm:grid-cols-3">
                {(["offline", "allowlist", "full"] as const).map((policy) => {
                  const active = perms.networkPolicy === policy;
                  return (
                    <button
                      key={policy}
                      type="button"
                      disabled={saving}
                      aria-pressed={active}
                      onClick={() => void handleNetworkPolicyChange(policy)}
                      className="rounded-xl border p-2.5 text-left transition disabled:opacity-60"
                      style={{
                        borderColor: active
                          ? "var(--fictil-accent)"
                          : "var(--fictil-border)",
                        backgroundColor: active
                          ? "var(--fictil-accent-soft)"
                          : "var(--fictil-surface-muted)",
                      }}
                    >
                      <div className="text-xs font-semibold">
                        {t(`security.modal.networkPolicy.${policy}`)}
                      </div>
                      <p
                        className="mt-0.5 text-[11px] leading-snug"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {t(`security.modal.networkPolicy.${policy}Desc`)}
                      </p>
                    </button>
                  );
                })}
              </div>

              <form onSubmit={(e) => void handleAddDomain(e)} className="flex gap-2">
                <input
                  id={domainInputId}
                  type="text"
                  value={domainInput}
                  onChange={(e) => {
                    setDomainInput(e.target.value);
                    if (domainError) setDomainError(null);
                  }}
                  placeholder={t("security.modal.domainPlaceholder")}
                  className="font-mono-tech h-9 min-w-0 flex-1 rounded-xl border px-3 text-xs"
                  style={{
                    borderColor: domainError
                      ? "var(--fictil-danger)"
                      : "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface)",
                    color: "var(--fictil-ink)",
                  }}
                />
                <button
                  type="submit"
                  disabled={saving || !domainInput.trim()}
                  className="inline-flex h-9 shrink-0 items-center gap-1 rounded-xl px-3.5 text-xs font-semibold disabled:opacity-50"
                  style={{
                    backgroundColor: "var(--fictil-accent)",
                    color: "var(--fictil-accent-ink)",
                  }}
                >
                  <PlusIcon className="h-3.5 w-3.5" />
                  <span>{t("security.modal.addDomain")}</span>
                </button>
              </form>
              {domainError && (
                <p className="text-[11px]" style={{ color: "var(--fictil-danger)" }}>
                  {domainError}
                </p>
              )}

              {/* Allowed Domains */}
              <div className="space-y-1.5">
                <h3
                  className="text-[11px] font-semibold"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("security.modal.allowedDomainsTitle")}
                </h3>
                {perms.allowedDomains.length === 0 ? (
                  <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("security.modal.allowedDomainsEmpty")}
                  </p>
                ) : (
                  <div className="flex flex-wrap gap-1.5">
                    {perms.allowedDomains.map((domain) => (
                      <span
                        key={domain}
                        className="font-mono-tech inline-flex items-center gap-1 rounded-full border px-2.5 py-1 text-[11px]"
                        style={{
                          borderColor: "var(--fictil-border-strong)",
                          backgroundColor: "var(--fictil-surface-muted)",
                        }}
                      >
                        <span>{domain}</span>
                        <button
                          type="button"
                          disabled={saving}
                          aria-label={`${t("security.modal.removeDomain")} ${domain}`}
                          onClick={() => void handleRemoveAllowedDomain(domain)}
                          className="rounded-full p-0.5 hover:opacity-75"
                        >
                          <CloseIcon className="h-3 w-3" />
                        </button>
                      </span>
                    ))}
                  </div>
                )}
              </div>

              {perms.sessionAllowedDomains.length > 0 && (
                <div className="space-y-1.5">
                  <h3
                    className="text-[11px] font-semibold"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {t("security.modal.sessionDomainsTitle")}
                  </h3>
                  <div className="flex flex-wrap gap-1.5">
                    {perms.sessionAllowedDomains.map((domain) => (
                      <span
                        key={domain}
                        className="font-mono-tech inline-flex items-center rounded-full px-2.5 py-1 text-[11px]"
                        style={{
                          backgroundColor: "var(--fictil-sage-soft)",
                          color: "var(--fictil-sage)",
                        }}
                      >
                        {domain}
                      </span>
                    ))}
                  </div>
                </div>
              )}

              {perms.blockedDomains.length > 0 && (
                <div className="space-y-1.5">
                  <h3
                    className="text-[11px] font-semibold"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {t("security.modal.blockedDomainsTitle")}
                  </h3>
                  <div className="flex flex-wrap gap-1.5">
                    {perms.blockedDomains.map((domain) => (
                      <span
                        key={domain}
                        className="font-mono-tech inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-[11px]"
                        style={{
                          backgroundColor: "var(--fictil-danger-soft)",
                          color: "var(--fictil-danger)",
                        }}
                      >
                        <span>{domain}</span>
                        <button
                          type="button"
                          disabled={saving}
                          aria-label={`${t("security.modal.removeDomain")} ${domain}`}
                          onClick={() => void handleRemoveBlockedDomain(domain)}
                          className="rounded-full p-0.5 hover:opacity-75"
                        >
                          <CloseIcon className="h-3 w-3" />
                        </button>
                      </span>
                    ))}
                  </div>
                </div>
              )}

              {/* Outbound Audit Log */}
              <div className="space-y-1.5 pt-1">
                <h3
                  className="text-[11px] font-semibold"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("security.modal.auditLogSection")}
                </h3>
                {auditEvents.length === 0 ? (
                  <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("security.modal.auditLogEmpty")}
                  </p>
                ) : (
                  <div
                    className="fictil-scroll max-h-36 overflow-y-auto rounded-xl border divide-y text-[11px]"
                    style={{
                      borderColor: "var(--fictil-border)",
                      backgroundColor: "var(--fictil-surface-muted)",
                    }}
                  >
                    {auditEvents.map((ev) => (
                      <div
                        key={ev.id}
                        className="flex items-center justify-between gap-2 px-3 py-1.5"
                      >
                        <span className="font-mono-tech min-w-0 flex-1 truncate">
                          {ev.host}
                          {ev.port ? `:${ev.port}` : ""}
                        </span>
                        <span
                          className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                          style={
                            ev.decision === "blocked"
                              ? {
                                  backgroundColor: "var(--fictil-danger-soft)",
                                  color: "var(--fictil-danger)",
                                }
                              : {
                                  backgroundColor: "var(--fictil-sage-soft)",
                                  color: "var(--fictil-sage)",
                                }
                          }
                        >
                          {t(`security.modal.decision.${ev.decision}`)}
                        </span>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            </section>

            {/* 4. Static Security Checkup */}
            <section className="space-y-2.5">
              <div className="flex items-center justify-between gap-2">
                <h2 className="text-sm font-semibold">
                  {t("security.modal.auditSection")}
                </h2>
                <button
                  type="button"
                  disabled={auditing}
                  onClick={() => void handleRunAudit()}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg border px-3 text-xs font-medium disabled:opacity-60"
                  style={{
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface)",
                  }}
                >
                  <RefreshIcon
                    className={`h-3.5 w-3.5 ${auditing ? "motion-safe:animate-spin" : ""}`}
                  />
                  <span>
                    {auditing
                      ? t("security.modal.runningAudit")
                      : t("security.modal.runAudit")}
                  </span>
                </button>
              </div>

              {!audit ? (
                <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                  {t("security.modal.auditEmpty")}
                </p>
              ) : (
                <div
                  className="space-y-2.5 rounded-xl border p-3.5"
                  style={{
                    borderColor: "var(--fictil-border)",
                    backgroundColor: "var(--fictil-surface-muted)",
                  }}
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span
                      className="inline-flex items-center rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                      style={RISK_BADGE_STYLES[audit.riskLevel]}
                    >
                      {t(`security.modal.auditRisk.${audit.riskLevel}`)}
                    </span>
                    <span
                      className="text-[11px]"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("security.modal.auditScannedFiles", {
                        count: audit.scannedFiles,
                      })}
                    </span>
                  </div>
                  <p className="text-xs leading-relaxed">
                    {isZh ? audit.summaryZh : audit.summaryEn}
                  </p>
                  {audit.requiresAdminManifest && (
                    <p
                      className="text-[11px] font-medium"
                      style={{ color: "var(--fictil-amber)" }}
                    >
                      {t("security.modal.auditRequiresAdmin")}
                    </p>
                  )}
                  {audit.findings.length > 0 && (
                    <ul className="space-y-1.5 pt-1">
                      {audit.findings.map((finding) => (
                        <li
                          key={finding.id}
                          className="rounded-lg border p-2.5 text-xs"
                          style={{
                            borderColor: "var(--fictil-border)",
                            backgroundColor: "var(--fictil-surface)",
                          }}
                        >
                          <div className="flex items-center justify-between gap-2">
                            <span className="font-semibold">
                              {isZh ? finding.titleZh : finding.titleEn}
                            </span>
                            <span
                              className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                              style={RISK_BADGE_STYLES[finding.severity]}
                            >
                              {t(`security.modal.auditRisk.${finding.severity}`)}
                            </span>
                          </div>
                          <p
                            className="mt-1 text-[11px] leading-relaxed"
                            style={{ color: "var(--fictil-ink-muted)" }}
                          >
                            {isZh ? finding.detailZh : finding.detailEn}
                          </p>
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
              )}
            </section>

            {/* 5. Compact Guard Status Footer */}
            {guardStatus && (
              <section
                className="flex flex-wrap items-center justify-between gap-3 rounded-xl border p-3 text-xs"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface-muted)",
                }}
              >
                <div className="min-w-0">
                  <div className="font-semibold">
                    {t("security.modal.guardSection")}
                  </div>
                  <div
                    className="mt-0.5 text-[11px]"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {guardStatus.pipeReachable
                      ? `${t("security.guard.statusRunning")} · ${t("security.guard.activeSummary", { apps: guardStatus.activeApps, filters: guardStatus.activeFilters })}`
                      : guardStatus.installed
                        ? t("security.guard.statusInstalledStopped")
                        : t("security.guard.statusNotInstalled")}
                  </div>
                </div>
                <button
                  type="button"
                  disabled={guardBusy}
                  onClick={() =>
                    void handleToggleGuard(!guardStatus.installed)
                  }
                  className="inline-flex h-8 shrink-0 items-center rounded-lg border px-3 text-xs font-semibold disabled:opacity-60"
                  style={{
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface)",
                  }}
                >
                  {guardBusy
                    ? guardStatus.installed
                      ? t("security.guard.uninstalling")
                      : t("security.guard.installing")
                    : guardStatus.installed
                      ? t("security.guard.uninstall")
                      : t("security.guard.install")}
                </button>
              </section>
            )}
          </>
        ) : null}
      </div>
    </StageOverlay>
  );
}
