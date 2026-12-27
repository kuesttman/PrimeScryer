import assert from "node:assert/strict";
import test from "node:test";

import * as naming from "./title-naming.ts";

const following = { name: "Lantern Harbour", namingName: null };
const fixed = { ...following, namingName: "Lantern Harbor" };
const title = { id: "title-1", facet: "MOVIE", ...fixed };

test("the notice requires a known naming choice that differs from the source", () => {
  assert.equal(naming.shouldShowTitleNamingNotice(following), false);
  assert.equal(naming.shouldShowTitleNamingNotice(fixed), true);
  assert.equal(
    naming.shouldShowTitleNamingNotice({ ...fixed, namingName: fixed.name }),
    false,
  );
});

test("keeping a fixed name dismisses the notice for that pair of names only", () => {
  assert.equal(naming.shouldShowTitleNamingNotice(fixed, fixed), false);
  assert.equal(
    naming.shouldShowTitleNamingNotice(
      { ...fixed, name: "Lantern Bay" },
      fixed,
    ),
    true,
  );
});

test("keeping an already fixed name leaves the saved choice in place", () => {
  assert.equal(naming.titleNamingRequest(title, { kind: "keep" }), null);
});

test("keeping a name without a choice asks the server to use the recorded folder", () => {
  assert.deepEqual(
    naming.titleNamingRequest({ ...title, ...following }, { kind: "keep" }),
    { kind: "folder", variables: { titleIds: [title.id], facet: "MOVIE" } },
  );
});

test("adopting the source's new name pins that spelling", () => {
  assert.deepEqual(naming.titleNamingRequest(title, { kind: "adopt" }), {
    kind: "set",
    variables: { titleId: title.id, facet: "MOVIE", name: following.name },
  });
});

test("following the source again clears the pinned name", () => {
  assert.deepEqual(naming.titleNamingRequest(title, { kind: "follow" }), {
    kind: "set",
    variables: { titleId: title.id, facet: "MOVIE", name: null },
  });
});

test("saving a typed name sends the original input for server validation", () => {
  const name = "  Lantern Coast  ";
  assert.deepEqual(naming.titleNamingRequest(title, { kind: "save", name }), {
    kind: "set",
    variables: { titleId: title.id, facet: "MOVIE", name },
  });
});
