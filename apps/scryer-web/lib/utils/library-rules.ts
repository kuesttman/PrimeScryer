import type { Facet } from "@/lib/types/titles";
import { hasGraphQlErrorReason } from "../graphql/error-message.ts";

export type RuleSource = "DEFAULT" | "GLOBAL" | "FACET" | "LIBRARY";
export type Rule<T> = { value: T; source: RuleSource };
export type AudioScope = "PRIMARY" | "ANY";
export type SeasonContainer = "MAJORITY" | "PREFERRED" | "ANY";

export type FormatRules = {
  containers: Rule<readonly string[]>;
  videoCodecs: Rule<readonly string[]>;
  audioCodecs: Rule<readonly string[]>;
  audioScope: Rule<AudioScope>;
  preferredContainer: Rule<string>;
  seasonContainer: Rule<SeasonContainer>;
  tieContainer: Rule<string>;
};
export type RuleField = keyof FormatRules;
export type ListField = "containers" | "videoCodecs" | "audioCodecs";

const RULE_FIELDS: readonly RuleField[] = [
  "containers",
  "videoCodecs",
  "audioCodecs",
  "audioScope",
  "preferredContainer",
  "seasonContainer",
  "tieContainer",
];

/** Unsaved changes, in the shape the save sends: null inherits the field. */
export type RulesDraft = {
  [F in RuleField]?: FormatRules[F]["value"] | null;
};

export type RulesScope =
  | { kind: "GENERAL" }
  | { kind: "FACET"; facet: Facet }
  | { kind: "LIBRARY"; libraryId: string; facet: Facet };

export type ScopeRules = { revision: string; formats: FormatRules };

export type RulesState = {
  scope: RulesScope;
  /** Names the read in flight. Any other answer is for a scope already left. */
  loadId: number;
  loading: boolean;
  readError: unknown;
  rules: ScopeRules | null;
  inherited: FormatRules | null;
  draft: RulesDraft;
  saving: boolean;
  saveError: unknown;
  /** STALE: a save was refused. COMPARE: reloaded after that, edits kept. */
  conflict: "STALE" | "COMPARE" | null;
  changedElsewhere: RuleField[];
};

export type RulesAction =
  | { type: "open"; scope: RulesScope }
  | { type: "reload" }
  | {
      type: "loaded";
      loadId: number;
      rules: ScopeRules;
      inherited: FormatRules | null;
    }
  | { type: "readFailed"; loadId: number; error: unknown }
  /** An undefined field goes back to what is saved. */
  | { type: "edit"; draft: RulesDraft }
  | { type: "discard" }
  | { type: "saving" }
  | { type: "saved"; rules: ScopeRules }
  | { type: "saveFailed"; error: unknown };

const OWN_SOURCE: Record<RulesScope["kind"], RuleSource> = {
  GENERAL: "GLOBAL",
  FACET: "FACET",
  LIBRARY: "LIBRARY",
};

export function scopeInput(scope: RulesScope): {
  facet?: Facet;
  libraryId?: string;
} {
  if (scope.kind === "FACET") return { facet: scope.facet };
  return scope.kind === "LIBRARY" ? { libraryId: scope.libraryId } : {};
}

export function parentScope(scope: RulesScope): RulesScope | null {
  if (scope.kind === "GENERAL") return null;
  return scope.kind === "LIBRARY"
    ? { kind: "FACET", facet: scope.facet }
    : { kind: "GENERAL" };
}

export function initialRulesState(scope: RulesScope, loadId = 0): RulesState {
  return {
    scope,
    loadId,
    loading: true,
    readError: null,
    rules: null,
    inherited: null,
    draft: {},
    saving: false,
    saveError: null,
    conflict: null,
    changedElsewhere: [],
  };
}

type RuleValue = FormatRules[RuleField]["value"];

/** Lists are sets: the order they were picked in means nothing. */
function sameValue(a: RuleValue, b: RuleValue): boolean {
  if (typeof a === "string" || typeof b === "string") return a === b;
  return a.length === b.length && a.every((code) => b.includes(code));
}

