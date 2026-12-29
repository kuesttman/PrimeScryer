export type IntakeRule = {
  action: "INCLUDE" | "EXCLUDE";
  syntax: "GLOB" | "REGEX";
  target: "DIRECTORY" | "FILE";
  pattern: string;
};

export type IntakeDraft = {
  rootId: string;
  folderId: string;
  rules: IntakeRule[];
};

export const EXAMPLE_INTAKE_RULE: IntakeRule = {
  action: "EXCLUDE",
  syntax: "GLOB",
  target: "DIRECTORY",
  pattern: "**/Samples/",
};

export function sameIntakeDraft(
  left: IntakeDraft,
  right: IntakeDraft,
): boolean {
  return (
    left.rootId === right.rootId &&
    left.folderId === right.folderId &&
    left.rules.length === right.rules.length &&
    left.rules.every((rule, index) => {
      const candidate = right.rules[index];
      return (
        rule.action === candidate.action &&
        rule.target === candidate.target &&
        rule.syntax === candidate.syntax &&
        rule.pattern === candidate.pattern
      );
    })
  );
}

export function mergeIntakePage<T extends { id: string }>(
  previous: { items: T[]; nextCursor: string | null } | null,
  next: { items: T[]; nextCursor: string | null },
) {
  const items = new Map(previous?.items.map((item) => [item.id, item]));
  for (const item of next.items) {
    if (!items.has(item.id)) items.set(item.id, item);
  }
  return { items: [...items.values()], nextCursor: next.nextCursor };
}
