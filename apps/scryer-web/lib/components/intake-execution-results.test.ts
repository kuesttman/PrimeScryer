import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { createElement, type Context } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

import type { Translate } from "@/components/root/types";
import ptBR from "../i18n/locales/pt_BR.ts";
import { interpolate } from "../i18n/types.ts";
import type { ExecutionItem } from "../utils/intake-execution-review.ts";

test("the review shows a known intake path, the drive root or the legacy leaf", async () => {
  const server = await createServer({
    root: fileURLToPath(new URL("../..", import.meta.url)),
    server: { middlewareMode: true, ws: false },
    appType: "custom",
    logLevel: "silent",
  });
  try {
    const [view, context] = await Promise.all([
      server.ssrLoadModule(
        "/components/views/settings/google-drive/intake-execution-results.tsx",
      ),
      server.ssrLoadModule("/lib/context/translate-context.tsx"),
    ]);
    const Row =
      view.IntakeExecutionReviewFile as typeof import("../../components/views/settings/google-drive/intake-execution-results").IntakeExecutionReviewFile;
    const translate = context.TranslateContext as Context<Translate | null>;
    const item: ExecutionItem = {
      id: "file",
      sourcePath: "Série/Episódio.mkv",
      action: "KEEP",
      destinationPath: null,
      proposedDestination: null,
      folders: [],
      survivorPath: null,
      proposedSurvivor: null,
      reason: null,
    };
    for (const [name, path, folder] of [
      ["Outros", "Downloads/Outros", "Drive de Séries/Downloads/Outros/Série"],
      ["Drive de Séries", "", "Drive de Séries/Série"],
      ["Outros", null, "Drive de Séries/…/Outros/Série"],
    ] as const) {
      const markup = renderToStaticMarkup(
        createElement(
          translate.Provider,
          { value: (key, values) => interpolate(ptBR[key] ?? key, values) },
          createElement(Row, {
            item,
            source: {
              sourceDriveName: "Drive de Séries",
              sourceFolderName: name,
              sourceFolderPath: path,
            },
            rootsById: new Map(),
          }),
        ),
      );
      assert.ok(markup.includes(folder), markup);
    }
  } finally {
    await server.close();
  }
});
