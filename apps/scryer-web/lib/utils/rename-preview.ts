export type RenameSituationCount = {
  situation: string;
  count: number;
};

export type RenamePreviewItem = {
  currentPath: string;
  proposedPath: string | null;
  situation: string;
  reasonCode: string;
  facts: {
    audio: string;
    resolution: string | null;
    dynamicRange: string | null;
    videoCodec: string | null;
    bitrateBps: number | string | null;
  } | null;
};

const PRIORITY: ReadonlyMap<string, number> = new Map([
  ["COLLISION", 0],
  ["BLOCKED", 1],
]);

export function compareRenameSituations(
  left: { situation: string },
  right: { situation: string },
): number {
  return (
    (PRIORITY.get(left.situation) ?? 2) - (PRIORITY.get(right.situation) ?? 2)
  );
}

export function filterRenamePreview<T extends { situation: string }>(
  items: readonly T[],
  situation: string | null,
): T[] {
  const selected =
    situation === null
      ? [...items]
      : items.filter((item) => item.situation === situation);
  return selected.sort(compareRenameSituations);
}

export function sumRenameSituationCounts(
  counts: Iterable<RenameSituationCount>,
): RenameSituationCount[] {
  const totals = new Map<string, number>();
  for (const { situation, count } of counts) {
    totals.set(situation, (totals.get(situation) ?? 0) + count);
  }
  return [...totals]
    .map(([situation, count]) => ({ situation, count }))
    .sort(compareRenameSituations);
}

const WORD_CHARACTER = /[\p{L}\p{M}\p{N}]/u;

function changedParts(current: string, proposed: string) {
  const before = Array.from(current);
  const after = Array.from(proposed);
  let start = 0;
  while (
    start < Math.min(before.length, after.length) &&
    before[start] === after[start]
  ) {
    start += 1;
  }
  let suffix = 0;
  while (
    suffix < Math.min(before.length, after.length) - start &&
    before[before.length - suffix - 1] === after[after.length - suffix - 1]
  ) {
    suffix += 1;
  }
  // A change inside a word highlights the whole word.
  const isWord = (value: string | undefined) =>
    value !== undefined && WORD_CHARACTER.test(value);
  if (isWord(before[start]) || isWord(after[start])) {
    while (start > 0 && isWord(before[start - 1])) start -= 1;
  }
  if (
    isWord(before[before.length - suffix - 1]) ||
    isWord(after[after.length - suffix - 1])
  ) {
    while (suffix > 0 && isWord(before[before.length - suffix])) suffix -= 1;
  }

  const split = (value: string[]) => ({
    prefix: value.slice(0, start).join(""),
    change: value.slice(start, value.length - suffix).join(""),
    suffix: value.slice(value.length - suffix).join(""),
  });
  return { current: split(before), proposed: split(after) };
}

export function compareRenamePaths(current: string, proposed: string) {
  const split = (path: string) => {
    const separator = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
    return [path.slice(0, separator + 1), path.slice(separator + 1)] as const;
  };
  const [currentFolder, currentName] = split(current);
  const [proposedFolder, proposedName] = split(proposed);
  const folder = changedParts(currentFolder, proposedFolder);
  const name = changedParts(currentName, proposedName);
  return {
    current: [folder.current, name.current],
    proposed: [folder.proposed, name.proposed],
  };
}
