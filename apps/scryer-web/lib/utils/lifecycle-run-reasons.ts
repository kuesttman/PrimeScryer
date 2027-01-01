/**
 * Why a lifecycle evaluation or action pass did not start, or how its
 * background run fell short, by the reason code the server answers with
 * (`crates/scryer-application/src/error_reasons.rs`, `lifecycle`).
 */
export const LIFECYCLE_RUN_REASON_KEYS: Readonly<Record<string, string>> = {
  LIFECYCLE_EVALUATION_GATE_DISABLED:
    "settings.lifecycleRunReason.gateDisabled",
  LIFECYCLE_RULE_DISABLED: "settings.lifecycleRunReason.ruleDisabled",
  LIFECYCLE_ACTIONS_PAUSED: "settings.lifecycleRunReason.actionsPaused",
  LIFECYCLE_RULE_ALREADY_RUNNING: "settings.lifecycleRunReason.ruleRunning",
  LIFECYCLE_EVALUATION_ALREADY_RUNNING:
    "settings.lifecycleRunReason.evaluationRunning",
  LIFECYCLE_EVALUATION_INTERRUPTED: "settings.lifecycleRunReason.interrupted",
  LIFECYCLE_RULE_COMPILE_FAILED: "error.reason.LIFECYCLE_RULE_COMPILE_FAILED",
  LIFECYCLE_RULE_EVALUATION_FAILED:
    "error.reason.LIFECYCLE_RULE_EVALUATION_FAILED",
  LIFECYCLE_RULE_SET_NOT_FOUND: "error.reason.LIFECYCLE_RULE_SET_NOT_FOUND",
};

/** The translation key for a reason code, or null when it is not known. */
export function lifecycleRunReasonKey(
  reason: string | null | undefined,
): string | null {
  return reason && Object.hasOwn(LIFECYCLE_RUN_REASON_KEYS, reason)
    ? LIFECYCLE_RUN_REASON_KEYS[reason]
    : null;
}
