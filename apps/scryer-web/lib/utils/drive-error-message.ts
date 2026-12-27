import type { Translate } from "@/components/root/types";
import {
  hasGraphQlErrorCode,
  hasGraphQlErrorReason,
} from "../graphql/error-message.ts";
import { DRIVE_REFUSAL_KEYS } from "./drive-refusal-keys.ts";

/** A stored or reported code in translation, or the stable code itself. */
export function driveReasonText(code: string, t: Translate): string {
  return Object.hasOwn(DRIVE_REFUSAL_KEYS, code)
    ? t(DRIVE_REFUSAL_KEYS[code])
    : code;
}

export function isDriveAccessDenied(error: unknown): boolean {
  return hasGraphQlErrorCode(error, "UNAUTHORIZED");
}

export function isDriveOAuthRevoked(error: unknown): boolean {
  return hasGraphQlErrorReason(
    error,
    "DRIVE_OAUTH_REVOKED",
    "VALIDATION_ERROR",
  );
}
