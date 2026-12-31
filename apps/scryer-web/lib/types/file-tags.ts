export type FileTagAssignment = {
  definition: {
    id: string;
    code: string;
    name: string | null;
    color: string;
    symbol: string;
    readOnly: boolean;
  };
};

const SYSTEM_TAG_KEYS: Readonly<Record<string, string>> = {
  MISSING_MEDIUM: "fileTags.missingMedium",
  LOW_QUALITY: "fileTags.lowQuality",
  UNSUPPORTED_VIDEO_CODEC: "fileTags.unsupportedVideoCodec",
  UNSUPPORTED_AUDIO_CODEC: "fileTags.unsupportedAudioCodec",
  LEGACY_CONTAINER: "fileTags.legacyContainer",
  NONSTANDARD_CODEC: "fileTags.nonstandardCodec",
  SUBTITLED_ONLY: "fileTags.subtitledOnly",
  UNKNOWN_LANGUAGE: "fileTags.unknownLanguage",
  EPISODE_SEGMENTS: "fileTags.episodeSegments",
};

type FileTagName = Pick<FileTagAssignment["definition"], "code" | "name">;

export function systemFileTagKey({ code, name }: FileTagName) {
  return name === null && Object.hasOwn(SYSTEM_TAG_KEYS, code)
    ? SYSTEM_TAG_KEYS[code]
    : null;
}

export function fileTagLabel(tag: FileTagName, t: (key: string) => string) {
  const key = systemFileTagKey(tag);
  return key ? t(key) : (tag.name ?? tag.code);
}
