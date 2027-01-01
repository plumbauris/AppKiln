import { useEffect, useId, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  EyeIcon,
  FolderIcon,
  GlobeIcon,
  ShieldKeyIcon,
} from "../components/Icons";
import {
  BYOK_SECRET_KEYS,
  CHINA_MIRROR_URLS,
  configureFictilRoot,
  extractErrorMessage,
  getFictilRootValidationError,
  saveByokSecret,
  saveSettings,
  suggestFictilRoot,
  validateFictilRoot,
} from "../lib/fictilApi";
import type {
  ByokProvider,
  DaemonStatus,
  MirrorPreset,
  Settings,
  UiLanguage,
} from "../lib/fictilApi";

type StepIndex = 0 | 1 | 2;

interface OnboardingWizardProps {
  language: UiLanguage;
  onComplete: (status: DaemonStatus, settings: Settings) => void;
}

export function OnboardingWizard({ language, onComplete }: OnboardingWizardProps) {
  const { t } = useTranslation();
  const [step, setStep] = useState<StepIndex>(0);
  const [highestStep, setHighestStep] = useState<StepIndex>(0);

  // Step 1: FictilRoot
  const [suggestedPath, setSuggestedPath] = useState<string | null>(null);
  const [rootPath, setRootPath] = useState("");
  const [rootTouched, setRootTouched] = useState(false);
  const [rootError, setRootError] = useState<string | null>(null);
  const [configuredStatus, setConfiguredStatus] = useState<DaemonStatus | null>(null);

  // Step 2: Network & mirrors
  const [mirrorPreset, setMirrorPreset] = useState<MirrorPreset>("global");
  const [inheritSystemProxy, setInheritSystemProxy] = useState(true);
  const [savedSettings, setSavedSettings] = useState<Settings | null>(null);

  // Step 3: Optional BYOK key
  const [provider, setProvider] = useState<ByokProvider>("openai");
  const [apiKey, setApiKey] = useState("");
  const [showKey, setShowKey] = useState(false);

  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState("");

  const headingRef = useRef<HTMLHeadingElement | null>(null);
  const rootInputRef = useRef<HTMLInputElement | null>(null);
  const prevStepRef = useRef<StepIndex>(0);
  const userEditedRootRef = useRef(false);
  const validateSeqRef = useRef(0);

  const rootInputId = useId();
  const rootHintId = useId();
  const rootErrorId = useId();
  const keyInputId = useId();
  const keyHintId = useId();

  useEffect(() => {
    let active = true;
    void suggestFictilRoot()
      .then((suggested) => {
        if (!active) return;
        setSuggestedPath(suggested ?? null);
        if (!userEditedRootRef.current) {
          setRootPath(suggested ?? "");
        }
      })
      .catch(() => {
        if (!active) return;
        setSuggestedPath(null);
      });
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    if (prevStepRef.current !== step) {
      prevStepRef.current = step;
      window.scrollTo({ top: 0 });
      headingRef.current?.focus({ preventScroll: true });
    }
  }, [step]);

  function clientRootErrorMessage(raw: string): string | null {
    const code = getFictilRootValidationError(raw);
    if (!code) return null;
    return t(`wizard.root.errors.${code}`);
  }

  async function validateRootField(raw: string, announceOnError: boolean): Promise<boolean> {
    const reqId = ++validateSeqRef.current;
    const localMsg = clientRootErrorMessage(raw);
    if (localMsg) {
      setRootError(localMsg);
      if (announceOnError) setAnnouncement(localMsg);
      return false;
    }
    try {
      const serverCheck = await validateFictilRoot(raw);
      if (reqId !== validateSeqRef.current) {
        return false;
      }
      if (!serverCheck.valid) {
        const msg = serverCheck.error ?? t("wizard.root.errors.non_ascii");
        setRootError(msg);
        if (announceOnError) setAnnouncement(msg);
        return false;
      }
    } catch {
      // If backend validation call fails transiently, let configureFictilRoot enforce it on submit.
    }
    if (reqId === validateSeqRef.current) {
      setRootError(null);
    }
    return true;
  }

  async function handleStep1Submit(event: FormEvent) {
    event.preventDefault();
    setSubmitError(null);
    setRootTouched(true);

    const ok = await validateRootField(rootPath, false);
    if (!ok) {
      rootInputRef.current?.focus();
      return;
    }

    setSubmitting(true);
    try {
      const status = await configureFictilRoot(rootPath);
      setConfiguredStatus(status);
      setStep(1);
      setHighestStep((prev) => (prev < 1 ? 1 : prev));
    } catch (err) {
      const msg = extractErrorMessage(err);
      setRootError(msg);
      setSubmitError(msg);
      rootInputRef.current?.focus();
    } finally {
      setSubmitting(false);
    }
  }

  async function handleStep2Submit(event: FormEvent) {
    event.preventDefault();
    setSubmitError(null);
    setSubmitting(true);
    try {
      const next = await saveSettings({
        language,
        mirrorPreset,
        inheritSystemProxy,
      });
      setSavedSettings(next);
      setStep(2);
      setHighestStep(2);
    } catch (err) {
      setSubmitError(extractErrorMessage(err));
    } finally {
      setSubmitting(false);
    }
  }

  async function finalizeWizard(saveKey: boolean) {
    setSubmitError(null);
    const trimmedKey = apiKey.trim();

    if (saveKey && trimmedKey.length > 0) {
      setSubmitting(true);
      try {
        await saveByokSecret(BYOK_SECRET_KEYS[provider], trimmedKey);
        setApiKey("");
      } catch (err) {
        setSubmitError(`${t("wizard.byok.saveFailed")}: ${extractErrorMessage(err)}`);
        setSubmitting(false);
        return;
      } finally {
        setSubmitting(false);
      }
    }

    if (configuredStatus && savedSettings) {
      onComplete(configuredStatus, savedSettings);
      return;
    }

    // Fallback refresh if state wasn't cached.
    setSubmitting(true);
    try {
      const status = configuredStatus ?? (await configureFictilRoot(rootPath));
      const settings =
        savedSettings ??
        (await saveSettings({
          language,
          mirrorPreset,
          inheritSystemProxy,
        }));
      onComplete(status, settings);
    } catch (err) {
      setSubmitError(extractErrorMessage(err));
    } finally {
      setSubmitting(false);
    }
  }

  const stepsMeta = [
    { key: "root", label: t("wizard.steps.root.short"), icon: FolderIcon },
    { key: "network", label: t("wizard.steps.network.short"), icon: GlobeIcon },
    { key: "byok", label: t("wizard.steps.byok.short"), icon: ShieldKeyIcon },
  ] as const;

  const clientErrorNow = clientRootErrorMessage(rootPath);
  const rootDescribedBy = rootError ? `${rootHintId} ${rootErrorId}` : rootHintId;

  return (
    <div className="mx-auto max-w-2xl px-5 py-4 sm:py-5">
      <div className="visually-hidden" aria-live="polite" role="status">
        {announcement}
      </div>

      <div className="mb-4">
        <span
          className="inline-flex items-center gap-1.5 rounded-full px-3 py-0.5 text-xs font-semibold tracking-wide"
          style={{
            backgroundColor: "var(--fictil-accent-soft)",
            color: "var(--fictil-accent)",
          }}
        >
          {t("wizard.badge")}
        </span>
        <h1 className="mt-2 text-2xl font-bold tracking-tight">
          {t("wizard.title")}
        </h1>
        <p className="mt-1 text-sm leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
          {t("wizard.subtitle")}
        </p>
      </div>

      <nav aria-label={t("wizard.progressLabel")} className="mb-4">
        <ol className="grid grid-cols-3 gap-2.5">
          {stepsMeta.map((item, idx) => {
            const StepIcon = item.icon;
            const isCurrent = step === idx;
            const isDone = idx < highestStep && !isCurrent;
            return (
              <li key={item.key}>
                <button
                  type="button"
                  disabled={idx > highestStep || submitting}
                  aria-current={isCurrent ? "step" : undefined}
                  onClick={() => setStep(idx as StepIndex)}
                  className="flex w-full items-center gap-2 rounded-xl border px-3 py-2.5 text-left text-sm transition disabled:cursor-not-allowed disabled:opacity-55"
                  style={{
                    backgroundColor: isCurrent
                      ? "var(--fictil-surface)"
                      : "var(--fictil-surface-muted)",
                    borderColor: isCurrent
                      ? "var(--fictil-accent)"
                      : "var(--fictil-border)",
                    color: isCurrent ? "var(--fictil-ink)" : "var(--fictil-ink-muted)",
                    boxShadow: isCurrent ? "var(--fictil-shadow)" : "none",
                  }}
                >
                  <span
                    className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-xs font-semibold tabular-nums"
                    style={{
                      backgroundColor: isDone
                        ? "var(--fictil-sage-soft)"
                        : isCurrent
                          ? "var(--fictil-accent)"
                          : "var(--fictil-surface)",
                      color: isDone
                        ? "var(--fictil-sage)"
                        : isCurrent
                          ? "var(--fictil-accent-ink)"
                          : "var(--fictil-ink-muted)",
                    }}
                  >
                    {isDone ? <CheckIcon className="h-3.5 w-3.5" /> : idx + 1}
                  </span>
                  <span className="flex min-w-0 items-center gap-1.5 font-medium">
                    <StepIcon className="hidden h-3.5 w-3.5 shrink-0 sm:block" />
                    <span className="truncate">{item.label}</span>
                    {isDone && (
                      <span className="visually-hidden"> ({t("wizard.stepCompleted")})</span>
                    )}
                  </span>
                </button>
              </li>
            );
          })}
        </ol>
      </nav>

      <section className="fictil-card rounded-2xl p-5 sm:p-6">
        {submitError && (
          <div
            role="alert"
            className="mb-5 flex items-start gap-2.5 rounded-xl border px-4 py-3 text-sm"
            style={{
              backgroundColor: "var(--fictil-danger-soft)",
              borderColor: "var(--fictil-danger)",
              color: "var(--fictil-danger)",
            }}
          >
            <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
            <span>{submitError}</span>
          </div>
        )}

        {step === 0 && (
          <form onSubmit={handleStep1Submit} noValidate aria-labelledby="step-root-heading">
            <h2
              id="step-root-heading"
              ref={headingRef}
              tabIndex={-1}
              className="text-lg font-semibold outline-none"
            >
              {t("wizard.steps.root.title")}
            </h2>
            <p className="mt-1.5 text-sm" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("wizard.steps.root.description")}
            </p>

            <div className="mt-5">
              <div className="mb-1.5 flex items-center justify-between gap-2">
                <label htmlFor={rootInputId} className="text-sm font-medium">
                  {t("wizard.root.label")}
                </label>
                {suggestedPath && (
                  <button
                    type="button"
                    onClick={() => {
                      userEditedRootRef.current = true;
                      validateSeqRef.current += 1;
                      setRootPath(suggestedPath);
                      setConfiguredStatus(null);
                      setHighestStep(0);
                      setRootError(null);
                      setRootTouched(true);
                    }}
                    className="rounded-lg px-2.5 py-1 text-xs font-medium underline-offset-2 hover:underline"
                    style={{
                      color: "var(--fictil-accent)",
                      backgroundColor: "var(--fictil-accent-soft)",
                    }}
                  >
                    {t("wizard.root.useSuggested")}: <span className="font-mono-tech">{suggestedPath}</span>
                  </button>
                )}
              </div>
              <input
                ref={rootInputRef}
                id={rootInputId}
                name="fictilRoot"
                type="text"
                value={rootPath}
                placeholder="D:\Fictil"
                required
                spellCheck={false}
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="none"
                enterKeyHint="next"
                aria-invalid={rootError ? "true" : "false"}
                aria-describedby={rootDescribedBy}
                onChange={(e) => {
                  const next = e.target.value;
                  userEditedRootRef.current = true;
                  validateSeqRef.current += 1;
                  setRootPath(next);
                  setConfiguredStatus(null);
                  setHighestStep(0);
                  if (rootError && !clientRootErrorMessage(next)) {
                    setRootError(null);
                  }
                }}
                onBlur={() => {
                  setRootTouched(true);
                  void validateRootField(rootPath, true);
                }}
                className="fictil-input font-mono-tech w-full rounded-xl px-3.5 py-2.5 text-sm"
              />
              <p id={rootHintId} className="mt-1.5 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                {t("wizard.root.hint")}
              </p>
              {!suggestedPath && (
                <p className="mt-1 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                  {t("wizard.root.noSuggestionHint")}
                </p>
              )}

              <div className="mt-2 min-h-5">
                {rootError ? (
                  <p
                    id={rootErrorId}
                    className="flex items-center gap-1.5 text-xs font-medium"
                    style={{ color: "var(--fictil-danger)" }}
                  >
                    <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{rootError}</span>
                  </p>
                ) : (
                  rootTouched &&
                  !clientErrorNow && (
                    <p
                      className="flex items-center gap-1.5 text-xs font-medium"
                      style={{ color: "var(--fictil-sage)" }}
                    >
                      <CheckIcon className="h-3.5 w-3.5 shrink-0" />
                      <span>{t("wizard.root.validBadge")}</span>
                    </p>
                  )
                )}
              </div>
            </div>

            <div className="mt-7 flex justify-end">
              <button
                type="submit"
                disabled={submitting}
                enterKeyHint="next"
                className="inline-flex min-h-11 items-center gap-2 rounded-xl px-5 py-2.5 text-sm font-semibold transition disabled:opacity-60"
                style={{
                  backgroundColor: "var(--fictil-accent)",
                  color: "var(--fictil-accent-ink)",
                }}
              >
                {submitting ? t("common.saving") : t("wizard.root.submit")}
              </button>
            </div>
          </form>
        )}

        {step === 1 && (
          <form onSubmit={handleStep2Submit} aria-labelledby="step-network-heading">
            <h2
              id="step-network-heading"
              ref={headingRef}
              tabIndex={-1}
              className="text-lg font-semibold outline-none"
            >
              {t("wizard.steps.network.title")}
            </h2>
            <p className="mt-1.5 text-sm" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("wizard.steps.network.description")}
            </p>

            <fieldset className="mt-4 space-y-2.5 border-0 p-0">
              <legend className="mb-1.5 text-sm font-medium">{t("wizard.network.mirrorLegend")}</legend>

              <label
                className="flex cursor-pointer items-start gap-3 rounded-xl border p-3.5 transition"
                style={{
                  borderColor:
                    mirrorPreset === "global"
                      ? "var(--fictil-accent)"
                      : "var(--fictil-border)",
                  backgroundColor:
                    mirrorPreset === "global"
                      ? "var(--fictil-accent-soft)"
                      : "var(--fictil-surface)",
                }}
              >
                <input
                  type="radio"
                  name="mirrorPreset"
                  value="global"
                  checked={mirrorPreset === "global"}
                  onChange={() => {
                    setMirrorPreset("global");
                    setSavedSettings(null);
                    setHighestStep((prev) => (prev > 1 ? 1 : prev));
                  }}
                  className="fictil-accent-check mt-1 h-4 w-4 shrink-0"
                />
                <span className="min-w-0 flex-1">
                  <span className="block text-sm font-semibold">
                    {t("wizard.network.globalTitle")}
                  </span>
                  <span className="mt-0.5 block text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("wizard.network.globalDesc")}
                  </span>
                </span>
              </label>

              <label
                className="flex cursor-pointer items-start gap-3 rounded-xl border p-3.5 transition"
                style={{
                  borderColor:
                    mirrorPreset === "china"
                      ? "var(--fictil-accent)"
                      : "var(--fictil-border)",
                  backgroundColor:
                    mirrorPreset === "china"
                      ? "var(--fictil-accent-soft)"
                      : "var(--fictil-surface)",
                }}
              >
                <input
                  type="radio"
                  name="mirrorPreset"
                  value="china"
                  checked={mirrorPreset === "china"}
                  onChange={() => {
                    setMirrorPreset("china");
                    setSavedSettings(null);
                    setHighestStep((prev) => (prev > 1 ? 1 : prev));
                  }}
                  className="fictil-accent-check mt-1 h-4 w-4 shrink-0"
                />
                <span className="min-w-0 flex-1">
                  <span className="block text-sm font-semibold">
                    {t("wizard.network.chinaTitle")}
                  </span>
                  <span className="mt-0.5 block text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("wizard.network.chinaDesc")}
                  </span>
                  <span
                    className="font-mono-tech mt-2 block overflow-x-auto whitespace-nowrap rounded-lg px-2.5 py-1.5 text-[11px] leading-relaxed"
                    style={{
                      backgroundColor: "var(--fictil-surface-muted)",
                      color: "var(--fictil-ink-muted)",
                    }}
                  >
                    PyPI: {CHINA_MIRROR_URLS.pypi}
                    <br />
                    npm: {CHINA_MIRROR_URLS.npm}
                    <br />
                    uv: {CHINA_MIRROR_URLS.uvPython}
                  </span>
                </span>
              </label>
            </fieldset>

            <div
              className="mt-3 rounded-xl border p-3"
              style={{
                borderColor: "var(--fictil-border)",
                backgroundColor: "var(--fictil-surface-muted)",
              }}
            >
              <label className="flex cursor-pointer items-start gap-3">
                <input
                  type="checkbox"
                  name="inheritSystemProxy"
                  checked={inheritSystemProxy}
                  onChange={(e) => {
                    setInheritSystemProxy(e.target.checked);
                    setSavedSettings(null);
                    setHighestStep((prev) => (prev > 1 ? 1 : prev));
                  }}
                  className="fictil-accent-check mt-0.5 h-4 w-4 shrink-0"
                />
                <span>
                  <span className="block text-sm font-medium">
                    {t("wizard.network.proxyLabel")}
                  </span>
                  <span className="mt-0.5 block text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("wizard.network.proxyHint")}
                  </span>
                </span>
              </label>
            </div>

            <div className="mt-4 flex items-center justify-between gap-3">
              <button
                type="button"
                onClick={() => setStep(0)}
                disabled={submitting}
                className="min-h-11 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
                style={{ borderColor: "var(--fictil-border-strong)" }}
              >
                {t("common.back")}
              </button>
              <button
                type="submit"
                disabled={submitting}
                enterKeyHint="next"
                className="min-h-11 rounded-xl px-5 py-2.5 text-sm font-semibold transition disabled:opacity-60"
                style={{
                  backgroundColor: "var(--fictil-accent)",
                  color: "var(--fictil-accent-ink)",
                }}
              >
                {submitting ? t("common.saving") : t("wizard.network.submit")}
              </button>
            </div>
          </form>
        )}

        {step === 2 && (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void finalizeWizard(true);
            }}
            aria-labelledby="step-byok-heading"
          >
            <h2
              id="step-byok-heading"
              ref={headingRef}
              tabIndex={-1}
              className="text-lg font-semibold outline-none"
            >
              {t("wizard.steps.byok.title")}
            </h2>
            <p className="mt-1.5 text-sm" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("wizard.steps.byok.description")}
            </p>

            <fieldset className="mt-5 grid gap-2.5 border-0 p-0 sm:grid-cols-3">
              <legend className="mb-2 text-sm font-medium">{t("wizard.byok.providerLegend")}</legend>
              {(["openai", "anthropic", "gemini"] as const).map((item) => {
                const active = provider === item;
                return (
                  <label
                    key={item}
                    className="flex cursor-pointer flex-col gap-1 rounded-xl border p-3.5 transition"
                    style={{
                      borderColor: active ? "var(--fictil-accent)" : "var(--fictil-border)",
                      backgroundColor: active
                        ? "var(--fictil-accent-soft)"
                        : "var(--fictil-surface)",
                    }}
                  >
                    <span className="flex items-center gap-2 text-sm font-semibold">
                      <input
                        type="radio"
                        name="byokProvider"
                        value={item}
                        checked={active}
                        onChange={() => setProvider(item)}
                        className="fictil-accent-check h-4 w-4 shrink-0"
                      />
                      <span>{t(`wizard.byok.${item}`)}</span>
                    </span>
                    <span className="text-xs leading-snug" style={{ color: "var(--fictil-ink-muted)" }}>
                      {t(`wizard.byok.${item}Hint`)}
                    </span>
                  </label>
                );
              })}
            </fieldset>

            <div className="mt-5">
              <label htmlFor={keyInputId} className="mb-1.5 block text-sm font-medium">
                {t("wizard.byok.keyLabel")}
              </label>
              <div className="flex items-stretch gap-2">
                <input
                  id={keyInputId}
                  name="apiKey"
                  type={showKey ? "text" : "password"}
                  value={apiKey}
                  autoComplete="new-password"
                  spellCheck={false}
                  autoCorrect="off"
                  autoCapitalize="none"
                  placeholder={t("wizard.byok.keyPlaceholder")}
                  aria-describedby={keyHintId}
                  enterKeyHint="done"
                  onChange={(e) => setApiKey(e.target.value)}
                  className="fictil-input font-mono-tech min-w-0 flex-1 rounded-xl px-3.5 py-2.5 text-sm"
                />
                <button
                  type="button"
                  aria-pressed={showKey}
                  aria-label={showKey ? t("wizard.byok.hideKey") : t("wizard.byok.showKey")}
                  onClick={() => setShowKey((prev) => !prev)}
                  className="inline-flex min-w-11 items-center justify-center rounded-xl border px-3 transition"
                  style={{
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface-muted)",
                  }}
                >
                  <EyeIcon off={showKey} className="h-4 w-4" />
                </button>
              </div>
              <p
                id={keyHintId}
                className="mt-2 flex items-center gap-1.5 text-xs"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                <ShieldKeyIcon className="h-3.5 w-3.5 shrink-0" />
                <span>{t("wizard.byok.securityNote")}</span>
              </p>
            </div>

            <div className="mt-7 flex flex-wrap items-center justify-between gap-3">
              <button
                type="button"
                onClick={() => setStep(1)}
                disabled={submitting}
                className="min-h-11 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
                style={{ borderColor: "var(--fictil-border-strong)" }}
              >
                {t("common.back")}
              </button>
              <div className="flex flex-wrap items-center gap-2.5">
                <button
                  type="button"
                  disabled={submitting}
                  onClick={() => void finalizeWizard(false)}
                  className="min-h-11 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
                  style={{ borderColor: "var(--fictil-border-strong)" }}
                >
                  {t("wizard.byok.skip")}
                </button>
                <button
                  type="submit"
                  disabled={submitting}
                  className="min-h-11 rounded-xl px-5 py-2.5 text-sm font-semibold transition disabled:opacity-60"
                  style={{
                    backgroundColor: "var(--fictil-accent)",
                    color: "var(--fictil-accent-ink)",
                  }}
                >
                  {submitting ? t("common.saving") : t("wizard.byok.saveAndEnter")}
                </button>
              </div>
            </div>
          </form>
        )}
      </section>
    </div>
  );
}
