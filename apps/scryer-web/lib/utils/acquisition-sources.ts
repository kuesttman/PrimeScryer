import type { DecisionTagSymbol, DecisionTagTone } from "./decision-tags.ts";

export type SourceKind = "TORZNAB" | "NEWZNAB";
export type SourceRevision = { id: string; revision: number };

export type SourceDraft = {
  kind: SourceKind;
  name: string;
  baseUrl: string;
  apiKey: string;
  clearApiKey?: boolean;
  downloadClientId: string;
  requestLimit: string;
  windowSeconds: string;
  maxInFlight: string;
};

export type SourceLimits = {
  requestLimit?: number;
  windowSeconds?: number;
  maxInFlight?: number;
};

type SourcePatch = {
  name?: string;
  baseUrl?: string;
  apiKey?: string;
  limits?: SourceLimits;
};

type SourceCreate = SourcePatch & {
  kind: SourceKind;
  name: string;
  baseUrl: string;
  downloadClientId?: string;
};

type InputResult<T> = { input: T } | { errorKey: string };

const INVALID_LIMITS = "error.reason.ACQUISITION_SOURCE_INVALID_LIMITS";
const INVALID_CONFIGURATION =
  "error.reason.ACQUISITION_SOURCE_INVALID_CONFIGURATION";

export function sourcePageWindow(page: number, pageSize: number) {
  const offset = page * pageSize;
  const skip = page === 0 ? 0 : 1;
  return {
    offset,
    skip,
    queryOffset: offset - skip,
    first: pageSize + skip + 1,
  };
}

export function moveSourceOrder(
  sources: readonly SourceRevision[],
  id: string,
  targetId: string,
): SourceRevision[] | null {
  const from = sources.findIndex((source) => source.id === id);
  const to = sources.findIndex((source) => source.id === targetId);
  if (from < 0 || to < 0 || from === to) return null;

  const start = Math.min(from, to);
  const order = sources
    .slice(start, Math.max(from, to) + 1)
    .map(({ id, revision }) => ({ id, revision }));
  const [moved] = order.splice(from - start, 1);
  order.splice(to - start, 0, moved);
  return order;
}

function parseLimit(value: string): number | undefined {
  const trimmed = value.trim();
  if (!trimmed) return undefined;
  return /^\d+$/.test(trimmed) ? Number(trimmed) : NaN;
}

function sourceLimits(draft: SourceDraft): SourceLimits | null {
  const requestLimit = parseLimit(draft.requestLimit);
  const windowSeconds = parseLimit(draft.windowSeconds);
  const maxInFlight = parseLimit(draft.maxInFlight);
  const entries = { requestLimit, windowSeconds, maxInFlight };
  if (
    (requestLimit === undefined) !== (windowSeconds === undefined) ||
    Object.values(entries).some(
      (n) =>
        n !== undefined && (!Number.isInteger(n) || n < 1 || n > 2147483647),
    )
  ) {
    return null;
  }
  return Object.fromEntries(
    Object.entries(entries).filter(([, value]) => value !== undefined),
  );
}

export function buildSourceCreate(
  draft: SourceDraft,
): InputResult<SourceCreate> {
  const limits = sourceLimits(draft);
  if (!limits) return { errorKey: INVALID_LIMITS };

  const name = draft.name.trim();
  const baseUrl = draft.baseUrl.trim();
  const apiKey = draft.apiKey.trim();
  if (!name || !baseUrl) return { errorKey: INVALID_CONFIGURATION };

  return {
    input: {
      kind: draft.kind,
      name,
      baseUrl,
      ...(apiKey && { apiKey }),
      ...(draft.downloadClientId && {
        downloadClientId: draft.downloadClientId,
      }),
      ...(Object.keys(limits).length > 0 && { limits }),
    },
  };
}

export function buildSourcePatch(
  initial: SourceDraft,
  draft: SourceDraft,
): InputResult<SourcePatch> {
  const name = draft.name.trim();
  const baseUrl = draft.baseUrl.trim();
  const apiKey = draft.apiKey.trim();
  const input: SourcePatch = {};

  if (name !== initial.name.trim()) {
    if (!name) return { errorKey: INVALID_CONFIGURATION };
    input.name = name;
  }
  if (baseUrl) input.baseUrl = baseUrl;
  if (draft.clearApiKey) input.apiKey = "";
  else if (apiKey) input.apiKey = apiKey;

  const limits = sourceLimits(draft);
  if (!limits) return { errorKey: INVALID_LIMITS };
  const originalLimits = sourceLimits(initial);
  if (
    limits.requestLimit !== originalLimits?.requestLimit ||
    limits.windowSeconds !== originalLimits?.windowSeconds ||
    limits.maxInFlight !== originalLimits?.maxInFlight
  ) {
    input.limits = limits;
  }
  return { input };
}

export function sourceStateTag(enabled: boolean): {
  key: string;
  tone: DecisionTagTone;
  symbol: DecisionTagSymbol;
} {
  return enabled
    ? { key: "label.enabled", tone: "positive", symbol: "bolt" }
    : { key: "label.disabled", tone: "neutral", symbol: "dash" };
}
