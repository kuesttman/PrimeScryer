import assert from "node:assert/strict";
import { mkdtemp, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const WEB_ROOT = fileURLToPath(new URL("../..", import.meta.url));

// The test files run in parallel, one process each, and many of them create a
// server from the app's config to render a component. A dependency optimizer
// in each of them would clear and rewrite the one cache folder they share
// while the others do the same, and a test would fail with ENOTEMPTY.
test("a server a test creates from the app's config prebundles nothing", async () => {
  const cacheDir = await mkdtemp(join(tmpdir(), "scryer-vite-test-server-"));
  const server = await createServer({
    root: WEB_ROOT,
    cacheDir,
    server: { middlewareMode: true },
    appType: "custom",
    logLevel: "silent",
  });

  let written: string[];
  try {
    for (const [name, environment] of Object.entries(server.environments)) {
      assert.equal(
        environment.depsOptimizer,
        undefined,
        `the ${name} environment runs a dependency optimizer`,
      );
    }
  } finally {
    await server.close();
    written = await readdir(cacheDir);
    await rm(cacheDir, { recursive: true, force: true });
  }

  assert.deepEqual(written, []);
});
