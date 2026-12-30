import assert from "node:assert/strict";
import test from "node:test";

import { intakeExecutionItemsQuery } from "../graphql/intake.ts";
import ptBR from "../i18n/locales/pt_BR.ts";
import {
  applyExecutionSelection,
  executionErrorMessage,
  executionErrorState,
  executionItemReason,
  executionReviewButtonKey,
  executionReviewState,
  executionSelectionVariables,
  executionStatusKey,
  executionSurvivorLocation,
  shouldPollExecution,
  type ExecutionPreview,
} from "./intake-execution-review.ts";

const preview: ExecutionPreview = {
  id: "review",
  selectionVersion: 5,
  state: "READY",
  reason: null,
  expiresAt: "2030-01-02T00:00:00Z",
  selectionTotals: { fileCount: 0, folderCount: 0, totalBytes: 0 },
};
const deadline = Date.parse(preview.expiresAt);

function refusal(reason: string) {
  const extensions = { code: "VALIDATION_ERROR", reason };
  return { graphQLErrors: [{ message: "arbitrary text", extensions }] };
}

test("review states distinguish stale plans, empty results and expiry", () => {
  const state = executionReviewState;
  for (const value of ["BUILDING", "READY", "STALE", "FAILED"] as const) {
    assert.equal(state({ ...preview, state: value }, 0), value);
  }
  assert.equal(state(null, 0), "idle");
  assert.equal(state(preview, 0, true), "empty");
  assert.equal(state(preview, deadline), "expired");
});

test("only preparation is polled, even after a transient read failure", () => {
  const building = { ...preview, state: "BUILDING" as const };
  const missing = refusal("INTAKE_EXEC_REVIEW_NOT_FOUND");
  assert.equal(shouldPollExecution(building, 0, new Error("offline")), true);
  assert.equal(shouldPollExecution(building, 0, missing), false);
  assert.equal(shouldPollExecution(building, deadline), false);
  assert.equal(shouldPollExecution(preview, 0), false);
});

test("a ready review can be rebuilt while a building review cannot", () => {
  assert.equal(
    executionReviewButtonKey(executionReviewState(preview, 0), true),
    "intake.execution.rebuild",
  );
  assert.equal(executionReviewButtonKey("BUILDING", true), null);
});

test("access refusals stop polling and replace preparation with a retry", () => {
  const building = { ...preview, state: "BUILDING" as const };
  for (const error of [
    refusal("INTAKE_PLAN_ROUTE"),
    refusal("INTAKE_BATCH_NOT_FOUND"),
    {
      graphQLErrors: [
        {
          extensions: {
            code: "UNAUTHORIZED",
            reason: "AUTHORIZATION_ACTION_PERMISSION_DENIED",
          },
        },
      ],
    },
    { graphQLErrors: [{ extensions: { code: "AUTHENTICATION_REQUIRED" } }] },
  ]) {
    assert.equal(shouldPollExecution(building, 0, error), false);
    const state = executionErrorState(error);
    assert.equal(state, "blocked");
    assert.equal(executionStatusKey(state), null);
    assert.equal(executionReviewButtonKey(state, true), "label.retry");
  }
  assert.equal(
    shouldPollExecution(building, 0, new Error("INTAKE_PLAN_ROUTE")),
    true,
  );
});

test("review items request the proposed copy's path for unverified survivors", () => {
  assert.match(intakeExecutionItemsQuery, /proposedSurvivor\s*\{\s*path\s*\}/);
});

