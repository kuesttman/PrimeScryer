export type ListedSourceKind =
  | "DRIVE"
  | "DOWNLOAD_SERVICE"
  | "PLAYLIST"
  | "TELEGRAM"
  | "PROGRAM"
  | "INDEXER"
  | "DOWNLOAD_CLIENT";

export type ListedSourceState =
  "READY" | "EXPIRING" | "EXPIRED" | "NO_PROGRAM" | "ERROR";

export type ListedSource = {
  id: string;
  kind: ListedSourceKind;
  name: string | null;
  account: string | null;
  enabled: boolean;
  state: ListedSourceState;
  validUntil: string | null;
  daysLeft: number | null;
  serverId: string | null;
};

export type SourceList = { nodes: ListedSource[]; truncated: boolean };

export type SourceProgramInput = {
  name: string;
  enabled: boolean;
  validUntil: string | null;
  serverId: string | null;
};

export const sourceListQuery = `query UnifiedSourceList {
  unifiedAcquisitionSources {
    nodes { id kind name account enabled state validUntil daysLeft serverId }
    truncated
  }
}`;

export const sourceProgramServersQuery = `query SourceProgramServers {
  externalServers { id name }
}`;

export const moveListedSourceMutation = `mutation MoveListedSource($id: ID!, $targetId: ID!) {
  moveUnifiedAcquisitionSource(id: $id, targetId: $targetId)
}`;

export const createSourceProgramMutation = `mutation CreateSourceProgram($input: AcquisitionSourceProgramInput!) {
  createAcquisitionSourceProgram(input: $input)
}`;

export const updateSourceProgramMutation = `mutation UpdateSourceProgram($id: ID!, $input: AcquisitionSourceProgramInput!) {
  updateAcquisitionSourceProgram(id: $id, input: $input)
}`;

export const deleteSourceProgramMutation = `mutation DeleteSourceProgram($id: ID!) {
  deleteAcquisitionSourceProgram(id: $id)
}`;
