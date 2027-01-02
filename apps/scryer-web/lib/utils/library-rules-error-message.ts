import type { Translate } from "@/components/root/types";
import {
  graphQlErrorExtension,
  userFacingGraphQlErrorMessage,
} from "../graphql/error-message.ts";

export const LIBRARY_RULES_REFUSAL_KEYS: Readonly<Record<string, string>> = {
  LIBRARY_RULES_STALE_REVISION: "libraryRules.conflict",
  LIBRARY_RULES_EMPTY_ALLOWLIST: "libraryRules.empty",
  LIBRARY_RULES_UNKNOWN_CODEC: "libraryRules.refusal.unknownCodec",
  LIBRARY_RULES_INVALID_CONTAINER: "libraryRules.refusal.invalidContainer",
  LIBRARY_RULES_CONTAINER_NOT_ALLOWED:
    "libraryRules.refusal.containerNotAllowed",
  LIBRARY_RULES_LIMIT_OUT_OF_RANGE: "libraryRules.refusal.limit",
  LIBRARY_RULES_SCOPE_NOT_FOUND: "libraryRules.refusal.scopeNotFound",
  LIBRARY_RULES_SCOPE_AMBIGUOUS: "libraryRules.refusal.scopeAmbiguous",
};

const fact = (error: unknown, key: string) =>
  graphQlErrorExtension(error, "VALIDATION_ERROR", key);

/** The field a refusal is about, as the save names it. */
export function refusedRuleField(error: unknown): string | null {
  return fact(error, "field");
}

/**
 * A refused read or save in the viewer's language. A container can be refused
 * because of a facet or library that inherits it, so `scopeName` names the one
 * the server points at.
 */
export function libraryRulesErrorMessage(
  error: unknown,
  t: Translate,
  fallback: string,
  scopeName: (facet: string | null, libraryId: string | null) => string,
): string {
  const reason = fact(error, "reason");
  if (reason === null || !Object.hasOwn(LIBRARY_RULES_REFUSAL_KEYS, reason))
    return userFacingGraphQlErrorMessage(error, fallback, t);
  return t(LIBRARY_RULES_REFUSAL_KEYS[reason], {
    value: fact(error, "value") ?? "",
    maximum: fact(error, "maximum") ?? "",
    scope: scopeName(fact(error, "facet"), fact(error, "libraryId")),
  });
}
