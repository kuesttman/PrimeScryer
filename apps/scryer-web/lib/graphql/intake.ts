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
    folderPath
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
      folderPath
      rules { action target syntax pattern }
    }
    nextCursor
  }
}`;

export const deleteIntakeProfileMutation = `mutation DeleteIntakeProfile($id: ID!) {
  deleteIntakeProfile(id: $id)
}`;

export const intakePlanQuery = `query IntakePlan($batchId: ID!) {
  intakePlan(batchId: $batchId) {
    state version reason
    routes { kind libraryId rootId driveId }
  }
}`;

export const intakePlanCountsQuery = `query IntakePlanCounts($batchId: ID!) {
  intakePlanCounts(batchId: $batchId) { decision count }
}`;

export const intakePlanGroupsQuery = `query IntakePlanGroups($batchId: ID!, $after: String) {
  page: intakePlanGroups(batchId: $batchId, after: $after, first: 50) {
    items: groups { id label titleId version }
    nextCursor
  }
}`;

export const intakePlanItemsQuery = `query IntakePlanItems($batchId: ID!, $groupId: ID!, $after: String) {
  page: intakePlanItems(batchId: $batchId, groupId: $groupId, after: $after, first: 50) {
    items {
      id: driveFileId
      sourceName sourcePath decision reason
      pair { mediaFileId path }
      destination { driveFolderId relativePath name }
    }
    nextCursor
  }
}`;

export const startIntakeIdentificationMutation = `mutation StartIntakeIdentification($input: StartIntakeIdentificationInput!) {
  startIntakeIdentification(input: $input)
}`;

export const resumeIntakeIdentificationMutation = `mutation ResumeIntakeIdentification($batchId: ID!, $expectedPlanVersion: Long!) {
  resumeIntakeIdentification(batchId: $batchId, expectedPlanVersion: $expectedPlanVersion)
}`;

export const resolveIntakeGroupMutation = `mutation ResolveIntakeGroup($input: ResolveIntakeGroupInput!) {
  resolveIntakeGroup(input: $input)
}`;

export const intakeDestinationLibrariesQuery = `query IntakeDestinationLibraries {
  libraries(permission: MANAGE_LIBRARY) { id name facet roots { id path } }
}`;

export const intakeCorrectionTitlesQuery = `query IntakeCorrectionTitles(
  $facet: MediaFacetValue!, $libraryId: ID!, $rootId: ID!, $query: String!
) {
  titles(facet: $facet, libraryIds: [$libraryId], filter: { rootFolderIds: [$rootId] }, query: $query, limit: 25) {
    items { id name year }
  }
}`;

const executionPreviewFields = `
  id selectionVersion state reason expiresAt
  selectionTotals { fileCount folderCount totalBytes }
`;

export const startIntakeExecutionPreviewMutation = `mutation StartIntakeExecutionPreview(
  $batchId: ID!, $expectedInventoryRevision: Long!, $expectedPlanVersion: Long!, $requestId: String!
) {
  preview: startIntakeExecutionPreview(
    batchId: $batchId, expectedInventoryRevision: $expectedInventoryRevision,
    expectedPlanVersion: $expectedPlanVersion, requestId: $requestId
  ) { ${executionPreviewFields} }
}`;

export const intakeExecutionPreviewQuery = `query IntakeExecutionPreview($previewId: ID!) {
  preview: intakeExecutionPreview(id: $previewId) { ${executionPreviewFields} }
}`;

export const intakeExecutionCountsQuery = `query IntakeExecutionCounts($previewId: ID!) {
  counts: intakeExecutionCounts(previewId: $previewId) { action count }
}`;

export const intakeExecutionGroupsQuery = `query IntakeExecutionGroups($previewId: ID!, $after: String) {
  page: intakeExecutionGroups(previewId: $previewId, after: $after, first: 25) {
    items { id label eligible selected }
    nextCursor
  }
}`;

export const intakeExecutionItemsQuery = `query IntakeExecutionItems($previewId: ID!, $groupId: ID!, $after: String) {
  page: intakeExecutionItems(previewId: $previewId, groupId: $groupId, after: $after, first: 25) {
    items {
      id sourcePath action destinationPath survivorPath reason
      proposedDestination { driveFolderId }
      proposedSurvivor { path }
      folders { name id }
    }
    nextCursor
  }
}`;

export const setIntakeExecutionSelectionMutation = `mutation SetIntakeExecutionSelection(
  $previewId: ID!, $expectedSelectionVersion: Long!, $groupIds: [ID!], $allEligible: Boolean, $selected: Boolean!
) {
  preview: setIntakeExecutionSelection(
    previewId: $previewId, expectedSelectionVersion: $expectedSelectionVersion,
    groupIds: $groupIds, allEligible: $allEligible, selected: $selected
  ) { ${executionPreviewFields} }
}`;

const discardPathFields = "path version";
const bindingFields = "libraryRootId path state version matchedSampleCount";
const executionSourceFields =
  "sourceDriveName sourceFolderName sourceFolderPath";
const executionProgressCounts =
  "counts { state count } totalFileCount confirmedFileCount";
const executionRunFields = `
  id originalExecutionId state version effectCount reason createdAt discardPath
  ${executionSourceFields}
  progress { ${executionProgressCounts} totalBytes confirmedBytes }
