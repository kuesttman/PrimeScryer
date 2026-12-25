import { canFixConflictMatch } from "./pending-import-conflicts.ts";

/**
 * What a pending import asks of the person reviewing it: which title it is,
 * which episode of a known title it is, or something that is not an identity
 * question at all (a folder-ownership conflict, a numbering layout choice).
 */
export type PendingImportDecisionKind = "title" | "episode" | "other";

export type PendingImportDecision = {
  kind: PendingImportDecisionKind;
  /** The reason describes who owns a folder, not what the item is. */
  ownershipConflict: boolean;
  /** The title's first scan waits for its numbering layout. */
  layoutChoice: boolean;
  /** Metadata search or episode binding can repair the item. */
  canSearchOrBind: boolean;
  /** A movie conflict that may simply be matched to the wrong title. */
  canFixMatch: boolean;
};

type DecisionItem = {
  facet: string;
  reason: string;
  titleId?: string | null;
};

const FOLDER_OWNERSHIP_REASONS = new Set([
  "title_already_owns_another_folder",
  "folder_ownership_changed_by_user",
  "invalid_title_folder_ownership",
]);

export function describePendingImportDecision(
  item: DecisionItem,
): PendingImportDecision {
  const hasTitle = Boolean(item.titleId);
  const ownershipConflict = FOLDER_OWNERSHIP_REASONS.has(item.reason);
  const layoutChoice =
    item.reason === "library_layout_choice_required" && hasTitle;
  const canSearchOrBind =
    !ownershipConflict &&
    !layoutChoice &&
    !(hasTitle && item.facet === "MOVIE");
  const canFixMatch = canFixConflictMatch(item);
  const kind: PendingImportDecisionKind =
    canFixMatch || (canSearchOrBind && !hasTitle)
      ? "title"
      : canSearchOrBind
        ? "episode"
        : "other";

  return {
    kind,
    ownershipConflict,
    layoutChoice,
    canSearchOrBind,
    canFixMatch,
  };
}

/** The reason's sentence, or the raw scanner code for one without a sentence. */
export function pendingImportReasonLabel(
  reason: string,
  t: (key: string) => string,
): string {
  const key = `pendingImports.reason.${reason}`;
  const label = t(key);
  return label === key ? reason : label;
}

export type PathParts = { folder: string; name: string };

/** Splits a stored path into its containing folder and its last segment. */
export function splitPendingImportPath(path: string): PathParts {
  const trimmed = path.replace(/[\\/]+$/, "");
  const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  if (cut < 0) {
    return { folder: "", name: trimmed };
  }
  return { folder: trimmed.slice(0, cut + 1), name: trimmed.slice(cut + 1) };
}

export type PathExternalId = {
  source: "tmdb" | "tvdb" | "imdb";
  value: string;
};

// `[tmdbid-30984]`, `{tmdb-30984}`, `[imdbid-tt0000000]`, `{tvdb-12345}`:
// the folder tags media servers and the scanner already read.
const PATH_EXTERNAL_ID =
  /[[{(]\s*(tmdb|tvdb|imdb)(?:id)?\s*[-=:]\s*(tt\d+|\d+)\s*[\]})]/gi;

/** External ids written as tags in a path, in the order they appear. */
export function externalIdsInPath(path: string): PathExternalId[] {
  const found: PathExternalId[] = [];
  for (const match of path.matchAll(PATH_EXTERNAL_ID)) {
    const source = match[1]!.toLowerCase() as PathExternalId["source"];
    const value = match[2]!.toLowerCase();
    if (!found.some((id) => id.source === source && id.value === value)) {
      found.push({ source, value });
    }
  }
  return found;
}

/** A fact that supports, or weighs against, one candidate for one item. */
export type CandidateEvidence =
  | { kind: "PATH_ID"; source: PathExternalId["source"]; value: string }
  | { kind: "YEAR_MATCH"; year: number }
  | { kind: "YEAR_DIFFERS"; candidateYear: number; fileYear: number }
  | { kind: "SCAN_RESULT" };

type EvidenceItem = {
  path: string;
  yearHint?: number | null;
  searchAttempts: { topResults: string[] }[];
};

type EvidenceCandidate = {
  name: string;
  year: number | null;
  tvdbId?: string | null;
  tmdbId?: number | null;
  imdbId?: string | null;
  externalIds?: Array<{ source: string; value: string }>;
};

function candidateExternalIds(candidate: EvidenceCandidate): PathExternalId[] {
  const ids: PathExternalId[] = [];
  const push = (source: string, value: string | number | null | undefined) => {
    const text = value == null ? "" : String(value).trim().toLowerCase();
    const known = source.trim().toLowerCase();
    if (text && (known === "tmdb" || known === "tvdb" || known === "imdb")) {
      ids.push({ source: known, value: text });
    }
  };
  push("tmdb", candidate.tmdbId);
  push("tvdb", candidate.tvdbId);
  push("imdb", candidate.imdbId);
  for (const id of candidate.externalIds ?? []) {
    push(id.source, id.value);
  }
  return ids;
}

/**
 * The scanner keeps the first results of each search as `Name (year)`, or
 * the bare name for a result without a year.
 */
function scanResultLabel(candidate: EvidenceCandidate): string {
  return candidate.year == null
    ? candidate.name
    : `${candidate.name} (${candidate.year})`;
}

/**
 * Facts already on screen that bear on one candidate, strongest first. They
 * describe the item and the candidate; they are not the scanner's own verdict.
 */
