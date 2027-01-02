// Lists and single choices read alike: a value and the scope it comes from.
const formatFields = `
  containers { value: values source }
  videoCodecs { value: values source }
  audioCodecs { value: values source }
  audioScope { value source }
  preferredContainer { value source }
  seasonContainer { value source }
  tieContainer { value source }
`;

/** One scope's rules and the ones it falls back to, from one level up. */
export const libraryRulesQuery = `query SettingsLibraryRules($scope: LibraryRulesScopeInput!, $parent: LibraryRulesScopeInput!, $hasParent: Boolean!) {
  rules: libraryRules(scope: $scope) { revision formats { ${formatFields} } }
  inherited: libraryRules(scope: $parent) @include(if: $hasParent) { formats { ${formatFields} } }
}`;

export const setLibraryRulesMutation = `mutation SetSettingsLibraryRules($input: SetLibraryRulesInput!) {
  rules: setLibraryRules(input: $input) { revision formats { ${formatFields} } }
}`;

export const libraryRulesLibrariesQuery = `query LibraryRulesLibraries {
  libraries { id name facet }
}`;

export const libraryRulesDiscardsQuery = `query LibraryRulesDiscards {
  externalLibraryRules { discards { path } }
}`;

export const libraryRulesSourcesQuery = `query LibraryRulesSources($first: Int!) {
  acquisitionSources(first: $first) { nodes { name } hasMore }
}`;
