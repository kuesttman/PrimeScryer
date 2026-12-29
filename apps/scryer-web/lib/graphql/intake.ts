const counts = `
  ruleMatches
  defaultMatches
  prunedDirectories
  admittedBytes
`;

const batch = `
  id
  state
  revision
  observed
  reason
  unusable
  ${counts}
`;

export const previewIntakeFilterPageQuery = `query PreviewIntakeFilterPage($input: IntakeFilterPageInput!) {
  previewIntakeFilterPage(input: $input) {
    items { id name }
    nextCursor
    ${counts}
  }
}`;

export const intakeBatchQuery = `query IntakeBatch($id: ID!) {
  intakeBatch(id: $id) { ${batch} }
}`;

export const currentIntakeBatchQuery = `query CurrentIntakeBatch {
  currentIntakeBatch {
    batch { ${batch} }
    rootId
    folderId
    folderName
    rules { action target syntax pattern }
  }
}`;

export const intakeItemsQuery = `query IntakeItems($batchId: ID!, $after: String, $decision: IntakeInventoryDecision!) {
  intakeItems(batchId: $batchId, after: $after, decision: $decision) {
    items { driveFileId name parentPath reason }
    nextCursor
  }
}`;

export const startIntakePreviewMutation = `mutation StartIntakePreview($input: StartIntakePreviewInput!) {
  startIntakePreview(input: $input) { ${batch} }
}`;

export const pauseIntakeBatchMutation = `mutation PauseIntakeBatch($batchId: ID!) {
  pauseIntakeBatch(batchId: $batchId) { ${batch} }
}`;

export const resumeIntakeBatchMutation = `mutation ResumeIntakeBatch($batchId: ID!) {
  resumeIntakeBatch(batchId: $batchId) { ${batch} }
}`;

export const cancelIntakeBatchMutation = `mutation CancelIntakeBatch($batchId: ID!) {
  cancelIntakeBatch(batchId: $batchId) { ${batch} }
}`;

export const saveIntakeProfileMutation = `mutation SaveIntakeProfile($batchId: ID!, $expectedRevision: Long!, $name: String!) {
  saveIntakeProfile(batchId: $batchId, expectedRevision: $expectedRevision, name: $name) { id }
}`;

export const intakeProfilesQuery = `query IntakeProfiles($after: String) {
  intakeProfiles(after: $after) {
    items {
      id
      name
      rootId
      folderId
      folderName
      rules { action target syntax pattern }
    }
    nextCursor
  }
}`;

export const deleteIntakeProfileMutation = `mutation DeleteIntakeProfile($id: ID!) {
  deleteIntakeProfile(id: $id)
}`;
