import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { buildSchema, parse, validate } from "graphql";
import * as documents from "../graphql/library-rules.ts";
import en from "../i18n/locales/en.ts";
import { resolveAppRoute } from "./routing.ts";
import { canAccessSettingsSection } from "./routes.ts";
import {
  LIBRARY_RULES_REFUSAL_KEYS,
  libraryRulesErrorMessage,
} from "./library-rules-error-message.ts";
import {
  effectiveRule,
  initialRulesState,
  isRulesDirty,
  parentScope,
  ruleProblem,
  rulesReducer,
  scopeInput,
  type FormatRules,
  type RuleSource,
  type RulesAction,
  type RulesScope,
  type RulesState,
} from "./library-rules.ts";

const file = (path: string) =>
  readFileSync(new URL(path, import.meta.url), "utf8");
const general: RulesScope = { kind: "GENERAL" };
const series: RulesScope = { kind: "FACET", facet: "SERIES" };
const kids: RulesScope = {
  kind: "LIBRARY",
  libraryId: "kids",
  facet: "SERIES",
};

function formats(
  changes: Partial<FormatRules> = {},
  source: RuleSource = "DEFAULT",
): FormatRules {
  return {
    containers: { value: ["MKV", "MP4"], source },
    videoCodecs: { value: ["H.264", "H.265"], source },
    audioCodecs: { value: ["AAC", "AC3"], source },
    audioScope: { value: "PRIMARY", source },
    preferredContainer: { value: "MP4", source },
    seasonContainer: { value: "MAJORITY", source },
    tieContainer: { value: "MP4", source },
    ...changes,
  };
}

const run = (state: RulesState, ...actions: RulesAction[]) =>
  actions.reduce(rulesReducer, state);

function opened(
  scope: RulesScope,
  own: FormatRules,
  inherited: FormatRules | null = null,
) {
  const state = initialRulesState(scope);
  return run(state, {
    type: "loaded",
    loadId: state.loadId,
    rules: { revision: "r1", formats: own },
    inherited,
  });
}

const refusal = (reason: string, extensions: object = {}) => ({
  graphQLErrors: [
    {
      message: "server sentence",
      extensions: { code: "VALIDATION_ERROR", reason, ...extensions },
    },
  ],
});

test("the documents match the schema", () => {
  const schema = buildSchema(file("../../../../api/graphql/schema.graphql"));
  for (const source of Object.values(documents)) {
    assert.deepEqual(
      validate(schema, parse(source)).map((error) => error.message),
      [],
    );
  }
});

test("a scope names a facet or a library and inherits one level up", () => {
  assert.deepEqual(scopeInput(general), {});
  assert.deepEqual(scopeInput(series), { facet: "SERIES" });
  assert.deepEqual(scopeInput(kids), { libraryId: "kids" });
  assert.equal(parentScope(general), null);
  assert.deepEqual(parentScope(series), general);
  assert.deepEqual(parentScope(kids), series);
});

test("an edit equal to the value in effect is no change", () => {
  const state = opened(series, formats());
  const edited = run(state, {
    type: "edit",
    draft: { containers: ["MKV"] },
  });
  assert.deepEqual(edited.draft, { containers: ["MKV"] });
  assert.ok(isRulesDirty(edited));

  // The order the codes were picked in is not a change either.
  const back = run(edited, {
    type: "edit",
    draft: { containers: ["MP4", "MKV"] },
  });
  assert.deepEqual(back.draft, {});
  assert.ok(!isRulesDirty(back));
});

test("a field inherits again on its own and shows the value it will take", () => {
  const inherited = formats({
    containers: { value: ["MP4"], source: "GLOBAL" },
  });
  const state = opened(
    series,
    formats({
      containers: { value: ["MKV"], source: "FACET" },
      audioScope: { value: "ANY", source: "FACET" },
    }),
    inherited,
  );
  const next = run(state, { type: "edit", draft: { containers: null } });
  assert.deepEqual(next.draft, { containers: null });
  assert.deepEqual(effectiveRule(next, "containers"), {
    value: ["MP4"],
    source: "GLOBAL",
  });
  assert.equal(effectiveRule(next, "audioScope")?.source, "FACET");

  // A field the scope does not set has nothing to give back.
  const inherits = run(state, { type: "edit", draft: { videoCodecs: null } });
  assert.deepEqual(inherits.draft, {});

  const undone = run(next, {
    type: "edit",
    draft: { containers: undefined },
  });
  assert.deepEqual(undone.draft, {});
});

test("the instance does not invent the built-in value it returns to", () => {
  const state = opened(
    general,
    formats({ containers: { value: ["MKV"], source: "GLOBAL" } }),
  );
  const next = run(state, { type: "edit", draft: { containers: null } });
  assert.equal(effectiveRule(next, "containers"), null);
  assert.equal(ruleProblem(next, "preferredContainer"), null);
});