test("a proposed copy is shown as unverified only in the absence of proof", () => {
  const item = {
    survivorPath: null,
    proposedSurvivor: { path: "Other/Proposed.mkv" },
  };
  const proposed = {
    label: "intake.execution.unverifiedSurvivor",
    path: "Other/Proposed.mkv",
  };
  assert.deepEqual(executionSurvivorLocation(item, "Drive"), proposed);
  assert.deepEqual(
    executionSurvivorLocation({ ...item, survivorPath: "" }, "Drive"),
    proposed,
  );
  assert.deepEqual(
    executionSurvivorLocation(
      { ...item, survivorPath: "Library/Verified.mkv" },
      "Drive",
    ),
    {
      label: "intake.execution.survivor",
      path: "Library/Verified.mkv",
      root: "Drive",
    },
  );
  assert.equal(
    executionSurvivorLocation({ ...item, proposedSurvivor: null }),
    null,
  );
});

test("the selection mutation uses a save fallback and preserves coded errors", () => {
  const translate = (key: string) => {
    assert.ok(Object.hasOwn(ptBR, key), key);
    return ptBR[key as keyof typeof ptBR];
  };
  const save = "error.fallback.failedToSave";
  assert.equal(executionErrorMessage(undefined, translate, save), ptBR[save]);
  assert.equal(
    executionErrorMessage(undefined, translate),
    ptBR["status.failedToLoad"],
  );
  assert.equal(
    executionErrorMessage(
      refusal("INTAKE_EXEC_SELECTION_STALE"),
      translate,
      save,
    ),
    ptBR["intake.refusal.execSelectionStale"],
  );
});

test("selection targets IDs or all eligible groups with the current version", () => {
  const selectOne = { groupId: "a", selected: true };
  const clearAll = { selected: false };
  assert.deepEqual(executionSelectionVariables(preview, selectOne), {
    previewId: "review",
    expectedSelectionVersion: 5,
    groupIds: ["a"],
    selected: true,
  });
  const updated = { ...preview, selectionVersion: 6 };
  assert.deepEqual(executionSelectionVariables(updated, clearAll), {
    previewId: "review",
    expectedSelectionVersion: 6,
    allEligible: true,
    selected: false,
  });
  const groups = ["a", "b", "blocked"].map((id) => ({
    id,
    label: id,
    eligible: id !== "blocked",
    selected: false,
  }));
  const checked = applyExecutionSelection(groups, selectOne);
  assert.deepEqual(
    checked.map((group) => group.selected),
    [true, false, false],
  );
  const all = applyExecutionSelection(checked, { selected: true });
  assert.deepEqual(
    all.map((group) => group.selected),
    [true, true, false],
  );
  assert.deepEqual(applyExecutionSelection(all, clearAll), groups);
});

test("selection conflict, stale review and expiry use reason codes", () => {
  const conflict = "INTAKE_EXEC_SELECTION_STALE";
  assert.equal(executionErrorState(refusal(conflict)), "conflict");
  assert.equal(
    executionErrorState(refusal("INTAKE_EXEC_REVIEW_STALE")),
    "STALE",
  );
  const missing = refusal("INTAKE_EXEC_REVIEW_NOT_FOUND");
  assert.equal(executionErrorState(missing), "expired");
  assert.equal(executionErrorState(new Error(conflict)), null);
});

test("blocked moves have localized reasons, while KEEP is informational", () => {
  for (const code of [
    "INTAKE_EXEC_ROOT_BINDING_REQUIRED",
    "INTAKE_EXEC_CROSS_DRIVE",
    "INTAKE_EXEC_DESTINATION_MISSING",
    "INTAKE_EXEC_SURVIVOR_UNSAFE",
    "INTAKE_EXEC_AREA_OVERLAP",
    "INTAKE_EXEC_DRIVE_READ",
    "INTAKE_EVIDENCE_MISSING",
    "INTAKE_PLAN_DESTINATION_CONFLICT",
  ]) {
    const { key, blocked } = executionItemReason("PUBLISH", code);
    assert.ok(key && Object.hasOwn(ptBR, key), code);
    assert.equal(blocked, true);
  }
  assert.equal(executionItemReason("KEEP", "INTAKE_GROUP_KEPT").blocked, false);
  assert.equal(executionItemReason("ARCHIVE_IDENTICAL", null).blocked, false);
});
