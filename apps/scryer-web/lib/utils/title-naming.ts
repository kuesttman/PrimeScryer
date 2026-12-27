type TitleNaming = { name: string; namingName: string | null };

export type TitleNamingAction =
  { kind: "keep" | "adopt" | "follow" } | { kind: "save"; name: string };

export function shouldShowTitleNamingNotice(
  { name, namingName }: TitleNaming,
  kept: TitleNaming | null = null,
) {
  return (
    namingName !== null &&
    namingName !== name &&
    !(kept?.name === name && kept.namingName === namingName)
  );
}

export function titleNamingRequest(
  title: TitleNaming & { id: string; facet: string },
  action: TitleNamingAction,
) {
  const { id, facet, name, namingName } = title;
  switch (action.kind) {
    case "keep":
      return namingName === null
        ? { kind: "folder" as const, variables: { titleIds: [id], facet } }
        : null;
    case "adopt":
      return { kind: "set" as const, variables: { titleId: id, facet, name } };
    case "follow":
      return {
        kind: "set" as const,
        variables: { titleId: id, facet, name: null },
      };
    case "save":
      return {
        kind: "set" as const,
        variables: { titleId: id, facet, name: action.name },
      };
  }
}
