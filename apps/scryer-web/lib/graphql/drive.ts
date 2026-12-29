export const driveConnectionsQuery = `query DriveConnections {
  driveAccounts {
    id
    kind
    email
    shortKeyId
    isPrimary
    writeEnabled
    writeRevision
    lastTestedAt
    lastTestReason
  }
  driveRoots {
    driveId
    driveName
    folderId
    folderName
  }
}`;

export const driveSharedDrivesQuery = `query DriveSharedDrives($pageToken: String) {
  driveSharedDrives(pageToken: $pageToken) {
    drives {
      id
      name
      abilities {
        read
      }
    }
    nextPageToken
  }
}`;

export const driveFoldersQuery = `query DriveFolders($parentId: ID!, $pageToken: String) {
  driveFolders(parentId: $parentId, pageToken: $pageToken) {
    folders {
      id
      name
      abilities {
        read
      }
    }
    nextPageToken
  }
}`;

export const addDriveServiceAccountsMutation = `mutation AddDriveServiceAccounts($keyFiles: [DriveKeyFile!]!) {
  addDriveServiceAccounts(keyFiles: $keyFiles) {
    status
    email
    reason
  }
}`;

export const replaceDriveAccountKeyMutation = `mutation ReplaceDriveAccountKey($accountId: ID!, $keyFile: DriveKeyFile!) {
  replaceDriveAccountKey(accountId: $accountId, keyFile: $keyFile)
}`;

export const setPrimaryDriveAccountMutation = `mutation SetPrimaryDriveAccount($accountId: ID!) {
  setPrimaryDriveAccount(accountId: $accountId)
}`;

export const removeDriveAccountMutation = `mutation RemoveDriveAccount($accountId: ID!) {
  removeDriveAccount(accountId: $accountId)
}`;

export const testDriveAccountMutation = `mutation TestDriveAccount($accountId: ID!) {
  testDriveAccount(accountId: $accountId) {
    passed
    reason
    drives {
      id
      name
      abilities {
        deletePermanently
      }
    }
    moreDrives
  }
}`;

export const saveDriveRootMutation = `mutation SaveDriveRoot($driveId: ID!, $folderId: ID!) {
  saveDriveRoot(driveId: $driveId, folderId: $folderId) {
    driveId
  }
}`;

export const removeDriveRootMutation = `mutation RemoveDriveRoot($driveId: ID!) {
  removeDriveRoot(driveId: $driveId)
}`;

export const beginDriveOAuthMutation = `mutation BeginDriveOAuth($accountId: ID, $client: DriveOAuthSecret, $allowAccountChange: Boolean) {
  beginDriveOAuth(accountId: $accountId, client: $client, allowAccountChange: $allowAccountChange) {
    flowId
    authorizationUrl
  }
}`;

export const finishDriveOAuthMutation = `mutation FinishDriveOAuth($flowId: ID!, $response: DriveOAuthSecret!) {
  finishDriveOAuth(flowId: $flowId, response: $response)
}`;

export const setDriveAccountWriteAccessMutation = `mutation SetDriveAccountWriteAccess($accountId: ID!, $expectedRevision: Long!, $enabled: Boolean!) {
  setDriveAccountWriteAccess(accountId: $accountId, expectedRevision: $expectedRevision, enabled: $enabled) {
    flowId
    authorizationUrl
  }
}`;

export const driveRootDiagnosticsQuery = `query DriveRootDiagnostics($accountId: ID!) {
  driveRootDiagnostics(accountId: $accountId) {
    driveId
    driveName
    folderName
    capabilities {
      canAddChildren
      canMoveChildrenWithinDrive
      canMoveChildrenOutOfDrive
      canRename
      canCopy
      canDelete
      warnings
    }
    reason
  }
}`;
