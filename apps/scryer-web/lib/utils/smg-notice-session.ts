import type { SmgVersionCompatibilityNotice } from "@/components/root/types";

export const SMG_NOTICE_REFRESH_INTERVAL_MS = 5 * 60 * 1_000;

/**
 * What a tab keeps between page loads so it does not ask again within the
 * refresh interval. The offer of an official Scryer release is never kept:
 * only the current instance's own answer shows one, so an offer the instance
 * no longer makes cannot come back from a tab's storage.
 */
export type SmgNoticeSessionCache = {
  refreshedAt: number;
  versionCompatibilityNotice: SmgVersionCompatibilityNotice | null;
};

/**
 * The cache stored as `raw`, or `null` when it is absent, unreadable or due
 * for a refresh at `now`. Anything else in the stored value, such as a release
 * offer an older version kept there, is dropped.
 */
export function parseSmgNoticeSessionCache(
  raw: string | null,
  now: number,
): SmgNoticeSessionCache | null {
  if (!raw) {
    return null;
  }
  try {
    const parsed = JSON.parse(raw) as Partial<SmgNoticeSessionCache> | null;
    if (
      !parsed ||
      typeof parsed.refreshedAt !== "number" ||
      now - parsed.refreshedAt >= SMG_NOTICE_REFRESH_INTERVAL_MS
    ) {
      return null;
    }
    return {
      refreshedAt: parsed.refreshedAt,
      versionCompatibilityNotice: parsed.versionCompatibilityNotice ?? null,
    };
  } catch {
    return null;
  }
}

/** The stored form of `cache`, holding only the cache's own fields. */
export function smgNoticeSessionCacheValue(
  cache: SmgNoticeSessionCache,
): string {
  return JSON.stringify({
    refreshedAt: cache.refreshedAt,
    versionCompatibilityNotice: cache.versionCompatibilityNotice,
  });
}
