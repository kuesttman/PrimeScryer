import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { createElement, type Context } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

import type { Translate } from "@/components/root/types";
import ptBR from "../i18n/locales/pt_BR.ts";
import { interpolate } from "../i18n/types.ts";
import type { IntakePlanFile } from "../utils/intake-identification.ts";

test("the decision row shows the file it was compared with and reads out a missing destination", async () => {
  const server = await createServer({
    root: fileURLToPath(new URL("../..", import.meta.url)),
    server: { middlewareMode: true, ws: false },
    appType: "custom",
    logLevel: "silent",
  });
  try {
    const [view, context] = await Promise.all([
      server.ssrLoadModule(
        "/components/views/settings/google-drive/intake-plan-results.tsx",
      ),
      server.ssrLoadModule("/lib/context/translate-context.tsx"),
    ]);
    const Row =
      view.IntakePlanFileRow as typeof import("../../components/views/settings/google-drive/intake-plan-results").IntakePlanFileRow;
    const translate = context.TranslateContext as Context<Translate | null>;
    function render(file: IntakePlanFile) {
      return renderToStaticMarkup(
        createElement(
          translate.Provider,
          { value: (key, values) => interpolate(ptBR[key] ?? key, values) },
          createElement(Row, { file, sourceFolder: "Inbox" }),
        ),
      );
    }
    const file: IntakePlanFile = {
      id: "incoming",
      sourceName: "Incoming.mkv",
      sourcePath: "Incoming.mkv",
      destination: null,
      decision: "IDENTICAL",
      reason: "INTAKE_PLAN_EQUAL_BYTES",
      pair: { mediaFileId: "file-1", path: "/library/Example/Existing.mkv" },
    };
    const html = render(file);
    assert.match(
      html,
      /mesma soma MD5.*Comparado com.*Existing\.mkv.*\/library\/Example/,
    );
    assert.match(html, /class="sr-only">Sem destino</);
    assert.doesNotMatch(
      render({ ...file, decision: "KEEP" }),
      /Comparado com|Existing\.mkv/,
    );
  } finally {
    await server.close();
  }
});
