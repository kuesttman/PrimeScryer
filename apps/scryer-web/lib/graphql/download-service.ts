export const connectionQuery = `query DownloadServiceConnection {
  downloadServiceConnection { name baseUrl enabled hasKey checkedAt resultCode }
}`;
export const healthQuery = `query DownloadServiceHealth {
  downloadServiceHealth {
    state checkedAt
    checks {
      service { state code batch quietSeconds failedTitles }
      session { state code }
      drive { state code failedTitles lastUploadAt }
      disk { state code freeBytes limitBytes }
      inventory { state code files }
    }
  }
}`;
export const scansQuery = `query DownloadServiceScans {
  downloadServiceScans {
    full { state done total totalIsEstimate unit startedAt finishedAt nextAt lastProgressAt }
    daily { state done total totalIsEstimate unit startedAt finishedAt nextAt titles { status count } }
    reopen { state done total totalIsEstimate unit startedAt finishedAt nextAt }
  }
}`;
export const downloadsQuery = `query DownloadServiceDownloads($after: String) {
  downloadServiceDownloads(after: $after, limit: 100) {
    inProgress { path stage bytesDone bytesTotal bytesPerSecond }
    queue { total next items { source status since } }
  }
}`;
export const logsQuery = `query DownloadServiceLogs($after: String, $level: String!, $limit: Int!) {
  downloadServiceLogs(after: $after, level: $level, limit: $limit) {
    items { at level source message }
    next
  }
}`;
export const createMutation = `mutation CreateDownloadService($input: DownloadServiceInput!) {
  createDownloadService(input: $input)
}`;
export const updateMutation = `mutation UpdateDownloadService($input: DownloadServiceInput!) {
  updateDownloadService(input: $input)
}`;
export const testMutation = `mutation TestDownloadService { testDownloadService }`;
export const removeMutation = `mutation RemoveDownloadService { removeDownloadService }`;
