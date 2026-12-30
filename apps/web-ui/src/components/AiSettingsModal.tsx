import { useEffect, useId, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useTranslation } from "react-i18next";
import { AlertIcon, CheckIcon, CloseIcon, EyeIcon, ShieldKeyIcon } from "./Icons";
import {
  AI_OPENAI_PRESETS,
  AI_PROVIDER_DEFAULT_BASE_URLS,
  AI_PROVIDER_SECRET_KEYS,
  bindDialogLightDismiss,
  extractErrorMessage,
  getDefaultModelForProvider,
  listSecretKeys,
  saveByokSecret,
  saveSettings,
} from "../lib/kilnApi";
import type { AiProviderKind, Settings } from "../lib/kilnApi";

interface AiSettingsModalProps {
  open: boolean;
  settings: Settings;
  onClose: () => void;
  onSettingsChange: (next: Settings) => void;
}

const PROVIDERS: readonly AiProviderKind[] = [
  "openai_compatible",
  "anthropic",
  "gemini",
] as const;

export function AiSettingsModal({
  open,
  settings,
  onClose,
  onSettingsChange,
}: AiSettingsModalProps) {
  const { t } = useTranslation();
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const wasOpenRef = useRef(false);
  const savingRef = useRef(false);
  const keysSeqRef = useRef(0);

  const initialProvider: AiProviderKind = settings.ai?.provider ?? "openai_compatible";
  const [provider, setProvider] = useState<AiProviderKind>(initialProvider);
  const [baseUrl, setBaseUrl] = useState(settings.ai?.baseUrl ?? "");
  const [model, setModel] = useState(
    settings.ai?.model || getDefaultModelForProvider(initialProvider),
  );
  const [apiKey, setApiKey] = useState("");
  const [showKey, setShowKey] = useState(false);

  const [configuredKeys, setConfiguredKeys] = useState<string[]>([]);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedMsg, setSavedMsg] = useState<string | null>(null);

  useEffect(() => {
    savingRef.current = saving;
  }, [saving]);

  const titleId = useId();
  const baseUrlId = useId();
  const modelId = useId();
  const apiKeyId = useId();

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    if (open) {
      if (!dialog.open) {
        dialog.showModal();
        titleRef.current?.focus({ preventScroll: true });
      }
      if (!wasOpenRef.current) {
        wasOpenRef.current = true;
        if (bodyRef.current) {
          bodyRef.current.scrollTop = 0;
        }
        const nextProvider: AiProviderKind = settings.ai?.provider ?? "openai_compatible";
        setProvider(nextProvider);
        setBaseUrl(settings.ai?.baseUrl ?? "");
        setModel(settings.ai?.model || getDefaultModelForProvider(nextProvider));
        setApiKey("");
        setShowKey(false);
        setError(null);
        setSavedMsg(null);
        const seq = ++keysSeqRef.current;
        void listSecretKeys()
          .then((keys) => {
            if (seq === keysSeqRef.current) {
              setConfiguredKeys(keys);
            }
          })
          .catch(() => {
            if (seq === keysSeqRef.current) {
              setConfiguredKeys([]);
            }
          });
      }
    } else {
      wasOpenRef.current = false;
      keysSeqRef.current += 1;
      if (dialog.open) {
        dialog.close();
      }
    }
  }, [open, settings.ai]);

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
      if (!savingRef.current) {
        dialog.close();
      }
    });
    return () => {
      dialog.removeEventListener("close", onDialogClose);
      cleanup?.();
    };
  }, [open, onClose]);

  const activeSecretKey = AI_PROVIDER_SECRET_KEYS[provider];
  const keyIsConfigured = configuredKeys.includes(activeSecretKey);

  function handleProviderChange(nextProvider: AiProviderKind) {
    if (nextProvider === provider) return;
    setProvider(nextProvider);
    setBaseUrl("");
    setModel(getDefaultModelForProvider(nextProvider));
    setSavedMsg(null);
    setError(null);
  }

  async function handleSubmit(event: FormEvent) {
    event.preventDefault();
    setError(null);
    setSavedMsg(null);
    setSaving(true);
    try {
      const trimmedKey = apiKey.trim();
      if (trimmedKey.length > 0) {
        await saveByokSecret(activeSecretKey, trimmedKey);
        setApiKey("");
        const refreshedKeys = await listSecretKeys().catch(() => [
          ...new Set([...configuredKeys, activeSecretKey]),
        ]);
        setConfiguredKeys(refreshedKeys);
      }

      const effectiveModel = model.trim() || getDefaultModelForProvider(provider);
      const next = await saveSettings({
        ai: {
          provider,
          model: effectiveModel,
          baseUrl: baseUrl.trim() || null,
        },
      });
      setModel(effectiveModel);
      onSettingsChange(next);
      setSavedMsg(t("aiSettings.savedToast"));
    } catch (err) {
      setError(extractErrorMessage(err));
    } finally {
      setSaving(false);
    }
  }

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby={titleId}
      className="kiln-dialog"
      onCancel={(e) => {
        if (saving) {
          e.preventDefault();
        }
      }}
      {...({ closedby: saving ? "none" : "any" } as Record<string, string>)}
    >
      <div
        className="flex items-start justify-between gap-4 border-b px-5 py-4 sm:px-6"
        style={{ borderColor: "var(--kiln-border)" }}
      >
        <div>
          <h1 ref={titleRef} id={titleId} tabIndex={-1} className="text-lg font-bold tracking-tight">
            {t("aiSettings.title")}
          </h1>
          <p className="mt-0.5 text-xs leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("aiSettings.subtitle")}
          </p>
        </div>
        <button
          type="button"
          disabled={saving}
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

          {savedMsg && (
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
              <span>{savedMsg}</span>
            </div>
          )}

          <fieldset className="grid gap-2.5 border-0 p-0 sm:grid-cols-3">
            <legend className="mb-2 text-sm font-medium">
              {t("aiSettings.providerLegend")}
            </legend>
            {PROVIDERS.map((item) => {
              const active = provider === item;
              const secretKey = AI_PROVIDER_SECRET_KEYS[item];
              const isSet = configuredKeys.includes(secretKey);
              return (
                <label
                  key={item}
                  className="flex cursor-pointer flex-col justify-between gap-2 rounded-xl border p-3 transition"
                  style={{
                    borderColor: active ? "var(--kiln-accent)" : "var(--kiln-border)",
                    backgroundColor: active
                      ? "var(--kiln-accent-soft)"
                      : "var(--kiln-surface)",
                  }}
                >
                  <div>
                    <span className="flex items-start gap-2 text-xs font-semibold sm:text-sm">
                      <input
                        type="radio"
                        name="aiProvider"
                        value={item}
                        checked={active}
                        onChange={() => handleProviderChange(item)}
                        className="kiln-accent-check mt-0.5 h-4 w-4 shrink-0"
                      />
                      <span>{t(`aiSettings.providers.${item}`)}</span>
                    </span>
                    <p
                      className="mt-1 text-[11px] leading-snug"
                      style={{ color: "var(--kiln-ink-muted)" }}
                    >
                      {t(`aiSettings.providers.${item}Hint`)}
                    </p>
                  </div>
                  <span
                    className="font-mono-tech self-start rounded-full px-2 py-0.5 text-[10px] font-semibold"
                    style={
                      isSet
                        ? {
                            backgroundColor: "var(--kiln-sage-soft)",
                            color: "var(--kiln-sage)",
                          }
                        : {
                            backgroundColor: "var(--kiln-surface-muted)",
                            color: "var(--kiln-ink-muted)",
                          }
                    }
                  >
                    {secretKey}
                  </span>
                </label>
              );
            })}
          </fieldset>

          {provider === "openai_compatible" && (
            <div className="space-y-2">
              <p className="text-xs font-medium" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("aiSettings.presetsLabel")}
              </p>
              <div className="flex flex-wrap gap-2">
                {AI_OPENAI_PRESETS.map((preset) => {
                  const active = baseUrl.trim() === preset.baseUrl;
                  return (
                    <button
                      key={preset.id}
                      type="button"
                      onClick={() => {
                        setBaseUrl(preset.baseUrl);
                        setModel(preset.model);
                        setSavedMsg(null);
                      }}
                      className="rounded-lg border px-3 py-1.5 text-xs font-semibold transition"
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
                      {preset.label}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          <div className="grid gap-4 sm:grid-cols-2">
            <div>
              <label htmlFor={baseUrlId} className="mb-1.5 block text-xs font-semibold">
                {t("aiSettings.baseUrlLabel")}
              </label>
              <input
                id={baseUrlId}
                type="url"
                value={baseUrl}
                spellCheck={false}
                autoComplete="off"
                placeholder={AI_PROVIDER_DEFAULT_BASE_URLS[provider]}
                onChange={(e) => setBaseUrl(e.target.value)}
                className="kiln-input font-mono-tech w-full rounded-xl px-3.5 py-2 text-xs"
              />
            </div>

            <div>
              <label htmlFor={modelId} className="mb-1.5 block text-xs font-semibold">
                {t("aiSettings.modelLabel")}
              </label>
              <input
                id={modelId}
                type="text"
                value={model}
                spellCheck={false}
                autoComplete="off"
                placeholder={getDefaultModelForProvider(provider)}
                onChange={(e) => setModel(e.target.value)}
                className="kiln-input font-mono-tech w-full rounded-xl px-3.5 py-2 text-xs"
              />
            </div>
          </div>

          <div className="space-y-1.5 border-t pt-4" style={{ borderColor: "var(--kiln-border)" }}>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <label htmlFor={apiKeyId} className="text-xs font-semibold">
                {t("aiSettings.apiKeyLabel")}
              </label>
              <span
                className="font-mono-tech inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[10px] font-semibold"
                style={
                  keyIsConfigured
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
                {keyIsConfigured && <CheckIcon className="h-3 w-3" />}
                <span>
                  {keyIsConfigured
                    ? t("aiSettings.configuredBadge", { key: activeSecretKey })
                    : t("aiSettings.notConfiguredBadge", { key: activeSecretKey })}
                </span>
              </span>
            </div>
            <div className="flex items-stretch gap-2">
              <input
                id={apiKeyId}
                type={showKey ? "text" : "password"}
                value={apiKey}
                autoComplete="new-password"
                spellCheck={false}
                autoCorrect="off"
                autoCapitalize="none"
                placeholder={t("aiSettings.apiKeyPlaceholder")}
                onChange={(e) => setApiKey(e.target.value)}
                className="kiln-input font-mono-tech min-w-0 flex-1 rounded-xl px-3.5 py-2 text-sm"
              />
              <button
                type="button"
                aria-pressed={showKey}
                aria-label={showKey ? t("aiSettings.hideKey") : t("aiSettings.showKey")}
                onClick={() => setShowKey((prev) => !prev)}
                className="inline-flex min-w-10 items-center justify-center rounded-xl border px-2.5"
                style={{
                  borderColor: "var(--kiln-border-strong)",
                  backgroundColor: "var(--kiln-surface-muted)",
                }}
              >
                <EyeIcon off={showKey} className="h-4 w-4" />
              </button>
            </div>
            <p className="flex items-center gap-1.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
              <ShieldKeyIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{t("aiSettings.securityNote")}</span>
            </p>
          </div>
        </div>

        <div
          className="flex items-center justify-end gap-2.5 border-t px-5 py-3.5 sm:px-6"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface-muted)",
          }}
        >
          <button
            type="button"
            disabled={saving}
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
            disabled={saving}
            className="min-h-10 rounded-xl px-5 py-2 text-sm font-semibold transition disabled:opacity-60"
            style={{
              backgroundColor: "var(--kiln-accent)",
              color: "var(--kiln-accent-ink)",
            }}
          >
            {saving ? t("aiSettings.saving") : t("aiSettings.save")}
          </button>
        </div>
      </form>
    </dialog>
  );
}
