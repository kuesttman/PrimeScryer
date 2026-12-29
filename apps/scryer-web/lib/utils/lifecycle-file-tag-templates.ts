import { VIDEO_CODEC_CHOICES } from "../constants/quality-profiles.ts";

export type FileTagTemplateParameters =
  | { kind: "LOW_QUALITY"; minHeight: string; minMbps: string }
  | { kind: "NONSTANDARD_CODEC"; codecs: readonly string[] }
  | {
      kind: "MISSING_MEDIUM";
      minHeight: string;
      maxHeight: string;
      minMbps: string;
      maxMbps: string;
    };

function positiveInt(value: number) {
  return Number.isInteger(value) && value > 0 && value <= 2_147_483_647;
}

function height(value: string) {
  const pixels = Number(value);
  return /^\d+$/.test(value) && positiveInt(pixels) ? String(pixels) : null;
}

function bitrate(value: string) {
  if (!/^\d*(?:\.\d{1,3})?$/.test(value)) return null;
  const kbps = Math.round(Number(value) * 1000);
  return positiveInt(kbps) ? String(kbps) : null;
}

type FileTagCheck = { measure: string; threshold: string };

function fileTagChecks(parameters: FileTagTemplateParameters): FileTagCheck[] {
  if (parameters.kind === "NONSTANDARD_CODEC") {
    const codecs = [...new Set(parameters.codecs)];
    if (
      !codecs.length ||
      !codecs.every((codec) =>
        VIDEO_CODEC_CHOICES.some(({ value }) => value === codec),
      )
    )
      return [];
    return [{ measure: "video_codec_allowlist", threshold: codecs.join(",") }];
  }
  const minHeight = height(parameters.minHeight);
  const minRate = bitrate(parameters.minMbps);
  if (
    (parameters.minHeight && !minHeight) ||
    (parameters.minMbps && !minRate)
  ) {
    return [];
  }
  if (parameters.kind === "LOW_QUALITY") {
    const checks: FileTagCheck[] = [];
    if (minHeight)
      checks.push({ measure: "video_height", threshold: minHeight });
    if (minRate)
      checks.push({ measure: "video_bitrate_kbps", threshold: minRate });
    return checks;
  }
  const maxHeight = height(parameters.maxHeight);
  if (!minHeight || !maxHeight || Number(maxHeight) < Number(minHeight))
    return [];

  let threshold = `${minHeight}:${maxHeight}`;
  if (parameters.minMbps || parameters.maxMbps) {
    const maxRate = bitrate(parameters.maxMbps);
    if (!minRate || !maxRate || Number(maxRate) < Number(minRate)) return [];
    threshold += `,${minRate}:${maxRate}`;
  }
  return [{ measure: "missing_medium", threshold }];
}

export function fileTagTemplateSource(
  parameters: FileTagTemplateParameters,
): string {
  const checks = fileTagChecks(parameters);
  if (!checks.length) return "";
  return checks
    .flatMap(({ measure, threshold }) =>
      (["title", "episode"] as const).map((scope) => {
        const head =
          scope === "title" ? "mark_file_tags" : "mark_file_tags_episode";
        const scopeGuard =
          scope === "title" ? '\tinput.subject.facet == "movie"\n' : "";
        const facts = scope === "title" ? "input.facts" : "input.episode.facts";
        return `${head} contains {
\t"file_id": file.id,
\t"tag_code": ${JSON.stringify(parameters.kind)},
\t"measure": ${JSON.stringify(measure)},
\t"threshold": ${JSON.stringify(threshold)},
} if {
${scopeGuard}\tsome file in ${facts}.files
}\n`;
      }),
    )
    .join("\n");
}

/// Reopen only source that this form can regenerate, including both scopes.
export function fileTagTemplateFromSource(
  source: string,
): FileTagTemplateParameters | undefined {
  const body = source.trim().replace(/^package rules\nimport rego\.v1\n\n/, "");
  const literals = [
    ...body.matchAll(
      /^mark_file_tags contains \{\n\t"file_id": file\.id,\n\t"tag_code": "([^"]+)",\n\t"measure": "([^"]+)",\n\t"threshold": "([^"]+)",$/gm,
    ),
  ];
  const checks = new Map(
    literals.map(([, , measure, threshold]) => [measure, threshold]),
  );
  const mbps = (kbps: string | undefined) =>
    kbps ? String(Number(kbps) / 1000) : "";
  let parameters: FileTagTemplateParameters;
  switch (literals[0]?.[1]) {
    case "LOW_QUALITY":
      parameters = {
        kind: "LOW_QUALITY",
        minHeight: checks.get("video_height") ?? "",
        minMbps: mbps(checks.get("video_bitrate_kbps")),
      };
      break;
    case "NONSTANDARD_CODEC":
      parameters = {
        kind: "NONSTANDARD_CODEC",
        codecs: checks.get("video_codec_allowlist")?.split(",") ?? [],
      };
      break;
    case "MISSING_MEDIUM": {
      const [heights = "", rates = ""] =
        checks.get("missing_medium")?.split(",") ?? [];
      const [minHeight = "", maxHeight = ""] = heights.split(":");
      const [minRate, maxRate] = rates.split(":");
      parameters = {
        kind: "MISSING_MEDIUM",
        minHeight,
        maxHeight,
        minMbps: mbps(minRate),
        maxMbps: mbps(maxRate),
      };
      break;
    }
    default:
      return undefined;
  }
  return fileTagTemplateSource(parameters).trim() === body
    ? parameters
    : undefined;
}
