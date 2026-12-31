import {
  AUDIO_CODEC_CHOICES,
  VIDEO_CODEC_CHOICES,
} from "../constants/quality-profiles.ts";

/// The probe identifies XviD and DivX as MPEG-4, regardless of encoder, so
/// they are offered only while a rule saved before that still selects them.
export function fileTagVideoChoices(selected: readonly string[]) {
  return VIDEO_CODEC_CHOICES.filter(
    ({ value }) =>
      (value !== "XVID" && value !== "DIVX") || selected.includes(value),
  );
}

// DDP and EAC3 are the same base codec in analyzed audio.
export const FILE_TAG_AUDIO_CHOICES = AUDIO_CODEC_CHOICES.filter(
  ({ value }) => value !== "DDP",
).map((choice) =>
  choice.value === "DTSHD" ? { ...choice, label: "DTS-HD HRA" } : choice,
);

export const FILE_TAG_CONTAINER_CHOICES = [
  "MKV",
  "MP4",
  "M4V",
  "AVI",
  "WEBM",
  "MPEGTS",
  "MPEG",
  "FLV",
];

export type FileTagTemplateParameters =
  | { kind: "LEGACY_CONTAINER"; containers: readonly string[] }
  | { kind: "LOW_QUALITY"; minResolution: string; minMbps: string }
  | {
      kind: "NONSTANDARD_CODEC" | "UNSUPPORTED_VIDEO_CODEC";
      codecs: readonly string[];
    }
  | {
      kind: "UNSUPPORTED_AUDIO_CODEC";
      codecs: readonly string[];
      tracks: "PRIMARY" | "ANY";
    }
  | {
      kind: "MISSING_MEDIUM";
      minResolution: string;
      maxResolution: string;
      minMbps: string;
      maxMbps: string;
    };

function positiveInt(value: number) {
  return Number.isInteger(value) && value > 0 && value <= 2_147_483_647;
}

export const FILE_TAG_RESOLUTION_CHOICES = [
  { value: "480", label: "480p" },
  { value: "576", label: "576p" },
  { value: "720", label: "720p" },
  { value: "1080", label: "1080p" },
  { value: "1440", label: "1440p" },
  { value: "2160", label: "4K (2160)" },
  { value: "4320", label: "8K (4320)" },
];

/// Nothing measures below the lowest class, so a minimum there marks no file.
export const LOW_QUALITY_RESOLUTION_CHOICES =
  FILE_TAG_RESOLUTION_CHOICES.slice(1);

function resolution(value: string) {
  return FILE_TAG_RESOLUTION_CHOICES.some((choice) => choice.value === value)
    ? value
    : null;
}

function bitrate(value: string) {
  if (!/^\d*(?:\.\d{1,3})?$/.test(value)) return null;
  const kbps = Math.round(Number(value) * 1000);
  return positiveInt(kbps) ? String(kbps) : null;
}

type FileTagCheck = { measure: string; threshold: string };

function fileTagChecks(parameters: FileTagTemplateParameters): FileTagCheck[] {
  if (parameters.kind === "LEGACY_CONTAINER") {
    const containers = [...new Set(parameters.containers)];
    if (
      !containers.length ||
      !containers.every((code) => FILE_TAG_CONTAINER_CHOICES.includes(code))
    )
      return [];
    return [
      { measure: "container_allowlist", threshold: containers.join(",") },
    ];
  }
  if ("codecs" in parameters) {
    const audio = parameters.kind === "UNSUPPORTED_AUDIO_CODEC";
    const choices = audio ? FILE_TAG_AUDIO_CHOICES : VIDEO_CODEC_CHOICES;
    const codecs = [...new Set(parameters.codecs)];
    if (
      !codecs.length ||
      !codecs.every((codec) => choices.some(({ value }) => value === codec))
    )
      return [];
    if (audio) {
      if (parameters.tracks !== "PRIMARY" && parameters.tracks !== "ANY")
        return [];
      return [
        {
          measure: "audio_codec_allowlist",
          threshold: `${parameters.tracks}:${codecs.join(",")}`,
        },
      ];
    }
    return [{ measure: "video_codec_allowlist", threshold: codecs.join(",") }];
  }
  const minResolution = resolution(parameters.minResolution);
  const minRate = bitrate(parameters.minMbps);
  if (
    (parameters.minResolution && !minResolution) ||
    (parameters.minMbps && !minRate)
  ) {
    return [];
  }
  if (parameters.kind === "LOW_QUALITY") {
    const checks: FileTagCheck[] = [];
    if (minResolution === FILE_TAG_RESOLUTION_CHOICES[0].value) return [];
    if (minResolution)
      checks.push({ measure: "video_resolution", threshold: minResolution });
    if (minRate)
      checks.push({ measure: "video_bitrate_kbps", threshold: minRate });
    return checks;
  }
  const maxResolution = resolution(parameters.maxResolution);
  if (
    !minResolution ||
    !maxResolution ||
    Number(maxResolution) < Number(minResolution)
  )
    return [];

  let threshold = `${minResolution}:${maxResolution}`;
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
        minResolution: checks.get("video_resolution") ?? "",
        minMbps: mbps(checks.get("video_bitrate_kbps")),
      };
      break;
    case "LEGACY_CONTAINER":
      parameters = {
        kind: "LEGACY_CONTAINER",
        containers: checks.get("container_allowlist")?.split(",") ?? [],
      };
      break;
    case "UNSUPPORTED_AUDIO_CODEC": {
      const [tracks, list] =
        checks.get("audio_codec_allowlist")?.split(":") ?? [];
      if (tracks !== "PRIMARY" && tracks !== "ANY") return undefined;
      parameters = {
        kind: "UNSUPPORTED_AUDIO_CODEC",
        tracks,
        codecs: list?.split(",") ?? [],
      };
      break;
    }
    case "UNSUPPORTED_VIDEO_CODEC":
    case "NONSTANDARD_CODEC":
      parameters = {
        kind: literals[0][1],
        codecs: checks.get("video_codec_allowlist")?.split(",") ?? [],
      };
      break;
    case "MISSING_MEDIUM": {
      const [resolutions = "", rates = ""] =
        checks.get("missing_medium")?.split(",") ?? [];
      const [minResolution = "", maxResolution = ""] = resolutions.split(":");
      const [minRate, maxRate] = rates.split(":");
      parameters = {
        kind: "MISSING_MEDIUM",
        minResolution,
        maxResolution,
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