export function candidateEvidence(
  item: EvidenceItem,
  candidate: EvidenceCandidate,
): CandidateEvidence[] {
  const evidence: CandidateEvidence[] = [];

  const candidateIds = candidateExternalIds(candidate);
  const pathId = externalIdsInPath(item.path).find((tag) =>
    candidateIds.some(
      (id) => id.source === tag.source && id.value === tag.value,
    ),
  );
  if (pathId) {
    evidence.push({ kind: "PATH_ID", ...pathId });
  }

  if (typeof item.yearHint === "number" && candidate.year != null) {
    evidence.push(
      candidate.year === item.yearHint
        ? { kind: "YEAR_MATCH", year: candidate.year }
        : {
            kind: "YEAR_DIFFERS",
            candidateYear: candidate.year,
            fileYear: item.yearHint,
          },
    );
  }

  const label = scanResultLabel(candidate);
  if (
    item.searchAttempts.some((attempt) => attempt.topResults.includes(label))
  ) {
    evidence.push({ kind: "SCAN_RESULT" });
  }

  return evidence;
}

/** Where the review stands: a page of the queue and an item on that page. */
export type ReviewCursor = { offset: number; index: number };

/** The 1-based place of the cursor in the whole queue. */
export function reviewPosition(cursor: ReviewCursor): number {
  return cursor.offset + cursor.index + 1;
}

/** Keeps an index on a page that may have shrunk; -1 for an empty page. */
export function clampReviewIndex(index: number, itemCount: number): number {
  if (itemCount <= 0) {
    return -1;
  }
  return Math.min(Math.max(0, index), itemCount - 1);
}

/** The cursor after skipping the current item, or null at the queue's end. */
export function nextReviewCursor(
  cursor: ReviewCursor,
  page: { pageSize: number; itemCount: number; totalCount: number },
): ReviewCursor | null {
  if (cursor.index + 1 < page.itemCount) {
    return { offset: cursor.offset, index: cursor.index + 1 };
  }
  if (cursor.offset + page.pageSize < page.totalCount) {
    return { offset: cursor.offset + page.pageSize, index: 0 };
  }
  return null;
}

/** The cursor one item back, or null at the queue's start. */
export function previousReviewCursor(
  cursor: ReviewCursor,
  page: { pageSize: number },
): ReviewCursor | null {
  if (cursor.index > 0) {
    return { offset: cursor.offset, index: cursor.index - 1 };
  }
  if (cursor.offset > 0) {
    return {
      offset: Math.max(0, cursor.offset - page.pageSize),
      index: page.pageSize - 1,
    };
  }
  return null;
}

export type ReviewKeyAction =
  | { type: "NEXT" }
  | { type: "PREVIOUS" }
  | { type: "HIGHLIGHT_NEXT" }
  | { type: "HIGHLIGHT_PREVIOUS" }
  | { type: "HIGHLIGHT"; index: number }
  | { type: "ACCEPT" }
  | { type: "FOCUS_SEARCH" }
  | { type: "MARK_UNKNOWN" }
  | { type: "BLUR" }
  | { type: "EXIT" };

export type ReviewKeyEvent = {
  key: string;
  ctrlKey?: boolean;
  metaKey?: boolean;
  altKey?: boolean;
};

export type ReviewKeyContext = {
  /** Focus is in a text field, a select or other editable content. */
  typing: boolean;
  /** Focus is on a control that handles Enter itself. */
  onControl: boolean;
  /** A dialog, menu or popover is open and owns the keyboard. */
  overlayOpen: boolean;
  /** A decision is being saved. */
  busy: boolean;
};

/**
 * The review action a key press asks for, or null when the key belongs to the
 * browser, a field, an open overlay or nothing.
 */
export function reviewKeyAction(
  event: ReviewKeyEvent,
  context: ReviewKeyContext,
): ReviewKeyAction | null {
  if (event.ctrlKey || event.metaKey || event.altKey || context.overlayOpen) {
    return null;
  }
  if (context.typing) {
    return event.key === "Escape" ? { type: "BLUR" } : null;
  }
  if (event.key === "Escape") {
    return { type: "EXIT" };
  }
  // "/" belongs to the global search in the header; the review uses S.
  if (event.key === "s" || event.key === "S") {
    return { type: "FOCUS_SEARCH" };
  }
  if (event.key === "ArrowDown") {
    return { type: "HIGHLIGHT_NEXT" };
  }
  if (event.key === "ArrowUp") {
    return { type: "HIGHLIGHT_PREVIOUS" };
  }
  if (/^[1-9]$/.test(event.key)) {
    return { type: "HIGHLIGHT", index: Number(event.key) - 1 };
  }
  if (context.busy) {
    return null;
  }
  switch (event.key) {
    case "j":
    case "J":
      return { type: "NEXT" };
    case "k":
    case "K":
      return { type: "PREVIOUS" };
    case "u":
    case "U":
      return { type: "MARK_UNKNOWN" };
    case "Enter":
      return context.onControl ? null : { type: "ACCEPT" };
    default:
      return null;
  }
}

/**
 * Whether a click is the second or later click of a multi-click. A button that
 * swaps what it acts on between clicks (skip, previous) would otherwise act on
 * something the person never saw. Keyboard activation reports 0 and a single
 * click reports 1.
 */
export function isRepeatedClick(detail: number | undefined): boolean {
  return typeof detail === "number" && detail > 1;
}
