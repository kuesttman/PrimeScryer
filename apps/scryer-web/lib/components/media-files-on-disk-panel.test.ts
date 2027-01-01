import { Client, Provider } from "urql";
import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { createElement, type Context } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

import type { Translate } from "@/components/root/types";
import pt from "../i18n/locales/pt_BR.ts";
import { interpolate } from "../i18n/types.ts";

test("file actions follow the displayed role, operator choice and management permission", async () => {
  const server = await createServer({
    root: fileURLToPath(new URL("../..", import.meta.url)),
    server: { middlewareMode: true, ws: false },
    appType: "custom",
    logLevel: "silent",
  });
  try {
    const [panel, context, settings, status] = await Promise.all([
      server.ssrLoadModule("/components/common/media-files-on-disk-panel.tsx"),
      server.ssrLoadModule("/lib/context/translate-context.tsx"),
      server.ssrLoadModule("/lib/context/ui-settings-react-context.ts"),
      server.ssrLoadModule("/lib/context/global-status-context.tsx"),
    ]);
    const Panel =
      panel.MediaFilesOnDiskPanel as typeof import("../../components/common/media-files-on-disk-panel").MediaFilesOnDiskPanel;
    const globalStatus = status.GlobalStatusContext as Context<unknown>;
    const client = new Client({ url: "/graphql", exchanges: [] });
    const ui = settings.UiSettingsContext as Context<unknown>;
    const translate = context.TranslateContext as Context<Translate | null>;
    const render = (
      role: string,
      manualPrimary: boolean,
      manage = true,
      busy = false,
    ) => {
      const props = {
        libraryId: "library",
        emptyMessage: "",
        showPrimaryRoleBadge: true,
        onChangePrimaryFile: manage
          ? () => assert.fail("render must not mutate")
          : undefined,
        primaryFileUpdatingId: busy ? "another-file" : null,
        mediaFiles: [
          {
            id: "file",
            role,
            manualPrimary,
            filePath: "file.mkv",
            sizeBytes: 1,
            scanStatus: "unknown",
            videoCodec: null,
            videoWidth: null,
            videoHeight: null,
            videoBitrateKbps: null,
            videoBitDepth: null,
            videoHdrFormat: null,
            videoFrameRate: null,
            videoProfile: null,
            audioCodec: null,
            audioChannels: null,
            audioBitrateKbps: null,
            hasMultiaudio: false,
            durationSeconds: null,
            numChapters: null,
            containerFormat: null,
            audioLanguages: [],
            audioStreams: [],
            subtitleLanguages: [],
            subtitleCodecs: [],
            subtitleStreams: [],
          },
        ],
      };
      return renderToStaticMarkup(
        createElement(
          translate.Provider,
          { value: (key, values) => interpolate(pt[key] ?? key, values) },
          createElement(
            ui.Provider,
            { value: { uiSettings: { dateTimeFormat: "LOCALE" } } },
            createElement(
              Provider,
              { value: client },
              createElement(
                globalStatus.Provider,
                { value: () => {} },
                createElement(Panel, props),
              ),
            ),
          ),
        ),
      );
    };
    const chosen = render("primary", true);
    assert.match(chosen, /Principal \(manual\)/);
    assert.match(chosen, /aria-label="Voltar ao automático"/);
    assert.doesNotMatch(chosen, /aria-label="Tornar principal"/);
    const automatic = render("primary", false);
    assert.match(automatic, />Principal</);
    assert.doesNotMatch(automatic, /Voltar ao automático|Tornar principal/);
    assert.match(render("additional", false), /aria-label="Tornar principal"/);
    assert.match(
      render("additional", false, true, true),
      /<button(?=[^>]*aria-label="Tornar principal")(?=[^>]*disabled)/,
    );
    const readonly = render("primary", true, false);
    assert.match(readonly, /Principal \(manual\)/);
    assert.doesNotMatch(
      readonly + render("additional", false, false),
      /Voltar ao automático|Tornar principal/,
    );
  } finally {
    await server.close();
  }
});
