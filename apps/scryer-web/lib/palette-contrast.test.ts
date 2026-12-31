import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import postcss from "postcss";

import { PALETTES, STYLES } from "./palettes.ts";
import { deriveAccentCssVars, HIGHLIGHT_COLOR_PRESETS } from "./theme.ts";

const read = (path: string) =>
  readFileSync(new URL(path, import.meta.url), "utf8");
const globals = postcss.parse(read("../app/globals.css"));
const palettes = postcss.parse(read("../app/palettes.css"));
// Tailwind resolves bg-primary from the background namespace before color.
const primaryFill =
  globals
    .toString()
    .match(/--background-color-primary: var\(--([\w-]+)\)/)?.[1] ?? "primary";
// A translucent primary hover depends on the surface below the button.
const hoverOpacity = read("../components/ui/button.tsx").match(
  /hover:bg-primary\/(\d+)/,
);

// Collect the theme, the shared palette aliases and the individual overrides.
// Fixed palettes force their mode in effectiveTheme.
function tokens(id: string, dark: boolean, style: string) {
  const glass = style === "GLASS";
  const vars: Record<string, string> = {};
  for (const css of [globals, palettes]) {
    css.walkRules((rule) => {
      const selector = rule.selector.replace(/\s+/g, "");
      const palette = `[data-palette="${id}"]`;
      const classic = id === "CLASSIC" || id === "SCRYER_DEFAULT";
      const shared =
        selector ===
        'html:is([data-style="SQUARE"],[data-style="GLASS"],[data-palette]:not([data-palette="CLASSIC"]):not([data-palette="SCRYER_DEFAULT"]))';
      const root = dark
        ? selector.replace("html.dark", "html")
        : selector.replace("html:not(.dark)", "html");
      const glassRoot = 'html[data-style="GLASS"]';
      const match =
        selector === ":root" ||
        (dark && selector === ".dark") ||
        root === "html" + palette ||
        (classic &&
          root ===
            'html:is([data-palette="CLASSIC"],[data-palette="SCRYER_DEFAULT"])') ||
        (shared && (!classic || style !== "STANDARD")) ||
        (glass &&
          (root === glassRoot ||
            root === glassRoot + palette ||
            (root.startsWith(glassRoot + ":is(") &&
              root.endsWith("])") &&
              root.includes(palette))));
      if (match)
        rule.walkDecls(/^--/, ({ prop, value }) => {
          vars[prop] = value.replace(/\s+/g, " ");
        });
    });
  }
  return vars;
}

