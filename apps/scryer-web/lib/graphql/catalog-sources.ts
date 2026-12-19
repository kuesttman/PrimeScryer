// Catalog source operations for Settings > Catalog sources. Each selects
// only what the screen shows; the source URL is never part of the API, only
// `hasUrl`.

const CATALOG_SOURCE_FIELDS = `
  id
  name
  origin
  hasUrl
  enabled
  syncIntervalSeconds
  nextSyncAt
  lastSyncAt
  lastSyncOutcome
  lastSyncReason
  lastSyncGeneration
  lastSyncEntriesAccepted
  lastSyncEntriesRejected
  archivedAt
`;

export const catalogSourcesQuery = `query CatalogSources($limit: Int, $cursor: String, $includeArchived: Boolean) {
  catalogSources(limit: $limit, cursor: $cursor, includeArchived: $includeArchived) {
    items {${CATALOG_SOURCE_FIELDS}}
    nextCursor
  }
}`;

export const catalogSourceSnapshotsQuery = `query CatalogSourceSnapshots($sourceId: ID!, $limit: Int, $cursor: String) {
  catalogSourceSnapshots(sourceId: $sourceId, limit: $limit, cursor: $cursor) {
    items {
      id
      generation
      status
      trigger
      failureReason
      entriesRead
      entriesAccepted
      entriesRejected
      duplicateEntries
      startedAt
    }
    nextCursor
  }
}`;

/** The newest snapshot of a source, to learn how a sync it started ended. */
export const catalogSourceLatestSnapshotQuery = `query CatalogSourceLatestSnapshot($sourceId: ID!) {
  catalogSourceSnapshots(sourceId: $sourceId, limit: 1) {
    items {
      id
      status
      failureReason
    }
  }
}`;

/**
 * What a change answers with: the screen reads the page again afterwards,
 * so it only needs the source's name for its message.
 */
const SAVED_CATALOG_SOURCE_FIELDS = `
    id
    name
`;

export const createCatalogSourceMutation = `mutation CreateCatalogSource($input: CreateCatalogSourceInput!) {
  createCatalogSource(input: $input) {${SAVED_CATALOG_SOURCE_FIELDS}}
}`;

export const updateCatalogSourceMutation = `mutation UpdateCatalogSource($input: UpdateCatalogSourceInput!) {
  updateCatalogSource(input: $input) {${SAVED_CATALOG_SOURCE_FIELDS}}
}`;

export const archiveCatalogSourceMutation = `mutation ArchiveCatalogSource($id: ID!) {
  archiveCatalogSource(id: $id) {${SAVED_CATALOG_SOURCE_FIELDS}}
}`;

export const unarchiveCatalogSourceMutation = `mutation UnarchiveCatalogSource($id: ID!) {
  unarchiveCatalogSource(id: $id) {${SAVED_CATALOG_SOURCE_FIELDS}}
}`;

export const syncCatalogSourceMutation = `mutation SyncCatalogSource($id: ID!) {
  syncCatalogSource(id: $id) {
    snapshotId
  }
}`;

export const uploadCatalogSourceMutation = `mutation UploadCatalogSource($id: ID!, $file: CatalogListUpload!) {
  uploadCatalogSource(id: $id, file: $file) {
    snapshotId
  }
}`;
