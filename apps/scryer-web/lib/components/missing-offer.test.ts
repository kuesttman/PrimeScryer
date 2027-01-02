import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import type React from "react";
import { createElement, type ComponentType } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";
import type {
  MissingOffer,
  MissingOfferIndex,
} from "../../components/common/missing-offer.tsx";

const WEB_ROOT = fileURLToPath(new URL("../..", import.meta.url));

const offer: MissingOffer = {
  sourceName: "Fonte A",
  doubt: null,
  state: "NONE",
  height: 1080,
  bitrateKbps: 8000,
  videoCodec: "h264",
  container: "mkv",
  language: "DUAL",
  sizeBytes: 1024 ** 3,
  fileName: "sample.mkv",
};

test("a missing item shows its best source, what is uncertain and what is queued", async () => {
  const server = await createServer({
    root: WEB_ROOT,
    server: { middlewareMode: true },
    appType: "custom",
    logLevel: "silent",
  });
  try {
    const [module, translateModule, settingsModule] = await Promise.all([
      server.ssrLoadModule("/components/common/missing-offer.tsx"),
      server.ssrLoadModule("/lib/context/translate-context.tsx"),
      server.ssrLoadModule("/lib/context/ui-settings-react-context.ts"),
    ]);
    const Translate =
      translateModule.TranslateContext as React.Context<unknown>;
    const Settings = settingsModule.UiSettingsContext as React.Context<unknown>;
    const render = <P extends object>(
      component: ComponentType<P>,
      props: P,
    ): string =>
      renderToStaticMarkup(
        createElement(
          Settings.Provider,
          { value: { uiSettings: { dateTimeFormat: "ISO24H" } } },
          createElement(
            Translate.Provider,
            {
              value: (key: string, values?: Record<string, unknown>) =>
                values ? `${key} ${Object.values(values).join(" ")}` : key,
            },
            createElement(component, props),
          ),
        ),
      );
    const line = (value: MissingOffer | null) =>
      render(
        module.MissingOfferLine as ComponentType<{
          offer: MissingOffer | null;
        }>,
        { offer: value },
      );
    const index = (value: MissingOfferIndex | null) =>
      render(
        module.MissingOfferIndexLine as ComponentType<{
          index: MissingOfferIndex | null;
        }>,
        { index: value },
      );

    const certain = line(offer);
    for (const text of [
      "missingOffer.certain",
      "Fonte A",
      "1080p · missingOffer.dual · H264 · MKV",
      "sample.mkv",
    ]) {
      assert.ok(certain.includes(text), text);
    }
    assert.doesNotMatch(certain, /missingOffer\.(check|queued|delivered)/);

    const doubtful = line({
      ...offer,
      doubt: "NUMBERING",
      state: "QUEUED",
      height: null,
      bitrateKbps: null,
      videoCodec: null,
      container: null,
      language: null,
      sizeBytes: null,
    });
    assert.match(doubtful, /missingOffer\.check/);
    assert.match(doubtful, /missingOffer\.queued/);
    assert.match(doubtful, /missingOffer\.numbering · sample\.mkv/);
    assert.doesNotMatch(doubtful, /missingOffer\.certain|null|NaN/);
    assert.match(line({ ...offer, state: "DELIVERED" }), /\.delivered/);
    assert.match(line(null), /missingOffer\.noSource/);

    assert.match(index(null), /missingOffer\.never/);
    const hoursAgo = (hours: number) =>
      new Date(Date.now() - hours * 60 * 60 * 1000).toISOString();
    const fresh = index({ builtAt: hoursAgo(1), offers: 7, unmatched: 0 });
    assert.match(fresh, /missingOffer\.index .* 7/);
    assert.doesNotMatch(fresh, /missingOffer\.(stale|unmatched)/);
    const old = index({ builtAt: hoursAgo(49), offers: 7, unmatched: 2 });
    assert.match(old, /missingOffer\.unmatched 2/);
    assert.match(old, /missingOffer\.stale/);
  } finally {
    await server.close();
  }
});
