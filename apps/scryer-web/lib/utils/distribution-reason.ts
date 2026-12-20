import { PUBLIC_ERROR_REASON_KEYS } from "../graphql/public-error-reason-keys.ts";

/**
 * The copy for the reason a status gives when this distribution leaves out an
 * upstream channel. A status carries no sentence, so a reason this client does
 * not know yet shows as its code.
 */
export function distributionReasonMessage(
  reason: string,
  translate: (key: string) => string,
): string {
  const key = PUBLIC_ERROR_REASON_KEYS[reason];
  return key ? translate(key) : reason;
}
