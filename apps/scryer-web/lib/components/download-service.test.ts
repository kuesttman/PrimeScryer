import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { formatUiDateTime } from "../utils/date-format.ts";
import { createElement, type Context, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

import type { Translate } from "@/components/root/types";
import ptBR from "../i18n/locales/pt_BR.ts";

test("service panels respect permissions and distinguish an unknown total from zero", async (t) => {
  const server = await createServer({
    root: fileURLToPath(new URL("../..", import.meta.url)),
    envFile: false,
    server: { middlewareMode: true, ws: false },
    appType: "custom",
    logLevel: "silent",
  });
  try {
    const view = (await server.ssrLoadModule(
      "/components/views/settings/download-service.tsx",
    )) as typeof import("../../components/views/settings/download-service");
    const context = await server.ssrLoadModule(
      "/lib/context/translate-context.tsx",
    );
    const translate = context.TranslateContext as Context<Translate | null>;
    const { UiSettingsContext } = (await server.ssrLoadModule(
      "/lib/context/ui-settings-react-context.ts",
    )) as { UiSettingsContext: Context<unknown> };
    const render = (element: ReactElement, dateTimeFormat = "LOCALE") =>
      renderToStaticMarkup(
        createElement(
          translate.Provider,
          { value: (key) => ptBR[key] ?? key },
          createElement(
            UiSettingsContext.Provider,
            { value: { uiSettings: { dateTimeFormat } } },
            element,
          ),
        ),
      );
    const connection = {
      name: "Fixture",
      baseUrl: "http://service.example",
      enabled: true,
      hasKey: true,
      checkedAt: null,
      resultCode: null,
    };
    for (const canEdit of [true, false]) {
      const html = render(
        createElement(view.ConnectionPanel, {
          connection,
          canEdit,
          busy: false,
          onAction: () => {},
        }),
      );
      const missing = render(
        createElement(view.ConnectionPanel, {
          connection: null,
          canEdit,
          busy: false,
          onAction: () => {},
        }),
      );
      assert.ok(missing.includes(ptBR["downloadService.configure"]));
      assert.ok(!missing.includes(ptBR["downloadService.empty"]));
      assert.equal(html.includes('type="password"'), canEdit);
      assert.equal(html.includes(ptBR["label.testConnection"]), canEdit);
      assert.ok(html.includes(ptBR["downloadService.http"]));
    }
    const html = render(
      createElement(view.DownloadPanels, {
        data: {
          inProgress: [
            {
              path: "fixture",
              stage: "future",
              bytesDone: 0,
              bytesTotal: null,
              bytesPerSecond: null,
            },
          ],
          queue: { total: 0, items: [], next: null },
        },
        paged: false,
        go: () => {},
      }),
    );
    assert.ok(html.includes("0 B / " + ptBR["downloadService.unknown"]));
    assert.ok(html.includes("future"));
    assert.ok(!html.includes('role="progressbar"'));
    assert.ok(!html.includes(ptBR["pendingImports.next"]));
    const run = {
      state: "never",
      done: null,
      total: null,
      totalIsEstimate: false,
      unit: "folders",
      startedAt: null,
      finishedAt: null,
      nextAt: null,
    };
    const scans = render(
      createElement(view.ScanPanel, {
        scans: {
          full: { ...run, lastProgressAt: null },
          daily: { ...run, titles: [] },
          reopen: run,
        },
      }),
    );
    assert.ok(
      scans.includes(
        ptBR["jobs.column.nextRun"] + " · " + ptBR["downloadService.unknown"],
      ),
    );
    const logs = render(
      createElement(view.LogPanel, {
        logs: {
          items: [
            {
              at: "2026-01-01T00:00:00Z",
              source: "batch",
              level: "warning",
              message: "<strong>fixture</strong>",
            },
          ],
          next: "a",
        },
      }),
    );
    assert.ok(logs.includes("&lt;strong&gt;fixture&lt;/strong&gt;"));
    await t.test(
      "only retryable errors offer retry and queue navigation",
      () => {
        const error = (code: string) =>
          render(
            createElement(view.ServiceError, {
              error: code,
              paged: true,
              retry: () => {},
              go: () => {},
            }),
          );
        const denied = error("AUTHORIZATION_ACTION_PERMISSION_DENIED");
        assert.ok(denied.includes(ptBR["status.permissionDenied"]));
        assert.ok(!denied.includes(ptBR["label.retry"]));
        assert.ok(!denied.includes(ptBR["label.refresh"]));
        assert.ok(
          error("DOWNLOAD_SERVICE_TIMEOUT").includes(ptBR["label.retry"]),
        );
      },
    );

    await t.test(
      "the busy queue still shows the current page and keeps a focus target",
      () => {
        const queue = render(
          createElement(view.DownloadPanels, {
            data: {
              inProgress: [],
              queue: {
                total: 3,
                items: [
                  { source: "previous row", status: "waiting", since: null },
                ],
                next: "two",
              },
            },
            paged: false,
            busy: true,
            go: () => {},
          }),
        );
        assert.ok(queue.includes("previous row"));
        assert.match(queue, /aria-busy="true"/);
        assert.match(queue, /tabindex="-1"/i);
        assert.match(queue, /aria-disabled="true"/);
      },
    );

    const original = Object.getOwnPropertyDescriptor(globalThis, "document");
    const doc = { documentElement: { lang: "por" } };
    Object.defineProperty(globalThis, "document", {
      value: doc,
      configurable: true,
    });
    t.after(() => {
      if (original) Object.defineProperty(globalThis, "document", original);
      else Reflect.deleteProperty(globalThis, "document");
    });
    const at = "2026-07-23T16:25:00Z";
    await t.test(
      "scan counts and dates use the interface language and the ISO preference",
      () => {
        const scan = createElement(view.ScanPanel, {
          scans: {
            full: {
              ...run,
              done: 12345,
              total: 23456,
              startedAt: at,
              lastProgressAt: null,
            },
            daily: { ...run, titles: [] },
            reopen: run,
          },
        });
        const localized = render(scan);
        assert.ok(localized.includes("12.345 / 23.456"));
        assert.ok(localized.includes(formatUiDateTime(at, "LOCALE")));
        assert.ok(
          render(scan, "ISO24H").includes(formatUiDateTime(at, "ISO24H")),
        );
      },
    );
    await t.test(
      "health renders localized units for quiet time and numeric totals",
      () => {
        const check = { state: "ok", code: "SERVICE_OK" };
        const health = createElement(view.HealthPanel, {
          health: {
            checkedAt: at,
            state: "ok",
            checks: {
              service: {
                ...check,
                batch: "running",
                failedTitles: 12345,
                quietSeconds: 5400,
              },
              session: check,
              drive: { ...check, failedTitles: 0, lastUploadAt: null },
              disk: { ...check, freeBytes: 1536, limitBytes: 0 },
              inventory: { ...check, files: 23456 },
            },
          },
        });
        for (const lang of ["por", "jpn"]) {
          doc.documentElement.lang = lang;
          const text = render(health);
          const unit = (n: number, unit: string) =>
            new Intl.NumberFormat(lang, { style: "unit", unit }).format(n);
          assert.ok(text.includes(unit(1, "hour")));
          assert.ok(text.includes(unit(30, "minute")));
          assert.ok(text.includes((12345).toLocaleString(lang)));
          assert.ok(text.includes((23456).toLocaleString(lang)));
          assert.ok(text.includes((1.5).toLocaleString(lang) + " KiB"));
        }
      },
    );
  } finally {
    await server.close();
  }
});
