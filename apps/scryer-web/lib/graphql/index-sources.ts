export type IndexSource = {
  id: string;
  name: string;
  baseUrl: string;
  hasPassword: boolean;
  checkedAt: string | null;
  resultCode: string | null;
  itemCount: number | null;
};

export type IndexSourceInput = {
  name: string;
  baseUrl: string;
  password?: string;
  removePassword?: boolean;
};

const fields = `id name baseUrl hasPassword checkedAt resultCode itemCount`;

export const indexSourcesQuery = `query IndexSources {
  indexSources { ${fields} }
}`;
export const createIndexSourceMutation = `mutation CreateIndexSource($input: IndexSourceInput!) {
  saved: createIndexSource(input: $input) { ${fields} }
}`;
export const updateIndexSourceMutation = `mutation UpdateIndexSource($id: ID!, $input: IndexSourceInput!) {
  saved: updateIndexSource(id: $id, input: $input) { ${fields} }
}`;
export const removeIndexSourceMutation = `mutation RemoveIndexSource($id: ID!) {
  removeIndexSource(id: $id)
}`;
export const testIndexSourceMutation = `mutation TestIndexSource($id: ID!) {
  saved: testIndexSource(id: $id) { ${fields} }
}`;