type RGB = number[];
function fromHex(hex: string) {
  return [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
}

function mix(a: RGB, b: RGB, fraction: number) {
  return a.map((v, i) => v * fraction + b[i] * (1 - fraction));
}

function contrast(a: RGB, b: RGB) {
  function luminance(rgb: RGB) {
    const [r, g, b] = rgb.map((channel) => {
      const c = channel / 255;
      return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    });
    return r * 0.2126 + g * 0.7152 + b * 0.0722;
  }
  const x = luminance(a),
    y = luminance(b);
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

// Evaluate only the sRGB expressions used by these tokens, compositing
// translucent colours over their actual backing surface before measuring.
function colors(vars: Record<string, string>) {
  function resolve(value: string, base: RGB): RGB {
    if (value === "transparent") return base;
    if (value === "black") return [0, 0, 0];
    if (value === "white") return [255, 255, 255];
    if (/^#[\da-f]{6}$/i.test(value)) return fromHex(value);
    if (value === "hsl(from var(--primary-foreground) 0 0 calc(100 - l))") {
      const fg = resolve(vars["--primary-foreground"], base);
      return Array(3).fill(255 - (Math.max(...fg) + Math.min(...fg)) / 2);
    }
    const ref = value.match(/^var\((--[\w-]+)(?:, (.+))?\)$/);
    if (ref) return resolve(vars[ref[1]] ?? ref[2], base);
    const rgba = value.match(/^rgba\((.+), ([\d.]+)\)$/);
    if (rgba) {
      const rgb = rgba[1].replace(/var\((--[\w-]+)\)/, (_, key) => vars[key]);
      return mix(rgb.split(",").map(Number), base, Number(rgba[2]));
    }
    const blend = value.match(
      /^color-mix\(\s*in srgb, (.+?) ([\d.]+)%, (.+?)\s*\)$/,
    );
    if (blend)
      return mix(
        resolve(blend[1], base),
        resolve(blend[3], base),
        Number(blend[2]) / 100,
      );
    assert.fail(`Unknown colour: ${value}`);
  }
  return (name: string, base: RGB = []) => resolve(vars["--" + name], base);
}

// Sample the ends of the page gradients as well as solid components.
const surfaces = [
  "background",
  "card",
  "scry-card2",
  "scry-page1",
  "scry-page2",
  "scry-page3",
  "scry-inset",
  "scry-soft",
  "scry-chip",
  "scry-hover",
  "scry-surf",
  "scry-surfC",
];

function glassGround(vars: Record<string, string>) {
  const color = colors(vars);
  const wallpaper = vars["--glass-wallpaper"];
  const waves = [...wallpaper.matchAll(/fill='%23([a-f0-9]{6})'/g)];
  const ground = [color("palette-page"), color("palette-surface")];
  if (waves.length) {
    const shade = Number(wallpaper.match(/stop-opacity='(0\.\d+)'/)?.[1]);
    // The last band is the lightest in dark mode. Its curve and control
    // points lie below y=800 in the 1000-unit SVG, under the black gradient.
    const bottom = fromHex("#" + waves.at(-1)![1]);
    ground.push(
      fromHex("#" + waves[0][1]),
      bottom.map((c) => c * (1 - shade * 0.8)),
      bottom.map((c) => c * (1 - shade)),
    );
  } else if (vars["--honeycomb-ground-from"]) {
    ground.push(color("honeycomb-ground-from"), color("honeycomb-ground-to"));
  } else {
    const top = wallpaper.match(
      /var\(--palette-page\) (\d+)%, var\(--palette-surface\)/,
    );
    if (top)
      ground.push(
        mix(
          color("palette-page"),
          color("palette-surface"),
          Number(top[1]) / 100,
        ),
      );
    const stop = wallpaper.match(/var\(--palette-page\) (\d+)%, black/);
    if (stop)
      ground.push(
        color("palette-page").map((c) => (c * Number(stop[1])) / 100),
      );
  }
  return ground;
}

function glassSurfaces(vars: Record<string, string>) {
  const color = colors(vars);
  return glassGround(vars).flatMap((base) => {
    const pane = color("glass-tint", base);
    return [
      pane,
      color("glass-tint-strong", base),
      color("glass-field", pane),
      color("glass-hover", pane),
    ];
  });
}

function check(label: string, fg: RGB, bg: RGB) {
  const ratio = contrast(fg, bg);
  const rounded = contrast(fg.map(Math.round), bg.map(Math.round));
  assert.ok(
    Math.min(ratio, rounded) >= 4.5,
    `${label} on ${bg.map(Math.round)}: ${ratio} (8-bit: ${rounded})`,
  );
  return ratio;
}

// Original palette labels. SCRYER_DEFAULT normalizes to CLASSIC.
const darkLabels: Record<string, string> = {
  GRAPHITE: "#10201c",
  TERMINAL: "#000000",
  HIGH_CONTRAST: "#000000",
  DUNE: "#16120e",
  SEQUOIA: "#0d1510",
  LAGOON: "#0b1616",
  PSYCHOSIS: "#07110a",
  NEON: "#070a12",
  REACTOR: "#0d0805",
  ACID: "#050c09",
  SYNTHWAVE: "#0b0720",
};

for (const { id, mode } of [
  ...PALETTES,
  { id: "SCRYER_DEFAULT", mode: null },
]) {
  for (const theme of ["light", "dark"]) {
    if (mode && theme !== mode) continue;
    for (const { id: style } of STYLES) {
      const dark = theme === "dark";
      const vars = tokens(id, dark, style);
      const color = colors(vars);
      const backgrounds =
        style === "GLASS"
          ? glassSurfaces(vars)
          : surfaces.map((name) => color(name, color("background")));
      test(`${id} ${theme} ${style} shared text meets WCAG AA`, () => {
        for (const bg of backgrounds) {
          const muted = check("muted3", color("scry-muted3", bg), bg);
          for (const other of ["scry-muted2", "scry-muted"]) {
            assert.ok(
              muted < contrast(color(other, bg), bg),
              `muted3 must be weaker than ${other}`,
            );
          }
          const warning = color("scry-warning-bg", bg);
          check("warning badge", color("scry-warning-text", warning), warning);
          check("destructive outline", color("destructive"), bg);
        }
      });
      test(`${id} ${theme} ${style} danger text, badge and solid button`, () => {
        const dangerSurfaces =
          style === "GLASS"
            ? [...glassGround(vars), ...backgrounds]
            : backgrounds;
        for (const bg of dangerSurfaces) {
          check("danger text", color("scry-danger-text", bg), bg);
          const badge = color("scry-danger-bg", bg);
          check("danger badge", color("scry-danger-text", badge), badge);
        }
        for (const fill of ["scry-danger-solid", "scry-danger-solid-hover"]) {
          const text = color("scry-danger-on-solid");
          check(fill, text, color(fill));
          // Allow one sRGB step of headroom for the sampled Glass fill.
          if (style === "GLASS")
            check(
              fill,
              text,
              color(fill).map((c) => Math.min(255, c + 1)),
            );
        }
      });
      test(`${id} ${theme} ${style} primary keeps its label and contrast`, () => {
        const text = color("primary-foreground");
        const classic = id === "CLASSIC" || id === "SCRYER_DEFAULT";
        const expected =
          dark && classic && style === "STANDARD"
            ? "#f9fbff"
            : (dark && darkLabels[id]) || "#ffffff";
        assert.deepEqual(text, fromHex(expected));
        const primary = color(primaryFill);
        check("primary", text, primary);
        if (hoverOpacity) {
          for (const bg of backgrounds) {
            check(
              "primary hover",
              text,
              mix(primary, bg, Number(hoverOpacity[1]) / 100),
            );
          }
        } else {
          check("primary hover", text, color("primary-hover"));
        }
        for (const accent of [
          ...HIGHLIGHT_COLOR_PRESETS.map(({ value }) => value),
          "#000000",
          "#ffffff",
          "#ffff00",
          "#757575",
          "#767676",
        ]) {
          const custom = colors({
            ...vars,
            ...deriveAccentCssVars(accent, dark),
          });
          assert.deepEqual(custom(primaryFill), fromHex(accent));
          for (const fill of [primaryFill, "primary-hover"]) {
            check(accent, custom("primary-foreground"), custom(fill));
          }
        }
      });
    }
  }
}
