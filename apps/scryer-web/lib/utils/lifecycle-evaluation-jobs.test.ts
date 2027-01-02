import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { buildSchema, parse, validate } from "graphql";

import {
  cancelLifecycleEvaluationMutation,
  lifecycleEvaluationJobEventsSubscription,
  lifecycleEvaluationJobsQuery,
  runLifecycleEvaluationNowMutation,
} from "../graphql/lifecycle-evaluation-jobs.ts";
import dictionary from "../i18n/locales/en.ts";
import { jobRunOutcomeKey } from "./activity-jobs.ts";
import {
  lifecycleEvaluationActive,
  lifecycleEvaluationEnded,
  lifecycleEvaluationJob,
  mergeLifecycleEvaluationJobs,
  shownLifecycleEvaluationJobs,
  type LifecycleEvaluationJob,
} from "./lifecycle-evaluation-jobs.ts";
import {
  LIFECYCLE_RUN_REASON_KEYS,
  lifecycleRunReasonKey,
} from "./lifecycle-run-reasons.ts";

function job(fields: Record<string, unknown> = {}): LifecycleEvaluationJob {
  const parsed = lifecycleEvaluationJob({
    id: "run-1",
    jobKey: "LIFECYCLE_RULE_EVALUATION",
    triggerSource: "MANUAL",
    triggerRefId: "rule-a",
    status: "RUNNING",
    startedAt: "2026-01-01T10:00:00Z",
    progress: { done: 200, total: 1000, unit: "TITLES" },
    controls: { cancellable: true, pausable: false },
    ...fields,
  });
  assert.ok(parsed);
  return parsed;
}

const ended = (fields: Record<string, unknown> = {}) =>
  job({
    status: "COMPLETED",
    completedAt: "2026-01-01T10:05:00Z",
    ...fields,
  });

const merge = (
  known: LifecycleEvaluationJob[],
  incoming: LifecycleEvaluationJob[],
) => mergeLifecycleEvaluationJobs(known, incoming, 20);

test("every document validates against the schema", () => {
  const schema = buildSchema(
    readFileSync(
      new URL("../../../../api/graphql/schema.graphql", import.meta.url),
      "utf8",
    ),
  );
  for (const source of [
    lifecycleEvaluationJobsQuery,
    lifecycleEvaluationJobEventsSubscription,
    runLifecycleEvaluationNowMutation,
    cancelLifecycleEvaluationMutation,
  ]) {
    assert.deepEqual(
      validate(schema, parse(source)).map((error) => error.message),
      [],
    );
  }
});

test("only evaluations an operator asked for are followed", () => {
  const run = { id: "x", jobKey: "LIFECYCLE_RULE_EVALUATION" };
  assert.equal(
    lifecycleEvaluationJob({ ...run, triggerSource: "SCHEDULED" }),
    null,
  );
  assert.equal(
    lifecycleEvaluationJob({
      id: "x",
      jobKey: "LIST_SYNC",
      triggerSource: "MANUAL",
    }),
    null,
  );
  assert.equal(lifecycleEvaluationJob(undefined), null);
  assert.equal(
    lifecycleEvaluationJob({ ...run, triggerSource: "MANUAL" })?.ruleSetId,
    null,
  );
});

test("the stored result is read into its counts", () => {
  assert.equal(job().result, null);
  assert.deepEqual(
    ended({
      summaryJson: {
        titlesEvaluated: 1000,
        candidatesMatched: 40,
        candidatesCreated: 7,
        candidatesCanceled: 1,
        candidatesSuperseded: 2,
        candidatesExcluded: 3,
        candidatesHeld: 4,
        subjectErrors: 5,
        rulesFailed: 1,
      },
    }).result,
    {
      evaluated: 1000,
      matched: 40,
      opened: 7,
      closed: 6,
      held: 4,
      errors: 5,
      rulesFailed: 1,
    },
  );
});

test("a late snapshot never moves a run backwards", () => {
  const ahead = job({ progress: { done: 400, total: 1000, unit: "TITLES" } });
  assert.equal(merge([ahead], [job()])[0].progress.done, 400);
  assert.equal(merge([job()], [ahead])[0].progress.done, 400);
  assert.equal(merge([ended()], [ahead])[0].status, "COMPLETED");
  const cancelling = job({ status: "CANCELLING" });
  assert.equal(merge([cancelling], [ahead])[0].status, "CANCELLING");
  assert.equal(
    merge([cancelling], [ended({ status: "CANCELLED" })])[0].status,
    "CANCELLED",
  );
});

test("an event without the result keeps the result already read", () => {
  const withResult = ended({ summaryJson: { titlesEvaluated: 1000 } });
  assert.equal(merge([withResult], [ended()])[0].result?.evaluated, 1000);
  assert.equal(merge([ended()], [withResult])[0].result?.evaluated, 1000);
});

test("the newest evaluations are kept, newest first", () => {
  const older = ended({ id: "old", startedAt: "2026-01-01T08:00:00Z" });
  const newer = ended({ id: "new", startedAt: "2026-01-01T12:00:00Z" });
  assert.deepEqual(
    mergeLifecycleEvaluationJobs([older, job()], [newer], 2).map(
      ({ id }) => id,
    ),
    ["new", "run-1"],
  );
});

test("the end of a followed evaluation is noticed once", () => {
  assert.equal(lifecycleEvaluationEnded([job()], [ended()]), true);
  assert.equal(lifecycleEvaluationEnded([ended()], [ended()]), false);
  assert.equal(lifecycleEvaluationEnded([], [ended()]), false);
  assert.equal(lifecycleEvaluationEnded([job()], [job()]), false);
});

test("the pane shows what covers its scope: work in progress, or the last end", () => {
  const all = job({
    id: "all",
    triggerRefId: null,
    startedAt: "2026-01-01T09:00:00Z",
  });
  const ruleA = job();
  const lastB = ended({ id: "b2", triggerRefId: "rule-b" });
  const olderB = ended({
    id: "b1",
    triggerRefId: "rule-b",
    startedAt: "2026-01-01T07:00:00Z",
  });
  const ids = (jobs: LifecycleEvaluationJob[], scope: string | null) =>
    shownLifecycleEvaluationJobs(jobs, scope).map(({ id }) => id);

  const jobs = [lastB, ruleA, all, olderB];
  assert.deepEqual(ids(jobs, null), ["run-1", "all"]);
  assert.deepEqual(ids(jobs, "rule-a"), ["run-1", "all"]);
  assert.deepEqual(ids(jobs, "rule-b"), ["all"]);
  assert.deepEqual(ids([lastB, olderB], "rule-b"), ["b2"]);
  assert.deepEqual(ids([lastB, olderB], "rule-a"), []);
});

test("only the same evaluation counts as already in progress", () => {
  assert.equal(lifecycleEvaluationActive([job()], "rule-a"), true);
  assert.equal(lifecycleEvaluationActive([job()], "rule-b"), false);
  assert.equal(lifecycleEvaluationActive([job()], null), false);
  assert.equal(lifecycleEvaluationActive([ended()], "rule-a"), false);
});

test("every reason has English text and names the run's outcome too", () => {
  for (const [reason, key] of Object.entries(LIFECYCLE_RUN_REASON_KEYS)) {
    assert.ok(Object.hasOwn(dictionary, key), `missing ${key}`);
    assert.equal(lifecycleRunReasonKey(reason), key);
    assert.equal(jobRunOutcomeKey(reason), key);
  }
  assert.equal(lifecycleRunReasonKey("SOMETHING_NEW"), null);
  assert.equal(lifecycleRunReasonKey(null), null);
});
