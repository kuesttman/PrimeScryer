import { Square } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { FORM_SHELL } from "@/components/views/settings/rule-pane-section";
import {
  JOB_RUN_STATUS_KEYS,
  activityJobRunEnded,
  jobRunOutcomeText,
} from "@/lib/utils/activity-jobs";
import { formatUiDateTime } from "@/lib/utils/date-format";
import { selectorId } from "@/lib/utils/dom-ids";
import {
  progressPercent,
  progressText,
  statusTone,
} from "@/lib/utils/job-progress";
import type { LifecycleEvaluationJob } from "@/lib/utils/lifecycle-evaluation-jobs";

/// One background evaluation: how far it is while it works, and what it found
/// once it ended.
export function LifecycleEvaluationJobCard({
  job,
  scopeName,
  canceling,
  onCancel,
}: {
  job: LifecycleEvaluationJob;
  /** The rule it evaluates, or the words for every rule. */
  scopeName: string;
  canceling: boolean;
  onCancel: () => void;
}) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  const ended = activityJobRunEnded(job);
  const percent = progressPercent(job);
  const { result } = job;
  // The status already says that a run was cancelled.
  const problem =
    ended && job.status !== "CANCELLED"
      ? (jobRunOutcomeText(job, t) ??
        (job.status === "FAILED" ? job.errorText : null))
      : null;

  return (
    <div
      id={selectorId("settings-lifecycle-evaluation-job", job.id)}
      className={FORM_SHELL}
    >
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-sm font-medium">
          {ended
            ? t("settings.lifecycleEvaluationLastTitle")
            : t("settings.lifecycleRunEvaluationRunning")}
        </span>
        <span className="min-w-0 truncate text-sm text-[var(--scry-muted)]">
          {scopeName}
        </span>
        <Badge tone={statusTone(job.status)}>
          {t(JOB_RUN_STATUS_KEYS[job.status])}
        </Badge>
        <span className="text-xs text-[var(--scry-muted)]">
          {formatUiDateTime(job.completedAt ?? job.startedAt, dateTimeFormat)}
        </span>
        {!ended && job.status !== "CANCELLING" && job.controls.cancellable ? (
          <Button
            id={selectorId("settings-lifecycle-evaluation-cancel", job.id)}
            type="button"
            variant="secondary"
            size="sm"
            className="ml-auto"
            disabled={canceling}
            onClick={onCancel}
          >
            <Square className="h-4 w-4" />
            {t("activity.jobs.cancel")}
          </Button>
        ) : null}
      </div>
      {ended ? null : (
        <>
          <Progress
            value={percent}
            indeterminate={percent === null}
            aria-label={t("settings.lifecycleRunEvaluationRunning")}
          />
          <p className="text-xs text-[var(--scry-muted)]">
            {[progressText(job, t), t("settings.lifecycleEvaluationLeaveHint")]
              .filter(Boolean)
              .join(" · ")}
          </p>
        </>
      )}
      {ended && result ? (
        <p className="text-[13px]">
          {t("settings.lifecycleEvaluationResult", {
            evaluated: result.evaluated,
            matched: result.matched,
            opened: result.opened,
            closed: result.closed,
            held: result.held,
            errors: result.errors,
          })}
        </p>
      ) : null}
      {ended && result && result.rulesFailed > 0 ? (
        <p className="text-[13px] text-[var(--scry-warning-text)]">
          {t("settings.lifecycleEvaluationRulesFailed", {
            failed: result.rulesFailed,
          })}
        </p>
      ) : null}
      {problem ? (
        <p className="whitespace-pre-wrap text-[13px] text-[var(--scry-danger-text)]">
          {problem}
        </p>
      ) : null}
    </div>
  );
}
