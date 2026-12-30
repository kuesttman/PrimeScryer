import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { buildSchema, Kind, parse, validate } from "graphql";
import * as intake from "./intake.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

test("the Intake documents cover the archive and undo workflow", () => {
  const names = new Set(
    Object.values(intake).flatMap((source) =>
      parse(source).definitions.flatMap((def) =>
        def.kind === Kind.OPERATION_DEFINITION ? [def.name?.value] : [],
      ),
    ),
  );
  for (const name of [
    "IntakeDiscardPath",
    "SetIntakeDiscardPath",
    "IntakeLibraryDriveBindings",
    "SetIntakeLibraryDriveBinding",
    "ApproveIntakeExecution",
    "IntakeExecution",
    "IntakeExecutionHistory",
    "IntakeExecutionEffects",
    "StartIntakeExecution",
    "PauseIntakeExecution",
    "ResumeIntakeExecution",
    "CancelIntakeExecution",
    "CloseDivergedIntakeExecution",
    "PreviewIntakeUndo",
    "ConfirmIntakeUndo",
  ]) {
    assert.ok(names.has(name), name);
  }
});

for (const [name, source] of Object.entries(intake)) {
  test(`${name} validates against the Intake schema`, () => {
    assert.deepEqual(
      validate(schema, parse(source)).map((error) => error.message),
      [],
    );
  });
}