test("an empty list and a container outside the list are named before saving", () => {
  const state = run(opened(series, formats()), {
    type: "edit",
    draft: { containers: ["MKV"], videoCodecs: [] },
  });
  assert.equal(ruleProblem(state, "videoCodecs"), "EMPTY");
  assert.equal(ruleProblem(state, "containers"), null);
  assert.equal(ruleProblem(state, "preferredContainer"), "NOT_ACCEPTED");
  assert.equal(ruleProblem(state, "tieContainer"), "NOT_ACCEPTED");
  const fixed = run(state, {
    type: "edit",
    draft: {
      videoCodecs: ["AV1"],
      preferredContainer: "MKV",
      tieContainer: "MKV",
    },
  });
  for (const field of ["videoCodecs", "preferredContainer", "tieContainer"])
    assert.equal(ruleProblem(fixed, field as keyof FormatRules), null);
});

test("a revision conflict keeps the edits and marks what changed elsewhere", () => {
  const edited = run(opened(series, formats()), {
    type: "edit",
    draft: { containers: ["MKV"], audioScope: "ANY" },
  });
  const stale = run(
    edited,
    { type: "saving" },
    { type: "saveFailed", error: refusal("LIBRARY_RULES_STALE_REVISION") },
  );
  assert.equal(stale.conflict, "STALE");
  assert.equal(stale.saveError, null);
  assert.deepEqual(stale.draft, edited.draft);

  const reloading = run(stale, { type: "reload" });
  assert.notEqual(reloading.loadId, stale.loadId);
  const compared = run(reloading, {
    type: "loaded",
    loadId: reloading.loadId,
    rules: {
      revision: "r2",
      formats: formats({
        containers: { value: ["AVI", "MKV", "MP4"], source: "FACET" },
        audioScope: { value: "ANY", source: "FACET" },
      }),
    },
    inherited: formats(),
  });
  assert.equal(compared.conflict, "COMPARE");
  assert.equal(compared.rules?.revision, "r2");
  // Someone else already saved the same audio choice, so it is no edit now.
  assert.deepEqual(compared.draft, { containers: ["MKV"] });
  assert.deepEqual(compared.changedElsewhere, ["containers", "audioScope"]);

  const saved = run(compared, {
    type: "saved",
    rules: { revision: "r3", formats: formats() },
  });
  assert.equal(saved.conflict, null);
  assert.deepEqual(saved.draft, {});
  assert.deepEqual(saved.changedElsewhere, []);
});

test("another refusal keeps the edits without asking for a reload", () => {
  const error = refusal("LIBRARY_RULES_UNKNOWN_CODEC");
  const state = run(
    opened(series, formats()),
    { type: "edit", draft: { videoCodecs: ["AV1"] } },
    { type: "saving" },
    { type: "saveFailed", error },
  );
  assert.equal(state.saving, false);
  assert.equal(state.conflict, null);
  assert.equal(state.saveError, error);
  assert.deepEqual(state.draft, { videoCodecs: ["AV1"] });
});

test("an answer for a scope already left is dropped", () => {
  const first = initialRulesState(general);
  const second = run(first, { type: "open", scope: series });
  const late = run(second, {
    type: "loaded",
    loadId: first.loadId,
    rules: { revision: "old", formats: formats() },
    inherited: null,
  });
  assert.equal(late, second);
  assert.equal(
    run(second, { type: "readFailed", loadId: first.loadId, error: 1 }),
    second,
  );
});

test("every server refusal has a translation and none reads the sentence", () => {
  const source = file(
    "../../../../crates/scryer-application/src/library_rules/refusal.rs",
  );
  const reasons = [...source.matchAll(/= "(LIBRARY_RULES_\w+)"/g)].map(
    (match) => match[1],
  );
  assert.ok(reasons.length >= 8);
  assert.deepEqual(
    Object.keys(LIBRARY_RULES_REFUSAL_KEYS).sort(),
    reasons.sort(),
  );
  for (const key of Object.values(LIBRARY_RULES_REFUSAL_KEYS))
    assert.ok(en[key], key);

  const t = (key: string, values?: Record<string, unknown>) =>
    `${key} ${JSON.stringify(values ?? {})}`;
  const message = libraryRulesErrorMessage(
    refusal("LIBRARY_RULES_CONTAINER_NOT_ALLOWED", {
      field: "tieContainer",
      value: "MP4",
      facet: "ANIME",
      libraryId: "a",
    }),
    t,
    "fallback",
    (facet, libraryId) => `${facet}/${libraryId}`,
  );
  assert.ok(message.includes('"value":"MP4"'));
  assert.ok(message.includes('"scope":"ANIME/a"'));
  assert.ok(!message.includes("server sentence"));
  assert.ok(
    libraryRulesErrorMessage(refusal("LATER_REASON"), t, "fallback", () => "")
      // A code this client does not know falls back to the server's sentence.
      .includes("server sentence"),
  );
});

test("the page has a route of its own for managers of catalog settings", () => {
  const result = resolveAppRoute("/settings/library-rules");
  assert.equal(result.kind, "canonical");
  assert.equal(result.route.settingsSection, "libraryRules");
  assert.ok(
    canAccessSettingsSection("libraryRules", false, false, false, true),
  );
  assert.ok(!canAccessSettingsSection("libraryRules", true, true, true, false));
});
