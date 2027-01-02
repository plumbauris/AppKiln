import { useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  ChevronDownIcon,
  ShieldKeyIcon,
} from "./Icons";
import { extractErrorMessage, submitInstallPlan } from "../lib/fictilApi";
import type {
  AuditRiskLevel,
  OnboardingTrustMode,
  PreInstallPlan,
} from "../lib/fictilApi";

interface PreInstallReviewCardProps {
  jobId: string;
  plan: PreInstallPlan;
  onSubmitted: (mode: OnboardingTrustMode) => void;
}

const TRUST_MODES: readonly OnboardingTrustMode[] = [
  "trusted",
  "standard",
  "strict",
] as const;

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "< 1 KB";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  return idx === 0
    ? `${Math.round(value)} ${units[idx]}`
    : `${value >= 100 ? value.toFixed(0) : value.toFixed(value >= 10 ? 1 : 2)} ${units[idx]}`;
}

function riskPalette(level: AuditRiskLevel): {
  bg: string;
  border: string;
  color: string;
} {
  switch (level) {
    case "green":
      return {
        bg: "var(--fictil-sage-soft)",
        border: "var(--fictil-sage)",
        color: "var(--fictil-sage)",
      };
    case "yellow":
      return {
        bg: "var(--fictil-amber-soft)",
        border: "var(--fictil-amber)",
        color: "var(--fictil-amber)",
      };
    case "red":
      return {
        bg: "var(--fictil-danger-soft)",
        border: "var(--fictil-danger)",
        color: "var(--fictil-danger)",
      };
  }
}

