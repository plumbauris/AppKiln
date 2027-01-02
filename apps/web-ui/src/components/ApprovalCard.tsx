import { useState } from "react";
import { useTranslation } from "react-i18next";
import { AlertIcon, ChevronDownIcon, ShieldKeyIcon } from "./Icons";
import { extractErrorMessage, respondApproval } from "../lib/fictilApi";
import type { ApprovalDecision, ApprovalRequest } from "../lib/fictilApi";
import { isHighRiskApproval } from "../lib/studioAssistant";

interface ApprovalCardProps {
  jobId?: string;
  request: ApprovalRequest;
  onSubmitDecision?: (decision: ApprovalDecision) => Promise<void>;
  onResolved: (decision: ApprovalDecision) => void;
}

const ONBOARDING_UPGRADEABLE_KINDS = new Set([
  "shell_metachar",
  "script_or_shell",
  "inline_code",
  "command_exec",
  "downloader",
  "bulk_delete",
]);

export function ApprovalCard({
  jobId,
  request,
  onSubmitDecision,
  onResolved,
}: ApprovalCardProps) {
  const { t, i18n } = useTranslation();
  const isEn = i18n.language.startsWith("en");
  const [submitting, setSubmitting] = useState<ApprovalDecision | null>(null);
  const [error, setError] = useState<string | null>(null);

  const title = isEn ? request.title_en : request.title_zh;
  const summary = isEn ? request.summary_en : request.summary_zh;
  const impact = isEn ? request.impact_en : request.impact_zh;
  const highRisk = isHighRiskApproval(request);
  const canUpgradeToTrusted =
    Boolean(jobId) &&
    !onSubmitDecision &&
    ONBOARDING_UPGRADEABLE_KINDS.has(request.action_kind);
  const actionKindKey = `approval.actionKinds.${request.action_kind}`;
  const actionKindDisplay = i18n.exists(actionKindKey)
    ? t(actionKindKey)
    : request.action_kind;

  async function decide(decision: ApprovalDecision) {
    setError(null);
    setSubmitting(decision);
    try {
      if (onSubmitDecision) {
        await onSubmitDecision(decision);
      } else if (jobId) {
        await respondApproval(jobId, request.id, decision);
      } else {
        throw new Error("Missing approval handler (jobId or onSubmitDecision).");
      }
      onResolved(decision);
    } catch (err) {
      setError(extractErrorMessage(err));
    } finally {
      setSubmitting(null);
    }
  }

  return (
    <section
      aria-labelledby={`approval-title-${request.id}`}
      className="rounded-2xl border p-4 sm:p-5"
      style={{
        backgroundColor: highRisk
          ? "var(--fictil-danger-soft)"
          : "var(--fictil-amber-soft)",
        borderColor: highRisk ? "var(--fictil-danger)" : "var(--fictil-amber)",
      }}
    >
      <div className="flex flex-wrap items-center gap-2">
        <span
          className="inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-semibold"
          style={{
            backgroundColor: "var(--fictil-surface)",
            color: highRisk ? "var(--fictil-danger)" : "var(--fictil-amber)",
          }}
        >
          <ShieldKeyIcon className="h-3.5 w-3.5" />
          <span>{t("approval.badge")}</span>
        </span>
        <span className="text-[11px] font-medium" style={{ color: "var(--fictil-ink-muted)" }}>
          {t("approval.actionKindLabel")}: {actionKindDisplay}
        </span>
      </div>

      <h3
        id={`approval-title-${request.id}`}
        className="mt-2.5 text-base font-semibold"
        style={{ color: "var(--fictil-ink)" }}
      >
        {title}
      </h3>
      <p className="mt-1.5 text-sm leading-relaxed" style={{ color: "var(--fictil-ink)" }}>
        {summary}
      </p>
      <p className="mt-1 text-xs leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
        {impact}
      </p>

      {highRisk && (
        <p
          role="note"
          className="mt-2.5 flex items-center gap-1.5 rounded-xl border px-3 py-2 text-xs font-medium"
          style={{
            backgroundColor: "var(--fictil-surface)",
            borderColor: "var(--fictil-danger)",
            color: "var(--fictil-danger)",
          }}
        >
          <AlertIcon className="h-3.5 w-3.5 shrink-0" />
          <span>{t("approval.singleConfirmNotice")}</span>
        </p>
      )}

      <details
        className="mt-3 rounded-xl border px-3 py-2"
        style={{
          backgroundColor: "var(--fictil-surface)",
          borderColor: "var(--fictil-border)",
        }}
      >
        <summary className="fictil-summary flex items-center gap-1.5 text-xs font-semibold">
          <ChevronDownIcon className="fictil-chevron h-3.5 w-3.5 shrink-0" />
          <span>{t("approval.rawCommandToggle")}</span>
        </summary>
        <pre
          className="font-mono-tech mt-2 max-h-40 overflow-auto whitespace-pre-wrap break-all rounded-lg p-2.5 text-[11px]"
          style={{
            backgroundColor: "var(--fictil-surface-muted)",
            color: "var(--fictil-ink)",
          }}
        >
          {request.raw_command}
        </pre>
      </details>

      <div className="mt-2 min-h-5">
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
      </div>

      <div className="mt-2 flex flex-wrap items-center justify-end gap-2">
        <button
          type="button"
          disabled={submitting !== null}
          onClick={() => void decide("deny")}
          className="min-h-10 rounded-xl border px-3.5 py-2 text-xs font-semibold transition disabled:opacity-60"
          style={{
            borderColor: "var(--fictil-danger)",
            backgroundColor: "var(--fictil-surface)",
            color: "var(--fictil-danger)",
          }}
        >
          {submitting === "deny" ? t("approval.submitting") : t("approval.deny")}
        </button>
        {!highRisk && (
          <button
            type="button"
            disabled={submitting !== null}
            onClick={() => void decide("trust_session")}
            className="min-h-10 rounded-xl border px-3.5 py-2 text-xs font-semibold transition disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-border-strong)",
              backgroundColor: "var(--fictil-surface)",
              color: "var(--fictil-ink)",
            }}
          >
            {submitting === "trust_session"
              ? t("approval.submitting")
              : t("approval.trustSession")}
          </button>
        )}
        {canUpgradeToTrusted && (
          <button
            type="button"
            disabled={submitting !== null}
            onClick={() => void decide("upgrade_to_trusted")}
            className="min-h-10 rounded-xl border px-3.5 py-2 text-xs font-semibold transition disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-accent)",
              backgroundColor: "var(--fictil-surface)",
              color: "var(--fictil-accent)",
            }}
          >
            {submitting === "upgrade_to_trusted"
              ? t("approval.submitting")
              : t("approval.upgradeToTrusted")}
          </button>
        )}
        <button
          type="button"
          disabled={submitting !== null}
          onClick={() => void decide("allow_once")}
          className="min-h-10 rounded-xl px-4 py-2 text-xs font-semibold transition disabled:opacity-60"
          style={{
            backgroundColor: highRisk
              ? "var(--fictil-danger)"
              : "var(--fictil-accent)",
            color: highRisk
              ? "var(--fictil-danger-ink)"
              : "var(--fictil-accent-ink)",
          }}
        >
          {submitting === "allow_once"
            ? t("approval.submitting")
            : t("approval.allowOnce")}
        </button>
      </div>
    </section>
  );
}
