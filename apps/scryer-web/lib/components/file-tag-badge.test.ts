import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { createElement, type ComponentType, type Context } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

import type { Translate } from "@/components/root/types";
import en from "../i18n/locales/en.ts";
import type { FileTagAssignment } from "../types/file-tags.ts";

test("file tag chips group assignments, preserve custom names and announce read-only tags", async () => {
  const server = await createServer({
    root: fileURLToPath(new URL("../..", import.meta.url)),
    server: { middlewareMode: true, ws: false },
    appType: "custom",
    logLevel: "silent",
  });

  try {
    const [badges, translation] = await Promise.all([
      server.ssrLoadModule("/components/common/file-tag-badge.tsx"),
      server.ssrLoadModule("/lib/context/translate-context.tsx"),
    ]);
    const FileTagBadges = badges.FileTagBadges as ComponentType<{
      tags?: readonly FileTagAssignment[] | null;
    }>;
    const TranslateContext =
      translation.TranslateContext as Context<Translate | null>;
    const render = (tags?: FileTagAssignment[]) =>
      renderToStaticMarkup(
        createElement(
          TranslateContext.Provider,
          { value: (key) => en[key as keyof typeof en] ?? key },
          createElement(FileTagBadges, { tags }),
        ),
      );
    const quality: FileTagAssignment = {
      origin: "MANUAL",
      definition: {
        id: "system:low_quality",
        code: "LOW_QUALITY",
        name: null,
        color: "red",
        symbol: "quality",
        readOnly: false,
      },
    };
    const segments: FileTagAssignment = {
      origin: "COMPUTED",
      definition: {
        id: "system:episode_segments",
        code: "EPISODE_SEGMENTS",
        name: null,
        color: "purple",
        symbol: "tag",
        readOnly: true,
      },
    };
    const custom: FileTagAssignment = {
      origin: "MANUAL",
      definition: {
        id: "custom",
        code: "CHECK_ME",
        name: "Check this file later",
        color: "constructor",
        symbol: "constructor",
        readOnly: false,
      },
    };
    const html = render([
      quality,
      { ...quality, origin: "RULE" },
      segments,
      custom,
    ]);
    assert.equal(render(), "");
    assert.equal(render([]), "");
    assert.equal(html.match(/data-slot="badge"/g)?.length, 3);
    assert.equal(html.match(/>Low quality</g)?.length, 1);
    assert.match(
      html,
      /title="Episode segments are confirmed for this file\. \(Read only\)"/,
    );
    assert.match(html, /lucide-lock/);
    assert.match(html, /class="sr-only"> \(Read only\)/);
    assert.match(html, /title="Check this file later"/);
    assert.match(html, />Check this file…</);
    assert.match(html, /lucide-tag/);
  } finally {
    await server.close();
  }
});
