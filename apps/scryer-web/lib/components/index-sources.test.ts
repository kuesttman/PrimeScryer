import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { createElement, type Context, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

import type { Translate } from "@/components/root/types";
import type { IndexSource } from "../graphql/index-sources.ts";
import en from "../i18n/locales/en.ts";

test("index sites show the last read and hide the actions from readers", async () => {
  const server = await createServer({
    root: fileURLToPath(new URL("../..", import.meta.url)),
    envFile: false,
    server: { middlewareMode: true, ws: false },
    appType: "custom",
    logLevel: "silent",
  });
  try {
    const view = (await server.ssrLoadModule(
      "/components/views/settings/index-sources.tsx",
    )) as typeof import("../../components/views/settings/index-sources");
    const { TranslateContext } = (await server.ssrLoadModule(
      "/lib/context/translate-context.tsx",
    )) as { TranslateContext: Context<Translate | null> };
    const { UiSettingsContext } = (await server.ssrLoadModule(
      "/lib/context/ui-settings-react-context.ts",
    )) as { UiSettingsContext: Context<unknown> };
    const render = (element: ReactElement) =>
      renderToStaticMarkup(
        createElement(
          TranslateContext.Provider,
          {
            value: (key, values) =>
              (en[key] ?? key).replace(/\{\{(\w+)\}\}/g, (_, name) =>
                String(values?.[name]),
              ),
          },
          createElement(
            UiSettingsContext.Provider,
            { value: { uiSettings: { dateTimeFormat: "LOCALE" } } },
            element,
          ),
        ),
      );
    const site: IndexSource = {
      id: "1",
      name: "Fixture",
      baseUrl: "https://index.example/0:/",
      hasPassword: true,
      checkedAt: "2026-01-02T03:04:05Z",
      resultCode: "INDEX_SOURCE_READ",
      itemCount: 0,
    };
    const list = (source: IndexSource, canEdit: boolean) =>
      render(
        createElement(view.IndexSourceList, {
          sources: [source],
          canEdit,
          busy: false,
          testing: new Set<string>(),
          onTest: () => {},
          onEdit: () => {},
          onRemove: () => {},
        }),
      );
    const read = list(site, true);
    assert.ok(read.includes(en["indexSources.result.read"]));
    assert.ok(read.includes(en["indexSources.hasPassword"]));
    assert.ok(read.includes('dateTime="2026-01-02T03:04:05Z"'));
    // An empty folder was read: zero is a result, not a missing one.
    assert.ok(read.includes("Items on the first page: 0"));
    assert.ok(read.includes("<button"));
    assert.ok(!list(site, false).includes("<button"));

    const unread = { ...site, checkedAt: null, resultCode: null };
    assert.ok(list(unread, true).includes(en["acquisitionSources.untested"]));
    const later = list({ ...site, resultCode: "INDEX_SOURCE_LATER" }, true);
    assert.ok(later.includes("INDEX_SOURCE_LATER"));

    const form = (source: IndexSource | null) =>
      render(
        createElement(view.IndexSourceForm, {
          source,
          busy: false,
          error: null,
          onCancel: () => {},
          onSave: () => {},
        }),
      );
    assert.ok(form(site).includes(en["indexSources.removePassword"]));
    assert.ok(!form(null).includes(en["indexSources.removePassword"]));
    assert.ok(!form(site).includes(en["indexSources.http"]));
    const plain = form({ ...site, baseUrl: "http://index.example/" });
    assert.ok(plain.includes(en["indexSources.http"]));
  } finally {
    await server.close();
  }
});
