import {
  graphQlErrorExtension,
  hasGraphQlErrorCode,
  userFacingGraphQlErrorMessage,
  type ErrorTranslate,
} from "../graphql/error-message.ts";

const CHANGED_PREVIEW_REASONS = new Set([
  "EPISODE_MERGE_PREVIEW_STALE",
  "EPISODE_MERGE_DISC_CONFLICT",
  "EPISODE_MERGE_PENDING_DELETION",
  "EPISODE_MERGE_KEPT_APART",
]);

export const EPISODE_MERGE_REFUSAL_KEYS: Readonly<Record<string, string>> = {
  EPISODE_MERGE_NOT_EPISODIC_TITLE: "episodeMerge.refusal.notEpisodicTitle",
  EPISODE_MERGE_PREVIEW_STALE: "episodeMerge.refusal.previewStale",
  EPISODE_MERGE_PROVIDER_UNAVAILABLE:
    "episodeMerge.refusal.providerUnavailable",
  EPISODE_MERGE_ANSWER_INCOMPLETE: "episodeMerge.refusal.answerIncomplete",
  EPISODE_MERGE_NUMBERING_PINNED: "episodeMerge.refusal.numberingPinned",
  EPISODE_MERGE_RELEASE_ORDER_CONFLICT:
    "episodeMerge.refusal.releaseOrderConflict",
  EPISODE_MERGE_TITLE_BUSY: "episodeMerge.refusal.titleBusy",
  EPISODE_MERGE_DOWNLOAD_BUSY: "episodeMerge.refusal.downloadBusy",
  EPISODE_MERGE_SEASON_MISSING: "episodeMerge.refusal.seasonMissing",
  EPISODE_MERGE_RUN_NOT_FOUND: "episodeMerge.refusal.runNotFound",
  EPISODE_MERGE_ALREADY_UNDONE: "episodeMerge.refusal.alreadyUndone",
  EPISODE_MERGE_LINKS_CHANGED: "episodeMerge.refusal.linksChanged",
  EPISODE_MERGE_POSITION_TAKEN: "episodeMerge.refusal.positionTaken",
  EPISODE_MERGE_INVALID_UNDO_TARGET: "episodeMerge.refusal.invalidUndoTarget",
  EPISODE_MERGE_IDS_DISAGREE: "episodeMerge.refusal.idsDisagree",
  EPISODE_MERGE_NUMBER_REUSED: "episodeMerge.refusal.numberReused",
  EPISODE_MERGE_SEASON_STILL_NAMED: "episodeMerge.refusal.seasonStillNamed",
  EPISODE_MERGE_SPECIAL: "episodeMerge.refusal.special",
  EPISODE_MERGE_NUMBER_UNRESOLVED: "episodeMerge.refusal.numberUnresolved",
  EPISODE_MERGE_OFFER_CONFLICT: "episodeMerge.refusal.offerConflict",
  EPISODE_MERGE_DISC_CONFLICT: "episodeMerge.refusal.discConflict",
  EPISODE_MERGE_PENDING_DELETION: "episodeMerge.refusal.pendingDeletion",
  EPISODE_MERGE_KEPT_APART: "episodeMerge.refusal.keptApart",
};

export function episodeMergeRefusalKey(reason: string): string | null {
  return Object.hasOwn(EPISODE_MERGE_REFUSAL_KEYS, reason)
    ? EPISODE_MERGE_REFUSAL_KEYS[reason]
    : null;
}

export function changedEpisodeMergePreviewReason(
  error: unknown,
): string | null {
  const reason = graphQlErrorExtension(error, "VALIDATION_ERROR", "reason");
  return reason !== null && CHANGED_PREVIEW_REASONS.has(reason) ? reason : null;
}

export function episodeMergeErrorMessage(
  error: unknown,
  t: ErrorTranslate,
  fallback: string,
): string {
  const reason = graphQlErrorExtension(error, "VALIDATION_ERROR", "reason");
  if (hasGraphQlErrorCode(error, "LOCATION_OPERATION_BUSY")) {
    return t("episodeMerge.refusal.titleBusy");
  }
  const key = reason === null ? null : episodeMergeRefusalKey(reason);
  return key ? t(key) : userFacingGraphQlErrorMessage(error, fallback, t);
}

export type EpisodeMergePreviewPage = {
  fingerprint: string;
  totalPairs: number;
  pairsToMerge: number;
  pairsRefused: number;
  refusals: { reason: string; pairs: number }[];
  totalFileChanges: number;
  totalRenumbered: number;
  totalEmptiedSeasons: number;
  pairs: {
    fromEpisodeId: string;
    intoEpisodeId: string;
    fromSeason: string;
    fromEpisode: string;
    intoSeason: string;
    intoEpisode: string;
    refusal: string | null;
  }[];
  fileChanges: {
    fileId: string;
    filePath: string;
    fromEpisodeId: string;
    intoEpisodeId: string;
    roleBefore: string;
    roleAfter: string;
  }[];
  renumbered: {
    episodeId: string;
    fromSeason: string;
    fromEpisode: string;
    toSeason: string;
    toEpisode: string;
  }[];
  emptiedSeasons: { collectionId: string; seasonNumber: string }[];
};

