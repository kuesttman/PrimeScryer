import type {
  SourceKind,
  SourceRevision,
} from "../utils/acquisition-sources.ts";

export type AcquisitionSourceRow = SourceRevision & {
  kind: SourceKind;
  nativeRef: string;
  name: string | null;
  enabled: boolean;
  requestLimit: number | null;
  windowSeconds: number | null;
  maxInFlight: number | null;
  downloadClientId: string | null;
  testedAt: string | null;
  testReason: string | null;
  reason: string | null;
};

export type DownloadClientOption = { id: string; name: string };

export const acquisitionSourcesQuery = `query SettingsAcquisitionSources($first: Int!, $offset: Int!) {
  acquisitionSources(first: $first, offset: $offset) {
    nodes {
      id revision kind nativeRef name enabled requestLimit windowSeconds
      maxInFlight downloadClientId testedAt testReason reason
    }
  }
}`;

export const linkedSourceRefsQuery = `query LinkedAcquisitionSourceRefs($first: Int!, $offset: Int!) {
  acquisitionSources(first: $first, offset: $offset) {
    nodes { nativeRef }
    hasMore
  }
}`;

export const linkableSourceIndexersQuery = `query SourceIndexerOptions {
  torznab: indexers(providerType: "torznab") { id name }
  newznab: indexers(providerType: "newznab") { id name }
}`;

export const acquisitionSourceIndexerSettingsQuery = `query SourceIndexerSettings($providerType: String!) {
  indexers(providerType: $providerType) { id hasApiKey isEnabled isManaged }
}`;

export const acquisitionSourceClientsQuery = `query SourceDownloadClientOptions {
  downloadClientConfigs { id name }
}`;

export const createAcquisitionSourceMutation = `mutation CreateSource($input: CreateAcquisitionSourceInput!) {
  createAcquisitionSource(input: $input) { id }
}`;

export const linkAcquisitionSourceMutation = `mutation LinkSource($nativeRef: ID!) {
  linkAcquisitionSource(nativeRef: $nativeRef) { id }
}`;

export const updateAcquisitionSourceMutation = `mutation UpdateSource($id: ID!, $input: UpdateAcquisitionSourceInput!) {
  updateAcquisitionSource(id: $id, input: $input) { id }
}`;

export const setAcquisitionSourceEnabledMutation = `mutation SetSourceEnabled($id: ID!, $enabled: Boolean!) {
  setAcquisitionSourceEnabled(id: $id, enabled: $enabled) { id }
}`;

export const reorderAcquisitionSourcesMutation = `mutation ReorderSources($order: [AcquisitionSourceRevisionInput!]!) {
  reorderAcquisitionSources(order: $order)
}`;

export const unlinkAcquisitionSourceMutation = `mutation UnlinkSource($id: ID!) {
  unlinkAcquisitionSource(id: $id)
}`;