`;

export const intakeDiscardPathQuery = `query IntakeDiscardPath($driveId: ID!) {
  discard: intakeDiscardPath(driveId: $driveId) { ${discardPathFields} }
}`;

export const setIntakeDiscardPathMutation = `mutation SetIntakeDiscardPath(
  $driveId: ID!, $path: String!, $expectedVersion: Long!
) {
  discard: setIntakeDiscardPath(driveId: $driveId, path: $path, expectedVersion: $expectedVersion) {
    ${discardPathFields}
  }
}`;

export const intakeLibraryDriveBindingsQuery = `query IntakeLibraryDriveBindings($driveId: ID!, $after: String) {
  page: intakeLibraryDriveBindings(driveId: $driveId, after: $after, first: 25) {
    items { ${bindingFields} }
    nextCursor
  }
}`;

export const intakeLibraryDriveBindingSummaryQuery = `query IntakeLibraryDriveBindingSummary($driveId: ID!) {
  page: intakeLibraryDriveBindings(driveId: $driveId) {
    summary { total ready pending }
  }
}`;

export const setIntakeLibraryDriveBindingMutation = `mutation SetIntakeLibraryDriveBinding(
  $driveId: ID!, $libraryRootId: ID!, $expectedVersion: Long!, $folderId: ID, $outsideDrive: Boolean!
) {
  binding: setIntakeLibraryDriveBinding(
    driveId: $driveId, libraryRootId: $libraryRootId, expectedVersion: $expectedVersion,
    folderId: $folderId, outsideDrive: $outsideDrive
  ) { ${bindingFields} }
}`;

export const approveIntakeExecutionMutation = `mutation ApproveIntakeExecution(
  $previewId: ID!, $expectedPlanVersion: Long!, $expectedSelectionVersion: Long!, $requestId: String!
) {
  run: approveIntakeExecution(
    previewId: $previewId, expectedPlanVersion: $expectedPlanVersion,
    expectedSelectionVersion: $expectedSelectionVersion, mode: SELECTED, requestId: $requestId
  ) { ${executionRunFields} }
}`;

export const intakeExecutionQuery = `query IntakeExecution($id: ID!) {
  run: intakeExecution(id: $id) { ${executionRunFields} }
}`;

export const intakeExecutionHistoryQuery = `query IntakeExecutionHistory($after: String) {
  page: intakeExecutionHistory(after: $after, first: 25) {
    items { id originalExecutionId state createdAt ${executionSourceFields} progress { ${executionProgressCounts} } }
    nextCursor
  }
}`;

export const intakeExecutionEffectsQuery = `query IntakeExecutionEffects($executionId: ID!, $after: String) {
  page: intakeExecutionEffects(executionId: $executionId, after: $after, first: 25) {
    items {
      sequence groupId state createsFolder destinationPath reason undoneByExecutionId
      before { path }
      after { path }
    }
    nextCursor
  }
}`;

export const startIntakeExecutionMutation = `mutation StartIntakeExecution(
  $executionId: ID!, $expectedVersion: Long!, $requestId: String!
) {
  run: startIntakeExecution(executionId: $executionId, expectedVersion: $expectedVersion, requestId: $requestId) {
    ${executionRunFields}
  }
}`;

export const pauseIntakeExecutionMutation = `mutation PauseIntakeExecution($executionId: ID!, $expectedVersion: Long!) {
  run: pauseIntakeExecution(executionId: $executionId, expectedVersion: $expectedVersion) { ${executionRunFields} }
}`;

export const resumeIntakeExecutionMutation = `mutation ResumeIntakeExecution($executionId: ID!, $expectedVersion: Long!) {
  run: resumeIntakeExecution(executionId: $executionId, expectedVersion: $expectedVersion) { ${executionRunFields} }
}`;

export const cancelIntakeExecutionMutation = `mutation CancelIntakeExecution($executionId: ID!, $expectedVersion: Long!) {
  run: cancelIntakeExecution(executionId: $executionId, expectedVersion: $expectedVersion) { ${executionRunFields} }
}`;

export const closeDivergedIntakeExecutionMutation = `mutation CloseDivergedIntakeExecution($executionId: ID!, $expectedVersion: Long!) {
  run: closeDivergedIntakeExecution(executionId: $executionId, expectedVersion: $expectedVersion) { ${executionRunFields} }
}`;

export const previewIntakeUndoQuery = `query PreviewIntakeUndo($executionId: ID!, $groupId: ID, $after: String) {
  page: previewIntakeUndo(executionId: $executionId, groupId: $groupId, after: $after, first: 25) {
    version fileCount
    items { sequence origin { path } archived { path } reason undoneByExecutionId }
    nextCursor
  }
}`;

export const confirmIntakeUndoMutation = `mutation ConfirmIntakeUndo(
  $executionId: ID!, $groupId: ID, $expectedVersion: Long!, $requestId: String!
) {
  run: confirmIntakeUndo(executionId: $executionId, groupId: $groupId, expectedVersion: $expectedVersion, requestId: $requestId) {
    ${executionRunFields}
  }
}`;
