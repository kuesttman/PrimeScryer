export const episodeMergePreviewQuery = `
  query EpisodeMergePreview($input: EpisodeMergePreviewInput!) {
    episodeMergePreview(input: $input) {
      fingerprint
      totalPairs
      pairsToMerge
      pairsRefused
      refusals { reason pairs }
      totalFileChanges
      totalRenumbered
      totalEmptiedSeasons
      pairs {
        fromEpisodeId
        intoEpisodeId
        fromSeason
        fromEpisode
        intoSeason
        intoEpisode
        refusal
      }
      fileChanges {
        fileId
        filePath
        fromEpisodeId
        intoEpisodeId
        roleBefore
        roleAfter
      }
      renumbered {
        episodeId
        fromSeason
        fromEpisode
        toSeason
        toEpisode
      }
      emptiedSeasons { collectionId seasonNumber }
    }
  }
`;

export const applyEpisodeMergeMutation = `
  mutation ApplyEpisodeMerge($input: ApplyEpisodeMergeInput!) {
    applyEpisodeMerge(input: $input) { pairsMerged }
  }
`;

export const episodeMergesQuery = `
  query EpisodeMerges($titleId: ID!, $limit: Int!, $offset: Int!) {
    episodeMerges(titleId: $titleId, limit: $limit, offset: $offset) {
      id
      runId
      fromEpisodeId
      intoEpisodeId
      fromNumbering { seasonNumber episodeNumber absoluteNumber }
      intoNumbering { seasonNumber episodeNumber absoluteNumber }
      origin
      createdAt
      undoneAt
    }
  }
`;

export const undoEpisodeMergeMutation = `
  mutation UndoEpisodeMerge($input: UndoEpisodeMergeInput!) {
    undoEpisodeMerge(input: $input) { pairsUndone }
  }
`;
