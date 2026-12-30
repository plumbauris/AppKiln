import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useTranslation } from "react-i18next";
import { AlertIcon, CheckIcon, CloseIcon, EyeIcon, ShieldKeyIcon } from "./Icons";
import {
  bindDialogLightDismiss,
  extractErrorMessage,
  getAppSecretStatus,
  revokeByokProxy,
  submitAppSecrets,
  validateCustomSecretPair,
} from "../lib/kilnApi";
import type { AppSecretStatus, SecretRequirement } from "../lib/kilnApi";

interface AppSecretsModalProps {
  open: boolean;
  appId: string;
  appName?: string;
  jobId?: string;
  pendingSecrets?: SecretRequirement[];
  onClose: () => void;
  onSaved: (byokEnabled: boolean) => void;
  onCancelOnboarding?: () => void;
}

export function AppSecretsModal({
  open,
  appId,
  appName,
  jobId,
  pendingSecrets,
  onClose,
  onSaved,
  onCancelOnboarding,
}: AppSecretsModalProps) {
  const { t } = useTranslation();
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const fetchSeqRef = useRef(0);
  const busyRef = useRef(false);

  const [status, setStatus] = useState<AppSecretStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [values, setValues] = useState<Record<string, string>>({});
  const [revealed, setRevealed] = useState<Record<string, boolean>>({});
  const [enableByok, setEnableByok] = useState(false);
  const [customKey, setCustomKey] = useState("");
  const [customValue, setCustomValue] = useState("");
  const [showCustomVal, setShowCustomVal] = useState(false);

  const [saving, setSaving] = useState(false);
  const [revoking, setRevoking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [successMsg, setSuccessMsg] = useState<string | null>(null);

  const busy = saving || revoking;
  const canSubmit = !busy && !loading && status !== null;

  useEffect(() => {
    busyRef.current = busy;
  }, [busy]);

  const titleId = useId();
  const customKeyId = useId();
  const customValId = useId();

  const loadStatus = useCallback(async (targetAppId: string) => {
    const seq = ++fetchSeqRef.current;
    setLoading(true);
    setFetchError(null);
    try {
      const res = await getAppSecretStatus(targetAppId);
      if (seq !== fetchSeqRef.current) return;
      setStatus(res);
      setEnableByok(res.byok_proxy_enabled);
    } catch (err) {
      if (seq !== fetchSeqRef.current) return;
      setStatus(null);
      setEnableByok(false);
      setFetchError(extractErrorMessage(err));
    } finally {
      if (seq === fetchSeqRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    if (open) {
      if (!dialog.open) {
        dialog.showModal();
        titleRef.current?.focus({ preventScroll: true });
      }
      if (bodyRef.current) {
        bodyRef.current.scrollTop = 0;
      }
      setStatus(null);
      setEnableByok(false);
      setFetchError(null);
      setValues({});
      setRevealed({});
      setCustomKey("");
      setCustomValue("");
      setShowCustomVal(false);
      setError(null);
      setSuccessMsg(null);
      if (appId) {
        void loadStatus(appId);
      }
    } else {
      fetchSeqRef.current += 1;
      if (dialog.open) {
        dialog.close();
      }
    }
  }, [open, appId, loadStatus]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const onDialogClose = () => {
      dialog.returnValue = "";
      if (open) {
        onClose();
      }
    };
    dialog.addEventListener("close", onDialogClose);
    const cleanup = bindDialogLightDismiss(dialog, () => {
      if (!busyRef.current) {
        dialog.close();
      }
    });
    return () => {
      dialog.removeEventListener("close", onDialogClose);
      cleanup?.();
    };
  }, [open, onClose]);

  const requirements = useMemo<SecretRequirement[]>(() => {
    const merged: SecretRequirement[] = [];
    const seen = new Set<string>();
    for (const item of [...(pendingSecrets ?? []), ...(status?.required ?? [])]) {
      if (!seen.has(item.env)) {
        seen.add(item.env);
        merged.push(item);
      }
    }
    return merged;
  }, [pendingSecrets, status?.required]);

  const configuredSet = useMemo(
    () => new Set(status?.configured_keys ?? []),
    [status?.configured_keys],
  );

  async function handleSubmit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setError(null);
    setSuccessMsg(null);

    const customErr = validateCustomSecretPair(customKey, customValue);
    if (customErr) {
      setError(t("secrets.errors.incompleteCustomEnv"));
      return;
    }

    const payload: Record<string, string> = {};
    for (const [k, v] of Object.entries(values)) {
      if (v.trim().length > 0) {
        payload[k] = v;
      }
    }
    const ck = customKey.trim();
    if (ck.length > 0 && customValue.trim().length > 0) {
      payload[ck] = customValue;
    }

    setSaving(true);
    try {
      const res = await submitAppSecrets(appId, payload, enableByok, jobId);
      setValues({});
      setCustomKey("");
      setCustomValue("");
      setSuccessMsg(t("secrets.savedToast"));
      const refreshed = await getAppSecretStatus(appId).catch(() => null);
      if (refreshed) {
        setStatus(refreshed);
        setEnableByok(refreshed.byok_proxy_enabled);
      } else {
        setStatus((prev) => (prev ? { ...prev, byok_proxy_enabled: res.byok_proxy_enabled } : prev));
      }
      onSaved(res.byok_proxy_enabled);
      if (jobId) {
        dialogRef.current?.close();
      }
    } catch (err) {
      setError(extractErrorMessage(err));
    } finally {
      setSaving(false);
    }
  }

  async function handleRevokeByok() {
    setError(null);
    setSuccessMsg(null);
    setRevoking(true);
    try {
      await revokeByokProxy(appId);
      setEnableByok(false);
      setStatus((prev) => (prev ? { ...prev, byok_proxy_enabled: false } : prev));
      onSaved(false);
    } catch (err) {
      setError(extractErrorMessage(err));
    } finally {
      setRevoking(false);
    }
  }

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby={titleId}
      className="kiln-dialog"
      onCancel={(e) => {
        if (busy) {
          e.preventDefault();
        }
      }}
      {...({ closedby: busy ? "none" : "any" } as Record<string, string>)}
    >
      <div
        className="flex items-start justify-between gap-4 border-b px-5 py-4 sm:px-6"
        style={{ borderColor: "var(--kiln-border)" }}
      >
        <div>
          <h1 ref={titleRef} id={titleId} tabIndex={-1} className="text-lg font-bold tracking-tight">
            {t("secrets.title")}
          </h1>
          <p className="mt-0.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
            {appName ? `${appName} (${appId})` : appId}
          </p>
        </div>
        <button
          type="button"
          disabled={busy}
          aria-label={t("common.close")}
          onClick={() => dialogRef.current?.close()}
          className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border transition disabled:opacity-60"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface-muted)",
          }}
        >
          <CloseIcon className="h-4 w-4" />
        </button>
      </div>

      <form onSubmit={handleSubmit} className="flex min-h-0 flex-1 flex-col">
        <div ref={bodyRef} className="min-h-0 flex-1 space-y-5 overflow-y-auto px-5 py-5 sm:px-6">
          <p
            className="flex items-start gap-2 rounded-xl px-3.5 py-2.5 text-xs leading-relaxed"
            style={{
              backgroundColor: "var(--kiln-surface-muted)",
              color: "var(--kiln-ink-muted)",
            }}
          >
            <ShieldKeyIcon className="mt-0.5 h-4 w-4 shrink-0" style={{ color: "var(--kiln-accent)" }} />
            <span>{jobId ? t("secrets.onboardingHint") : t("secrets.subtitle")}</span>
          </p>

          {fetchError && (
            <div
              role="alert"
              className="flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
              style={{
                backgroundColor: "var(--kiln-danger-soft)",
                borderColor: "var(--kiln-danger)",
                color: "var(--kiln-danger)",
              }}
            >
              <span className="flex items-start gap-2">
                <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
                <span>{fetchError}</span>
              </span>
              <button
                type="button"
                disabled={loading}
                onClick={() => void loadStatus(appId)}
                className="min-h-8 shrink-0 rounded-lg border px-2.5 py-1 text-xs font-semibold disabled:opacity-60"
                style={{
                  borderColor: "var(--kiln-danger)",
                  backgroundColor: "var(--kiln-surface)",
                  color: "var(--kiln-danger)",
                }}
              >
                {t("common.retry")}
              </button>
            </div>
          )}

          {error && (
            <div
              role="alert"
              className="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
              style={{
                backgroundColor: "var(--kiln-danger-soft)",
                borderColor: "var(--kiln-danger)",
                color: "var(--kiln-danger)",
              }}
            >
              <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
              <span>{error}</span>
            </div>
          )}

          {successMsg && (
            <div
              role="status"
              className="flex items-center gap-2 rounded-xl border px-3.5 py-2.5 text-xs font-medium"
              style={{
                backgroundColor: "var(--kiln-sage-soft)",
                borderColor: "var(--kiln-sage)",
                color: "var(--kiln-sage)",
              }}
            >
              <CheckIcon className="h-4 w-4 shrink-0" />
              <span>{successMsg}</span>
            </div>
          )}

          {/* Configured key name badges */}
          <section className="space-y-2">
            <h2 className="text-xs font-semibold uppercase tracking-wide" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("secrets.configuredTitle")}
            </h2>
            {loading ? (
              <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("common.loading")}
              </p>
            ) : !status ? (
              <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                —
              </p>
            ) : status.configured_keys.length === 0 ? (
              <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("secrets.configuredNone")}
              </p>
            ) : (
              <div className="flex flex-wrap gap-1.5">
                {status.configured_keys.map((key) => (
                  <span
                    key={key}
                    className="font-mono-tech inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                    style={{
                      backgroundColor: "var(--kiln-sage-soft)",
                      color: "var(--kiln-sage)",
                    }}
                  >
                    <CheckIcon className="h-3 w-3" />
                    <span>{key}</span>
                  </span>
                ))}
              </div>
            )}
          </section>

          {/* BYOK Proxy Toggle */}
          <section
            className="rounded-2xl border p-4"
            style={{
              borderColor: enableByok ? "var(--kiln-accent)" : "var(--kiln-border)",
              backgroundColor: enableByok ? "var(--kiln-accent-soft)" : "var(--kiln-surface)",
            }}
          >
            <div className="flex flex-wrap items-start justify-between gap-3">
              <label className="flex flex-1 cursor-pointer items-start gap-2.5">
                <input
                  type="checkbox"
                  checked={enableByok}
                  disabled={!canSubmit}
                  onChange={(e) => setEnableByok(e.target.checked)}
                  className="kiln-accent-check mt-0.5 h-4 w-4 shrink-0 disabled:opacity-60"
                />
                <span>
                  <span className="flex flex-wrap items-center gap-2 text-sm font-semibold">
                    <span>{t("secrets.byok.title")}</span>
                    {status?.byok_proxy_enabled && (
                      <span
                        className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                        style={{
                          backgroundColor: "var(--kiln-sage-soft)",
                          color: "var(--kiln-sage)",
                        }}
                      >
                        {t("secrets.byok.enabledBadge")}
                      </span>
                    )}
                  </span>
                  <span className="mt-1 block text-xs leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("secrets.byok.description")}
                  </span>
                </span>
              </label>

              {status?.byok_proxy_enabled && (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void handleRevokeByok()}
                  className="min-h-9 shrink-0 rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                  style={{
                    borderColor: "var(--kiln-danger)",
                    backgroundColor: "var(--kiln-surface)",
                    color: "var(--kiln-danger)",
                  }}
                >
                  {revoking ? t("secrets.byok.revoking") : t("secrets.byok.revoke")}
                </button>
              )}
            </div>
            {status !== null && !status.byok_supported && (
              <p
                role="note"
                className="mt-3 flex items-start gap-2 rounded-xl border px-3 py-2 text-xs leading-relaxed"
                style={{
                  borderColor: "var(--kiln-amber)",
                  backgroundColor: "var(--kiln-amber-soft)",
                  color: "var(--kiln-amber)",
                }}
              >
                <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
                <span>{t("secrets.byok.unsupportedProviderNotice")}</span>
              </p>
            )}
          </section>

          {/* Declared / detected secrets */}
          <section className="space-y-3">
            <h2 className="text-sm font-semibold">{t("secrets.requiredTitle")}</h2>
            {requirements.length === 0 ? (
              <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("secrets.requiredEmpty")}
              </p>
            ) : (
              requirements.map((req) => {
                const isConfigured = configuredSet.has(req.env);
                const isShown = Boolean(revealed[req.env]);
                const inputId = `secret-${appId}-${req.env}`;
                return (
                  <div key={req.env} className="space-y-1.5">
                    <div className="flex flex-wrap items-center gap-2">
                      <label htmlFor={inputId} className="font-mono-tech text-xs font-semibold">
                        {req.env}
                      </label>
                      <span className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                        {req.label}
                      </span>
                      {isConfigured && (
                        <span
                          className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                          style={{
                            backgroundColor: "var(--kiln-sage-soft)",
                            color: "var(--kiln-sage)",
                          }}
                        >
                          {t("secrets.configuredBadge")}
                        </span>
                      )}
                      {req.optional && (
                        <span
                          className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                          style={{
                            backgroundColor: "var(--kiln-surface-muted)",
                            color: "var(--kiln-ink-muted)",
                          }}
                        >
                          {t("secrets.optionalBadge")}
                        </span>
                      )}
                      {req.supportsByokProxy && (
                        <span
                          className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                          style={{
                            backgroundColor: "var(--kiln-accent-soft)",
                            color: "var(--kiln-accent)",
                          }}
                        >
                          {t("secrets.byokBadge")}
                        </span>
                      )}
                    </div>
                    <div className="flex items-stretch gap-2">
                      <input
                        id={inputId}
                        type={isShown ? "text" : "password"}
                        value={values[req.env] ?? ""}
                        autoComplete="new-password"
                        spellCheck={false}
                        autoCorrect="off"
                        autoCapitalize="none"
                        placeholder={
                          isConfigured
                            ? t("secrets.keepExistingPlaceholder")
                            : t("secrets.inputPlaceholder")
                        }
                        onChange={(e) =>
                          setValues((prev) => ({ ...prev, [req.env]: e.target.value }))
                        }
                        className="kiln-input font-mono-tech min-w-0 flex-1 rounded-xl px-3.5 py-2 text-sm"
                      />
                      <button
                        type="button"
                        aria-pressed={isShown}
                        aria-label={isShown ? t("secrets.hideValue") : t("secrets.showValue")}
                        onClick={() =>
                          setRevealed((prev) => ({ ...prev, [req.env]: !prev[req.env] }))
                        }
                        className="inline-flex min-w-10 items-center justify-center rounded-xl border px-2.5"
                        style={{
                          borderColor: "var(--kiln-border-strong)",
                          backgroundColor: "var(--kiln-surface-muted)",
                        }}
                      >
                        <EyeIcon off={isShown} className="h-4 w-4" />
                      </button>
                    </div>
                  </div>
                );
              })
            )}
          </section>

          {/* Optional custom env var */}
          <section className="space-y-2 border-t pt-4" style={{ borderColor: "var(--kiln-border)" }}>
            <h2 className="text-xs font-semibold">{t("secrets.customTitle")}</h2>
            <div className="grid gap-2 sm:grid-cols-[minmax(0,1fr)_minmax(0,1.4fr)_auto]">
              <label htmlFor={customKeyId} className="visually-hidden">
                {t("secrets.customKeyPlaceholder")}
              </label>
              <input
                id={customKeyId}
                type="text"
                value={customKey}
                spellCheck={false}
                autoComplete="off"
                placeholder={t("secrets.customKeyPlaceholder")}
                onChange={(e) => {
                  setCustomKey(e.target.value);
                  if (error) setError(null);
                }}
                className="kiln-input font-mono-tech rounded-xl px-3 py-2 text-xs"
              />
              <label htmlFor={customValId} className="visually-hidden">
                {t("secrets.customValuePlaceholder")}
              </label>
              <input
                id={customValId}
                type={showCustomVal ? "text" : "password"}
                value={customValue}
                autoComplete="new-password"
                spellCheck={false}
                placeholder={t("secrets.customValuePlaceholder")}
                onChange={(e) => {
                  setCustomValue(e.target.value);
                  if (error) setError(null);
                }}
                className="kiln-input font-mono-tech rounded-xl px-3 py-2 text-xs"
              />
              <button
                type="button"
                aria-pressed={showCustomVal}
                aria-label={showCustomVal ? t("secrets.hideValue") : t("secrets.showValue")}
                onClick={() => setShowCustomVal((prev) => !prev)}
                className="inline-flex min-h-9 min-w-10 items-center justify-center rounded-xl border px-2.5"
                style={{
                  borderColor: "var(--kiln-border-strong)",
                  backgroundColor: "var(--kiln-surface-muted)",
                }}
              >
                <EyeIcon off={showCustomVal} className="h-4 w-4" />
              </button>
            </div>
          </section>
        </div>

        <div
          className="flex flex-wrap items-center justify-between gap-2.5 border-t px-5 py-3.5 sm:px-6"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface-muted)",
          }}
        >
          <div>
            {jobId && onCancelOnboarding && (
              <button
                type="button"
                disabled={busy}
                onClick={() => {
                  onCancelOnboarding();
                  dialogRef.current?.close();
                }}
                className="min-h-10 rounded-xl border px-3.5 py-2 text-xs font-semibold transition disabled:opacity-60"
                style={{
                  borderColor: "var(--kiln-danger)",
                  backgroundColor: "var(--kiln-surface)",
                  color: "var(--kiln-danger)",
                }}
              >
                {t("secrets.cancelOnboarding")}
              </button>
            )}
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              disabled={busy}
              onClick={() => dialogRef.current?.close()}
              className="min-h-10 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
              style={{
                borderColor: "var(--kiln-border-strong)",
                backgroundColor: "var(--kiln-surface)",
              }}
            >
              {t("common.close")}
            </button>
            <button
              type="submit"
              disabled={!canSubmit}
              className="min-h-10 rounded-xl px-5 py-2 text-sm font-semibold transition disabled:opacity-60"
              style={{
                backgroundColor: "var(--kiln-accent)",
                color: "var(--kiln-accent-ink)",
              }}
            >
              {saving
                ? t("secrets.saving")
                : jobId
                  ? t("secrets.saveAndContinue")
                  : t("secrets.save")}
            </button>
          </div>
        </div>
      </form>
    </dialog>
  );
}