type EpisodeMergeNumbering = {
  seasonNumber: string | null;
  episodeNumber: string | null;
  absoluteNumber: string | null;
};

export type EpisodeMergeRecord = {
  id: string;
  runId: string;
  fromEpisodeId: string;
  intoEpisodeId: string;
  fromNumbering: EpisodeMergeNumbering | null;
  intoNumbering: EpisodeMergeNumbering | null;
  origin: "OPERATOR" | "AUTOMATIC";
  createdAt: string;
  undoneAt: string | null;
};

export type EpisodeMergeHistoryPair = EpisodeMergeRecord & {
  before: string;
  after: string;
};

type EpisodeMergeHistoryRun = Pick<
  EpisodeMergeRecord,
  "runId" | "createdAt" | "origin"
> & { pairs: EpisodeMergeHistoryPair[]; canUndo: boolean };

export function appendEpisodeMergePreview(
  current: EpisodeMergePreviewPage,
  next: EpisodeMergePreviewPage,
): EpisodeMergePreviewPage | null {
  if (current.fingerprint !== next.fingerprint) return null;

  return {
    ...current,
    pairs: [...current.pairs, ...next.pairs],
    fileChanges: [...current.fileChanges, ...next.fileChanges],
    renumbered: [...current.renumbered, ...next.renumbered],
    emptiedSeasons: [...current.emptiedSeasons, ...next.emptiedSeasons],
  };
}

function episodePosition(
  season: string | null | undefined,
  episode: string | null | undefined,
  fallback: string,
): string {
  return season && episode
    ? `S${season.padStart(2, "0")}E${episode.padStart(2, "0")}`
    : fallback;
}

function historyEpisodePosition(
  numbering: EpisodeMergeNumbering | null,
  episodeId: string,
): string {
  return episodePosition(
    numbering?.seasonNumber,
    numbering?.episodeNumber,
    numbering?.absoluteNumber || episodeId,
  );
}

export function buildEpisodeMergePreview(page: EpisodeMergePreviewPage) {
  const beforeById = new Map<string, string>();
  const afterById = new Map<string, string>();
  const pairRows = page.pairs.map((pair) => {
    const before = episodePosition(
      pair.fromSeason,
      pair.fromEpisode,
      pair.fromEpisodeId,
    );
    const after = episodePosition(
      pair.intoSeason,
      pair.intoEpisode,
      pair.intoEpisodeId,
    );
    beforeById.set(pair.fromEpisodeId, before);
    if (pair.refusal === null) afterById.set(pair.intoEpisodeId, after);
    return { id: pair.fromEpisodeId, before, after, refusal: pair.refusal };
  });
  const renumberedRows = page.renumbered.map((row) => {
    const before = episodePosition(
      row.fromSeason,
      row.fromEpisode,
      row.episodeId,
    );
    const after = episodePosition(row.toSeason, row.toEpisode, row.episodeId);
    beforeById.set(row.episodeId, before);
    afterById.set(row.episodeId, after);
    return { id: row.episodeId, before, after };
  });
  // Once all renumberings are loaded, a kept row missing from that list
  // has the same position before and after.
  const renumberingComplete = page.renumbered.length === page.totalRenumbered;
  const fileRows = page.fileChanges.map((link) => ({
    ...link,
    before:
      beforeById.get(link.fromEpisodeId) ??
      (renumberingComplete ? afterById.get(link.fromEpisodeId) : undefined) ??
      link.fromEpisodeId,
    after: afterById.get(link.intoEpisodeId) ?? link.intoEpisodeId,
  }));

  return {
    ...page,
    pairRows,
    fileRows,
    renumberedRows,
    hasMore:
      page.pairs.length < page.totalPairs ||
      page.fileChanges.length < page.totalFileChanges ||
      page.renumbered.length < page.totalRenumbered ||
      page.emptiedSeasons.length < page.totalEmptiedSeasons,
  };
}

export function groupEpisodeMergeHistory(
  records: readonly EpisodeMergeRecord[],
): EpisodeMergeHistoryRun[] {
  const runs = new Map<string, EpisodeMergeHistoryRun>();
  const seen = new Set<string>();
  for (const pair of records) {
    if (seen.has(pair.id)) continue;
    seen.add(pair.id);
    let run = runs.get(pair.runId);
    if (!run) {
      run = {
        runId: pair.runId,
        createdAt: pair.createdAt,
        origin: pair.origin,
        pairs: [],
        canUndo: false,
      };
      runs.set(pair.runId, run);
    }
    run.pairs.push({
      ...pair,
      before: historyEpisodePosition(pair.fromNumbering, pair.fromEpisodeId),
      after: historyEpisodePosition(pair.intoNumbering, pair.intoEpisodeId),
    });
    run.canUndo ||= pair.undoneAt === null;
  }
  return [...runs.values()];
}