export function PreInstallReviewCard({
  jobId,
  plan,
  onSubmitted,
}: PreInstallReviewCardProps) {
  const { t, i18n } = useTranslation();
  const isEn = i18n.language.startsWith("en");
  const titleId = useId();

  const [selectedMode, setSelectedMode] = useState<OnboardingTrustMode>(
    plan.recommendedMode,
  );
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setSelectedMode(plan.recommendedMode);
    setError(null);
  }, [jobId, plan.appId, plan.recommendedMode]);

  const audit = plan.securityAudit ?? null;
  const riskLevel: AuditRiskLevel = audit?.riskLevel ?? "green";
  const palette = riskPalette(riskLevel);
  const reason = isEn ? plan.reasonEn : plan.reasonZh;
  const auditSummary = audit ? (isEn ? audit.summaryEn : audit.summaryZh) : null;
  const findings = audit?.findings ?? [];
  const domains = audit?.detectedDomains ?? [];
  const sourceKey = `onboarding.preInstall.sources.${plan.sourceType.toLowerCase()}`;
  const sourceLabel = i18n.exists(sourceKey) ? t(sourceKey) : plan.sourceType;

  async function handleConfirm() {
    if (submitting) return;
    setSubmitting(true);
    setError(null);
    try {
      await submitInstallPlan(jobId, selectedMode);
      onSubmitted(selectedMode);
    } catch (err) {
      setError(extractErrorMessage(err));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <section
      aria-labelledby={titleId}
      className="space-y-4 rounded-2xl border p-4 sm:p-5"
      style={{
        backgroundColor: "var(--fictil-surface)",
        borderColor: "var(--fictil-accent)",
      }}
    >
      {/* Header + Risk Pill */}
      <div className="flex flex-wrap items-start justify-between gap-2.5">
        <div className="min-w-0 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <ShieldKeyIcon
              className="h-4 w-4 shrink-0"
              style={{ color: "var(--fictil-accent)" }}
            />
            <h2 id={titleId} className="text-sm font-bold tracking-tight">
              {t("onboarding.preInstall.title")}
            </h2>
          </div>
          <p
            className="text-xs leading-relaxed"
            style={{ color: "var(--fictil-ink-muted)" }}
          >
            {t("onboarding.preInstall.subtitle")}
          </p>
        </div>

        <span
          className="inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11px] font-semibold"
          style={{
            backgroundColor: palette.bg,
            borderColor: palette.border,
            color: palette.color,
          }}
        >
          <span
            aria-hidden="true"
            className="h-2 w-2 rounded-full"
            style={{ backgroundColor: palette.color, forcedColorAdjust: "none" }}
          />
          <span>{t(`onboarding.preInstall.risk.${riskLevel}`)}</span>
        </span>
      </div>

      {/* Metadata Pills */}
      <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
        <span
          className="rounded-full px-2.5 py-0.5 font-medium"
          style={{
            backgroundColor: "var(--fictil-surface-muted)",
            color: "var(--fictil-ink)",
          }}
        >
          {t("onboarding.preInstall.sourceLabel")}: {sourceLabel}
        </span>
        {plan.workspaceBytes > 0 && (
          <span
            className="font-mono-tech rounded-full px-2.5 py-0.5 font-medium"
            style={{
              backgroundColor: "var(--fictil-surface-muted)",
              color: "var(--fictil-ink-muted)",
            }}
          >
            {formatBytes(plan.workspaceBytes)}
          </span>
        )}
        {plan.hasExistingManifest && (
          <span
            className="rounded-full px-2.5 py-0.5 font-semibold"
            style={{
              backgroundColor: "var(--fictil-sage-soft)",
              color: "var(--fictil-sage)",
            }}
          >
            {t("onboarding.preInstall.hasManifestBadge")}
          </span>
        )}
        {plan.requiredToolchains.map((tc) => (
          <span
            key={tc}
            className="font-mono-tech rounded-full px-2 py-0.5 font-medium"
            style={{
              backgroundColor: "var(--fictil-accent-soft)",
              color: "var(--fictil-accent)",
            }}
          >
            {tc}
          </span>
        ))}
      </div>

      {/* Recommendation & Audit Summary Banner */}
      <div
        className="space-y-1.5 rounded-xl border px-3.5 py-2.5 text-xs leading-relaxed"
        style={{
          backgroundColor: palette.bg,
          borderColor: `color-mix(in oklab, ${palette.border} 45%, var(--fictil-border))`,
          color: "var(--fictil-ink)",
        }}
      >
        <p className="font-medium">{reason}</p>
        {auditSummary && (
          <p style={{ color: "var(--fictil-ink-muted)" }}>{auditSummary}</p>
        )}
      </div>

      {/* Findings & External Domains Details */}
      {(findings.length > 0 || domains.length > 0) && (
        <details
          open={riskLevel !== "green"}
          className="rounded-xl border px-3.5 py-2.5"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-bg)",
          }}
        >
          <summary className="fictil-summary flex items-center justify-between gap-2 text-xs font-semibold">
            <span className="flex items-center gap-1.5">
              <ChevronDownIcon className="fictil-chevron h-3.5 w-3.5 shrink-0" />
              <span>
                {t("onboarding.preInstall.detailsToggle", {
                  findings: findings.length,
                  domains: domains.length,
                })}
              </span>
            </span>
          </summary>

          <div className="mt-2.5 space-y-2.5 text-xs">
            {findings.length > 0 && (
              <ul className="space-y-1.5">
                {findings.slice(0, 6).map((item) => {
                  const itemPal = riskPalette(item.severity);
                  return (
                    <li
                      key={item.id}
                      className="rounded-lg border px-2.5 py-2"
                      style={{
                        borderColor: "var(--fictil-border)",
                        backgroundColor: "var(--fictil-surface)",
                      }}
                    >
                      <div className="flex flex-wrap items-center gap-1.5 font-semibold">
                        <span
                          aria-hidden="true"
                          className="h-2 w-2 shrink-0 rounded-full"
                          style={{
                            backgroundColor: itemPal.color,
                            forcedColorAdjust: "none",
                          }}
                        />
                        <span>{isEn ? item.titleEn : item.titleZh}</span>
                        {item.file && (
                          <code
                            className="font-mono-tech rounded px-1.5 py-0.5 text-[10px] font-normal"
                            style={{
                              backgroundColor: "var(--fictil-surface-muted)",
                              color: "var(--fictil-ink-muted)",
                            }}
                          >
                            {item.file}
                          </code>
                        )}
                      </div>
                      <p
                        className="mt-1 text-[11px] leading-relaxed"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {isEn ? item.detailEn : item.detailZh}
                      </p>
                    </li>
                  );
                })}
              </ul>
            )}

            {domains.length > 0 && (
              <div className="space-y-1">
                <p
                  className="text-[11px] font-semibold"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("onboarding.preInstall.domainsLabel")}
                </p>
                <div className="flex flex-wrap gap-1.5">
                  {domains.slice(0, 10).map((dom) => (
                    <span
                      key={`${dom.domain}:${dom.sourceFile}`}
                      className="font-mono-tech rounded-md border px-2 py-0.5 text-[10px]"
                      style={
                        dom.classification === "telemetry"
                          ? {
                              borderColor: "var(--fictil-amber)",
                              backgroundColor: "var(--fictil-amber-soft)",
                              color: "var(--fictil-amber)",
                            }
                          : {
                              borderColor: "var(--fictil-border)",
                              backgroundColor: "var(--fictil-surface)",
                              color: "var(--fictil-ink-muted)",
                            }
                      }
                    >
                      {dom.domain}
                    </span>
                  ))}
                </div>
              </div>
            )}
          </div>
        </details>
      )}

      {/* 3-Tier Mode Picker */}
      <div className="space-y-2">
        <p className="text-xs font-semibold">
          {t("onboarding.preInstall.chooseModeTitle")}
        </p>

        <div
          role="radiogroup"
          aria-label={t("onboarding.preInstall.chooseModeTitle")}
          className="space-y-2"
        >
          {TRUST_MODES.map((mode) => {
            const isSelected = selectedMode === mode;
            const isRecommended = plan.recommendedMode === mode;
            return (
              <button
                key={mode}
                type="button"
                role="radio"
                aria-checked={isSelected}
                disabled={submitting}
                onClick={() => setSelectedMode(mode)}
                className="flex w-full items-start gap-3 rounded-xl border p-3 text-left transition disabled:opacity-60"
                style={{
                  borderColor: isSelected
                    ? "var(--fictil-accent)"
                    : "var(--fictil-border)",
                  backgroundColor: isSelected
                    ? "color-mix(in oklab, var(--fictil-accent-soft) 55%, var(--fictil-surface))"
                    : "var(--fictil-bg)",
                }}
              >
                <span
                  aria-hidden="true"
                  className="mt-0.5 flex h-4 w-4 shrink-0 items-center justify-center rounded-full border"
                  style={
                    isSelected
                      ? {
                          borderColor: "var(--fictil-accent)",
                          backgroundColor: "var(--fictil-accent)",
                          color: "var(--fictil-accent-ink)",
                        }
                      : {
                          borderColor: "var(--fictil-border-strong)",
                          backgroundColor: "var(--fictil-surface)",
                        }
                  }
                >
                  {isSelected && <CheckIcon className="h-2.5 w-2.5" />}
                </span>

                <div className="min-w-0 flex-1 space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-xs font-bold">
                      {t(`onboarding.preInstall.modes.${mode}.title`)}
                    </span>
                    <span
                      className="text-[11px]"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t(`onboarding.preInstall.modes.${mode}.tagline`)}
                    </span>
                    {isRecommended && (
                      <span
                        className="rounded-full px-2 py-0.5 text-[10px] font-bold leading-none"
                        style={{
                          backgroundColor: "var(--fictil-accent)",
                          color: "var(--fictil-accent-ink)",
                        }}
                      >
                        {t("onboarding.preInstall.recommendedBadge")}
                      </span>
                    )}
                  </div>
                  <p
                    className="text-[11px] leading-relaxed"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {t(`onboarding.preInstall.modes.${mode}.setupDesc`)}
                  </p>
                  <p
                    className="text-[11px] leading-relaxed"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {t(`onboarding.preInstall.modes.${mode}.runtimeDesc`)}
                  </p>
                </div>
              </button>
            );
          })}
        </div>
      </div>

      <p
        className="text-[11px] leading-relaxed"
        style={{ color: "var(--fictil-ink-muted)" }}
      >
        {t("onboarding.preInstall.redLineNote")}
      </p>

      {error && (
        <p
          role="alert"
          className="flex items-center gap-1.5 text-xs font-medium"
          style={{ color: "var(--fictil-danger)" }}
        >
          <AlertIcon className="h-3.5 w-3.5 shrink-0" />
          <span>{error}</span>
        </p>
      )}

      <div className="flex justify-end">
        <button
          type="button"
          disabled={submitting}
          onClick={() => void handleConfirm()}
          className="min-h-10 rounded-xl px-5 py-2 text-xs font-semibold transition disabled:opacity-60"
          style={{
            backgroundColor: "var(--fictil-accent)",
            color: "var(--fictil-accent-ink)",
          }}
        >
          {submitting
            ? t("onboarding.preInstall.submitting")
            : t("onboarding.preInstall.confirmAction", {
                mode: t(`onboarding.preInstall.modes.${selectedMode}.title`),
              })}
        </button>
      </div>
    </section>
  );
}
