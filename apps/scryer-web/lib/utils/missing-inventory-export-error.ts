import type { Translate } from "@/components/root/types";

const EXPORT_REFUSAL_KEYS: Readonly<Record<string, string>> = {
  AUTHORIZATION_LIBRARY_ACCESS_DENIED: "status.permissionDenied",
  HTTP_MISSING_EXPORT_AUTHENTICATION_REQUIRED: "error.authenticationRequired",
  HTTP_MISSING_EXPORT_REQUEST_INVALID: "missingInventory.exportInvalid",
  HTTP_MISSING_EXPORT_BUSY: "missingInventory.exportBusy",
  HTTP_MISSING_EXPORT_FAILED: "missingInventory.exportFailed",
};

export async function missingInventoryExportErrorMessage(
  response: Response,
  t: Translate,
): Promise<string> {
  const payload = (await response.json().catch(() => null)) as {
    reason?: unknown;
    error?: unknown;
  } | null;
  const reason = payload?.reason;
  if (
    typeof reason === "string" &&
    Object.hasOwn(EXPORT_REFUSAL_KEYS, reason)
  ) {
    return t(EXPORT_REFUSAL_KEYS[reason]);
  }
  if (typeof payload?.error === "string" && payload.error.trim()) {
    return payload.error;
  }
  return t("missingInventory.exportFailed");
}
