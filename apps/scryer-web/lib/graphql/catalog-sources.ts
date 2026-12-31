// Catalog source operations for Settings > Catalog sources. Each selects
// only what the screen shows. Account credentials are write-only.

const CATALOG_SOURCE_FIELDS = `
  id
  name
  origin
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
  accounts {
    hasUrl
    expiresAt
    connections
    providerConnections
    providerStatus
    enabled
    transferStatus { activeTransfers }
  }
`;

export const catalogSourcesQuery = `query CatalogSources($limit: Int, $cursor: String, $includeArchived: Boolean) {
  catalogSources(limit: $limit, cursor: $cursor, includeArchived: $includeArchived) {
    items {${CATALOG_SOURCE_FIELDS}}
    nextCursor
  }
}`;

const CHECK_FIELDS = `
  expiresAt
  expiresOrigin
  providerStatus
  providerExpiresAt
  providerConnections
  providerActiveConnections
  checkedAt
  checkReason
`;

const ACCOUNT_FIELDS = `
  id
  label
  kind
  hasUrl
  fileSize
  fileUploadedAt
  ${CHECK_FIELDS}
  connections
  enabled
`;

export const catalogSourceAccountsQuery = `query CatalogSourceAccounts($id: ID!) {
  catalogSource(id: $id) {
    accounts {
      ${ACCOUNT_FIELDS}
      transferStatus { activeTransfers cooldownUntil cooldownReason }
    }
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

export const createCatalogSourceMutation = `mutation CreateCatalogSource($input: CreateCatalogSourceInput!, $withAccount: Boolean!) {
  createCatalogSource(input: $input) {
    ${SAVED_CATALOG_SOURCE_FIELDS}
    accounts @include(if: $withAccount) { ${ACCOUNT_FIELDS} }
  }
}`;

export const updateCatalogSourceMutation = `mutation UpdateCatalogSource($input: UpdateCatalogSourceInput!) {
  updateCatalogSource(input: $input) {${SAVED_CATALOG_SOURCE_FIELDS}}
}`;

export const addCatalogSourceAccountMutation = `mutation AddCatalogSourceAccount(
  $sourceId: ID!, $input: CatalogSourceAccountInput!
) {
  addCatalogSourceAccount(sourceId: $sourceId, input: $input) {
    accounts { ${ACCOUNT_FIELDS} }
  }
}`;

export const updateCatalogSourceAccountMutation = `mutation UpdateCatalogSourceAccount(
  $sourceId: ID!, $accountId: ID!, $input: UpdateCatalogSourceAccountInput!
) {
  updateCatalogSourceAccount(sourceId: $sourceId, accountId: $accountId, input: $input) {
    accounts { ${ACCOUNT_FIELDS} }
  }
}`;

export const checkCatalogSourceAccountMutation = `mutation CheckCatalogSourceAccount(
  $sourceId: ID!, $accountId: ID!
) {
  checkCatalogSourceAccount(sourceId: $sourceId, accountId: $accountId) {
    accounts { id ${CHECK_FIELDS} }
  }
}`;

export const removeCatalogSourceAccountMutation = `mutation RemoveCatalogSourceAccount(
  $sourceId: ID!, $accountId: ID!
) {
  removeCatalogSourceAccount(sourceId: $sourceId, accountId: $accountId) { id }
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
