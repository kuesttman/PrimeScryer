import assert from "node:assert/strict";
import test from "node:test";

import { distributionReasonMessage } from "./distribution-reason.ts";

const translate = (key: string) => `t:${key}`;

test("distribution reasons use their translated copy", () => {
  assert.equal(
    distributionReasonMessage(
      "DISTRIBUTION_UPSTREAM_UPDATES_DISABLED",
      translate,
    ),
    "t:error.reason.DISTRIBUTION_UPSTREAM_UPDATES_DISABLED",
  );
  assert.equal(
    distributionReasonMessage(
      "DISTRIBUTION_UPSTREAM_PLUGIN_CATALOG_DISABLED",
      translate,
    ),
    "t:error.reason.DISTRIBUTION_UPSTREAM_PLUGIN_CATALOG_DISABLED",
  );
});

test("an unknown distribution reason shows its code", () => {
  assert.equal(
    distributionReasonMessage("DISTRIBUTION_SOMETHING_NEW", translate),
    "DISTRIBUTION_SOMETHING_NEW",
  );
});