/** Keeps only what a save would change, so an equal value is never sent. */
function realChanges(
  draft: RulesDraft,
  formats: FormatRules,
  scope: RulesScope,
): RulesDraft {
  return Object.fromEntries(
    RULE_FIELDS.flatMap((field) => {
      const value = draft[field];
      if (value === undefined) return [];
      const { value: saved, source } = formats[field];
      const changes =
        value === null
          ? source === OWN_SOURCE[scope.kind]
          : !sameValue(value, saved);
      return changes ? [[field, value]] : [];
    }),
  );
}

export function rulesReducer(
  state: RulesState,
  action: RulesAction,
): RulesState {
  switch (action.type) {
    case "open":
      return initialRulesState(action.scope, state.loadId + 1);
    case "reload":
      return {
        ...state,
        loadId: state.loadId + 1,
        loading: true,
        readError: null,
      };
    case "readFailed":
      return action.loadId === state.loadId
        ? { ...state, loading: false, readError: action.error }
        : state;
    case "loaded": {
      if (action.loadId !== state.loadId) return state;
      const { formats } = action.rules;
      const before = state.rules?.formats;
      return {
        ...initialRulesState(state.scope, state.loadId),
        loading: false,
        rules: action.rules,
        inherited: action.inherited,
        draft: realChanges(state.draft, formats, state.scope),
        conflict: before ? "COMPARE" : null,
        changedElsewhere: before
          ? RULE_FIELDS.filter(
              (field) =>
                before[field].source !== formats[field].source ||
                !sameValue(before[field].value, formats[field].value),
            )
          : [],
      };
    }
    case "edit":
      if (!state.rules) return state;
      return {
        ...state,
        saveError: null,
        draft: realChanges(
          { ...state.draft, ...action.draft },
          state.rules.formats,
          state.scope,
        ),
      };
    case "discard":
      return {
        ...state,
        draft: {},
        saveError: null,
        conflict: state.conflict === "STALE" ? "STALE" : null,
      };
    case "saving":
      return { ...state, saving: true, saveError: null };
    case "saved":
      return {
        ...state,
        rules: action.rules,
        draft: {},
        saving: false,
        conflict: null,
        changedElsewhere: [],
      };
    case "saveFailed":
      return isStaleRevision(action.error)
        ? { ...state, saving: false, conflict: "STALE" }
        : { ...state, saving: false, saveError: action.error };
  }
}

function isStaleRevision(error: unknown): boolean {
  return hasGraphQlErrorReason(
    error,
    "LIBRARY_RULES_STALE_REVISION",
    "VALIDATION_ERROR",
  );
}

export function isRulesDirty(state: RulesState): boolean {
  return Object.keys(state.draft).length > 0;
}

export function isOwnRule(state: RulesState, field: RuleField): boolean {
  return state.rules?.formats[field].source === OWN_SOURCE[state.scope.kind];
}

/**
 * The value a field shows and where it comes from, edits included. Null when
 * the instance goes back to a built-in default, which only the server knows.
 */
export function effectiveRule<F extends RuleField>(
  state: RulesState,
  field: F,
): FormatRules[F] | null {
  const value = state.draft[field];
  if (value === undefined) return state.rules?.formats[field] ?? null;
  if (value === null) return state.inherited?.[field] ?? null;
  return { value, source: OWN_SOURCE[state.scope.kind] } as FormatRules[F];
}

/** What the server would refuse about a field of this scope. */
export function ruleProblem(
  state: RulesState,
  field: RuleField,
): "EMPTY" | "NOT_ACCEPTED" | null {
  const rule = effectiveRule(state, field);
  if (!rule) return null;
  if (typeof rule.value !== "string")
    return rule.value.length === 0 ? "EMPTY" : null;
  if (field !== "preferredContainer" && field !== "tieContainer") return null;
  const accepted = effectiveRule(state, "containers")?.value;
  return accepted?.length && !accepted.includes(rule.value)
    ? "NOT_ACCEPTED"
    : null;
}

/** The first field that keeps the draft from being saved. */
export function blockedRuleField(state: RulesState): RuleField | undefined {
  return RULE_FIELDS.find((field) => ruleProblem(state, field) !== null);
}
