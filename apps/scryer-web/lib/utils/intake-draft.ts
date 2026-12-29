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
  pattern: "**/Anitsu-Moe/",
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
