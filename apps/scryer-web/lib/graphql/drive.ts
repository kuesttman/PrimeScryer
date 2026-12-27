export const driveConnectionsQuery = `query DriveConnections {
  driveAccounts {
    id
    email
    shortKeyId
    isPrimary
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
        read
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
