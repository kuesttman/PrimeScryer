import { hasGraphQlErrorReason } from "../graphql/error-message.ts";
import type { Facet } from "../types/titles";

export type IntakeKind = Facet | "CARTOON";

export type IntakeRoute = {
  kind: IntakeKind;
  libraryId: string;
  rootId: string;
  driveId: string;
};

export type IntakePlan = {
  state: "RESOLVING" | "READY" | "FAILED";
  version: number;
  reason: string | null;
  routes: IntakeRoute[];
};

export type IntakeGroup = {
  id: string;
  label: string;
  titleId: string | null;
  version: number;
};

export type IntakePlanFile = {
  id: string;
  sourceName: string;
  sourcePath: string;
  decision: string;
  reason: string;
  pair: { mediaFileId: string | null; path: string } | null;
  destination: {
    driveFolderId: string;
    relativePath: string;
    name: string;
  } | null;
};

export type IntakeGroupCorrection = {
  keep: boolean;
  kind?: IntakeKind;
  season?: number;
  titleId?: string;
};

export type GroupRestore = { id: string; pages: number };
export type IntakePage<T> = { items: T[]; nextCursor: string | null };

export function intakeRouteFacet(kind: IntakeKind): Facet {
  return kind === "CARTOON" ? "SERIES" : kind;
}

export function intakeGroupLinkKey(titleId: string | null) {
  return titleId ? "intake.plan.linked" : "intake.plan.unlinked";
}

export function intakeCorrectionRefresh(
  restore: GroupRestore,
  outcome: { ok: true } | { ok: false; error: unknown },
) {
  const conflict =
    !outcome.ok &&
    hasGraphQlErrorReason(
      outcome.error,
      "INTAKE_GROUP_VERSION",
      "VALIDATION_ERROR",
    );
  return outcome.ok || conflict ? { restore, conflict } : null;
}

/** Cursors belong to a single snapshot. Restoration starts at its first page. */
export async function readIntakePages<T>(
  read: (after: string | null) => Promise<IntakePage<T>>,
  after: string | null,
  depth: number,
  current: () => boolean,
) {
  const items: T[] = [];
  let nextCursor = after;
  let pages = 0;
  do {
    const page = await read(nextCursor);
    if (!current()) return null;
    items.push(...page.items);
    nextCursor = page.nextCursor;
    pages++;
  } while (nextCursor && pages < depth);
  return { items, nextCursor, pages };
}

/** Each new read or change of scope invalidates the previous response. */
export function createIntakeRequestGuard() {
  let latest = 0;
  return {
    begin() {
      const sequence = ++latest;
      return () => latest === sequence;
    },
    invalidate() {
      latest++;
    },
  };
}

export function compareIntakeFile(
  file: Pick<
    IntakePlanFile,
    "sourceName" | "sourcePath" | "decision" | "pair"
  > & {
    destination: { relativePath: string; name: string } | null;
  },
  sourceFolder: string,
  destinationRoot = "",
) {
  const parent = file.sourcePath.slice(
    0,
    Math.max(file.sourcePath.lastIndexOf("/"), 0),
  );
  const comparedPath =
    file.decision === "IDENTICAL" ||
    file.decision === "ADDITIONAL_VERSION" ||
    file.decision === "ALREADY_PRESENT"
      ? file.pair?.path
      : undefined;
  // A pair without a catalog ID is another file of this intake folder.
  const comparedRoot = file.pair?.mediaFileId ? "" : sourceFolder;
  const separator = comparedPath?.lastIndexOf("/") ?? -1;
  return {
    before: {
      name: file.sourceName,
      folder: [sourceFolder, parent].filter(Boolean).join("/"),
    },
    after: file.destination && {
      name: file.destination.name,
      folder: [destinationRoot, file.destination.relativePath]
        .filter(Boolean)
        .join("/"),
    },
    compared: comparedPath
      ? {
          name: comparedPath.slice(separator + 1),
          folder:
            separator === 0
              ? "/"
              : [comparedRoot, comparedPath.slice(0, Math.max(separator, 0))]
                  .filter(Boolean)
                  .join("/"),
        }
      : null,
  };
}
