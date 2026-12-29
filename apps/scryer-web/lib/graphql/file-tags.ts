export const taggedMediaFilesQuery = `query TaggedMediaFiles($filter: TaggedMediaFileFilterInput, $after: String) {
  taggedMediaFiles(filter: $filter, after: $after) {
    nodes {
      fileId
      title { id name slug }
      library { slug }
      facet
      filePath
      resolution
      videoBitrateKbps
      videoCodec
      tags { definition { id code name color symbol readOnly } }
      episodePreview { episodes { id seasonNumber episodeNumber label } hasMore }
    }
    pageInfo { endCursor hasNextPage }
  }
}`;

export const fileTagDefinitionsQuery = `query FileTagOptions($after: String, $limit: Int!) {
  fileTagDefinitions(after: $after, limit: $limit) { id code name }
}`;
