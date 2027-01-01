import type { Translate } from "@/components/root/types";
import type { JobRunStatus } from "@/lib/types";
import {
  formatMediaTime,
  type JobProgressUnit,
  type ActivityJobRun,
} from "./activity-jobs.ts";
import { formatByteCount } from "./byte-size.ts";

export function statusTone(
  status: JobRunStatus,
): "neutral" | "positive" | "warning" | "negative" | "info" {
  switch (status) {
    case "COMPLETED":
      return "positive";
    case "WARNING":
    case "PAUSED":
    case "CANCELLING":
      return "warning";
    case "FAILED":
      return "negative";
    case "CANCELLED":
      return "neutral";
    default:
      return "info";
  }
}

const PROGRESS_KEYS: Readonly<
  Record<JobProgressUnit, { done: string; of: string }>
> = {
  ITEMS: {
    done: "activity.jobs.progressDone.items",
    of: "activity.jobs.progress.items",
  },
  FILES: {
    done: "activity.jobs.progressDone.files",
    of: "activity.jobs.progress.files",
  },
  TITLES: {
    done: "activity.jobs.progressDone.titles",
    of: "activity.jobs.progress.titles",
  },
  BYTES: {
    done: "activity.jobs.progressDone.bytes",
    of: "activity.jobs.progress.bytes",
  },
  FRAMES: {
    done: "activity.jobs.progressDone.frames",
    of: "activity.jobs.progress.frames",
  },
  SECONDS: {
    done: "activity.jobs.progressDone.seconds",
    of: "activity.jobs.progress.seconds",
  },
};

function formatProgressValue(value: number, unit: JobProgressUnit): string {
  switch (unit) {
    case "BYTES":
      return formatByteCount(value);
    case "SECONDS":
      return formatMediaTime(value);
    default:
      return value.toLocaleString();
  }
}

export function progressText(run: ActivityJobRun, t: Translate): string | null {
  const { done, total, unit } = run.progress;
  if (done === null) return null;
  if (!unit)
    return total === null
      ? done.toLocaleString()
      : t("activity.jobs.progress.bytes", {
          done: done.toLocaleString(),
          total: total.toLocaleString(),
        });
  const format = (value: number) => formatProgressValue(value, unit);
  const keys = PROGRESS_KEYS[unit];
  return total === null
    ? t(keys.done, { done: format(done), count: done })
    : t(keys.of, { done: format(done), total: format(total), count: total });
}

/** Progress per second, always naming what is being counted. */
export function progressRateText(
  rate: number,
  unit: JobProgressUnit | null,
  t: Translate,
): string {
  // Seconds of media handled each second are a playback speed.
  if (unit === "SECONDS") return `${rate.toLocaleString()}×`;
  return t("operations.perSecond", {
    value: unit
      ? t(PROGRESS_KEYS[unit].done, {
          done: formatProgressValue(rate, unit),
          count: rate,
        })
      : rate.toLocaleString(),
  });
}

export function progressPercent(run: ActivityJobRun): number | null {
  const { done, total } = run.progress;
  if (
    done === null ||
    !Number.isFinite(done) ||
    total === null ||
    !Number.isFinite(total) ||
    total <= 0
  )
    return null;
  return Math.min(100, (Math.max(0, done) / total) * 100);
}
