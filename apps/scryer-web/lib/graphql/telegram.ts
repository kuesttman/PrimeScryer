export const statusQuery = `
  query TelegramStatus($canManageSystemSettings: Boolean!) {
    telegramConnection {
      connected revocationPending lastError
      configured @include(if: $canManageSystemSettings)
      publicName @include(if: $canManageSystemSettings)
    }
    telegramLogin @include(if: $canManageSystemSettings) { phase qrUrl qrExpiresAt expiresAt }
    telegramDiscovery { running processed waitUntil error }
    telegramDepartures @include(if: $canManageSystemSettings) {
      running startedAt channels { id name status code waitSeconds }
    }
  }
`;

export const countsQuery = `
  query TelegramCounts($kind: String, $search: String) {
    telegramChannelCounts(kind: $kind, search: $search) {
      total suggested maybe none enabled absent archived
    }
  }
`;

export const channelsQuery = `
  query TelegramChannels($level: String!, $kind: String, $enabled: Boolean, $archived: Boolean, $search: String, $limit: Int!, $offset: Int!) {
    telegramChannels(level: $level, kind: $kind, enabled: $enabled, archived: $archived, search: $search, limit: $limit, offset: $offset) {
      id name username kind archived restricted inexact level present enabled libraryId
      reasons { code count total }
      missing history { filesRead reading exhausted pendingHigh lastReadAt stopReason }
    }
  }
`;

export const librariesQuery = `
  query TelegramLibraries { libraries { id name facet } }
`;

export const credentialsMutation = `
  mutation TelegramCredentials($apiId: Int!, $apiHash: String!) {
    setTelegramCredentials(apiId: $apiId, apiHash: $apiHash)
  }
`;
export const loginMutation = `
  mutation TelegramLogin($phone: String) { startTelegramLogin(phone: $phone) }
`;
export const codeMutation = `
  mutation TelegramCode($code: String!) { submitTelegramCode(code: $code) }
`;
export const passwordMutation = `
  mutation TelegramPassword($password: String!) { submitTelegramPassword(password: $password) }
`;
export const cancelMutation = `mutation TelegramCancel { cancelTelegramLogin }`;
export const logoutMutation = `mutation TelegramLogout($forget: Boolean! = false) { logoutTelegram(forget: $forget) }`;
export const refreshMutation = `mutation TelegramRefresh { startTelegramDiscovery }`;
export const stopMutation = `mutation TelegramStop { cancelTelegramDiscovery }`;
export const enableMutation = `
  mutation TelegramEnable($id: ID!, $enabled: Boolean!) {
    setTelegramChannelEnabled(id: $id, enabled: $enabled)
  }
`;
export const leaveMutation = `
  mutation TelegramLeave($channels: [TelegramLeaveInput!]!, $confirmed: Boolean!) {
    leaveTelegramChannels(channels: $channels, confirmed: $confirmed)
  }
`;
export const stopLeavingMutation = `mutation TelegramStopLeaving { cancelTelegramDepartures }`;
export const suggestionsMutation = `
  mutation TelegramSuggestions($ids: [ID!]!) {
    enableSuggestedTelegramChannels(ids: $ids)
  }
`;
export const libraryMutation = `
  mutation TelegramLibrary($id: ID!, $libraryId: ID) {
    setTelegramChannelLibrary(id: $id, libraryId: $libraryId)
  }
`;

export const historyMutation = `
  mutation TelegramRead($channelId: ID!) { startTelegramHistory(channelId: $channelId) }
`;

export const channelOptionsQuery = `
  query TelegramChannelOptions($search: String, $limit: Int!, $offset: Int!) {
    telegramChannels(search: $search, limit: $limit, offset: $offset) { id name }
  }
`;

export const filesQuery = `
  query TelegramFiles($channelId: ID, $kind: String, $situation: String, $search: String, $limit: Int!, $offset: Int!) {
    telegramFiles(channelId: $channelId, kind: $kind, situation: $situation, search: $search, limit: $limit, offset: $offset) {
      channelId channelName messageId name title matchedTitle year season episode
      kind totalSize parts resolution situation identificationSource
    }
  }
`;

export const fileCountsQuery = `
  query TelegramFileCounts($channelId: ID, $kind: String, $search: String) {
    telegramFileCounts(channelId: $channelId, kind: $kind, search: $search) {
      missing better owned unknown ambiguous incomplete deleted
    }
  }
`;
