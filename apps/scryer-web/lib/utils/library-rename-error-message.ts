import {
  graphQlErrorExtension,
  userFacingGraphQlErrorMessage,
  type ErrorTranslate,
} from "../graphql/error-message.ts";

export const LIBRARY_RENAME_REFUSAL_KEYS: Readonly<Record<string, string>> = {
  LIBRARY_RENAME_CHOSEN_NAME_INVALID:
    "error.reason.LIBRARY_RENAME_CHOSEN_NAME_INVALID",
  LIBRARY_RENAME_FOLDER_NAME_UNCLEAR:
    "error.reason.LIBRARY_RENAME_FOLDER_NAME_UNCLEAR",
};

export function libraryRenameErrorMessage(
  error: unknown,
  t: ErrorTranslate,
  fallback: string,
  payloadReason?: string | null,
): string {
  const reason =
    payloadReason ?? graphQlErrorExtension(error, "VALIDATION_ERROR", "reason");
  return reason !== null && Object.hasOwn(LIBRARY_RENAME_REFUSAL_KEYS, reason)
    ? t(LIBRARY_RENAME_REFUSAL_KEYS[reason])
    : userFacingGraphQlErrorMessage(error, fallback, t);
}
