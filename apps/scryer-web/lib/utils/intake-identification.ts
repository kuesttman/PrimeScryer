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

export function intakeRouteFacet(kind: IntakeKind): Facet {
  return kind === "CARTOON" ? "SERIES" : kind;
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
  file: {
    sourceName: string;
    sourcePath: string;
    destination: { relativePath: string; name: string } | null;
  },
  sourceFolder: string,
  destinationRoot = "",
) {
  const parent = file.sourcePath.slice(
    0,
    Math.max(file.sourcePath.lastIndexOf("/"), 0),
  );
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
  };
}
