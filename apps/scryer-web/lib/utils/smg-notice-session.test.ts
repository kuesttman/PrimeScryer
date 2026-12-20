import assert from "node:assert/strict";
import test from "node:test";

import {
  SMG_NOTICE_REFRESH_INTERVAL_MS,
  parseSmgNoticeSessionCache,
  smgNoticeSessionCacheValue,
} from "./smg-notice-session.ts";

const NOW = 1_800_000_000_000;

const compatibilityNotice = {
  status: "deprecated",
  minimumVersion: "0.12.1",
  yourVersion: "0.12.0",
  message: "Upgrade recommended soon.",
  upgradeDeadline: null,
};

const officialReleaseOffer = {
  available: true,
  currentVersion: "0.12.0",
  latestVersion: "0.16.1",
  latestTag: "v0.16.1",
  releaseUrl: "https://example.test/releases/v0.16.1",
  publishedAt: null,
  checkedAt: "2026-06-15T12:00:00Z",
};

test("a cache filled with an official release offer never shows it again", () => {
  // What an older version stored, before the instance stopped offering.
  const filled = JSON.stringify({
    refreshedAt: NOW - 1_000,
    versionCompatibilityNotice: compatibilityNotice,
    scryerUpdateNotice: officialReleaseOffer,
  });

  const cache = parseSmgNoticeSessionCache(filled, NOW);

  assert.deepEqual(cache, {
    refreshedAt: NOW - 1_000,
    versionCompatibilityNotice: compatibilityNotice,
  });
  assert.equal("scryerUpdateNotice" in (cache ?? {}), false);
});

test("the stored cache never carries a release offer", () => {
  const value = smgNoticeSessionCacheValue({
    refreshedAt: NOW,
    versionCompatibilityNotice: null,
    // A caller holding a wider object still stores only the cache's fields.
    ...({ scryerUpdateNotice: officialReleaseOffer } as object),
  });

  assert.deepEqual(JSON.parse(value), {
    refreshedAt: NOW,
    versionCompatibilityNotice: null,
  });
});

test("a cache due for a refresh, absent or unreadable is not used", () => {
  const due = JSON.stringify({
    refreshedAt: NOW - SMG_NOTICE_REFRESH_INTERVAL_MS,
    versionCompatibilityNotice: compatibilityNotice,
  });
  assert.equal(parseSmgNoticeSessionCache(due, NOW), null);
  assert.equal(parseSmgNoticeSessionCache(null, NOW), null);
  assert.equal(parseSmgNoticeSessionCache("{not json", NOW), null);
  assert.equal(parseSmgNoticeSessionCache("null", NOW), null);
  assert.equal(
    parseSmgNoticeSessionCache(JSON.stringify({ refreshedAt: "x" }), NOW),
    null,
  );
});
