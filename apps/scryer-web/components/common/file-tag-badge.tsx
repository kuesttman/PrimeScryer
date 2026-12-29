import {
  Captions,
  CodeXml,
  Gauge,
  Languages,
  Lock,
  Tag,
  TriangleAlert,
  type LucideIcon,
} from "lucide-react";

import { IconBadge } from "@/components/common/icon-badge";
import { useTranslate } from "@/lib/context/translate-context";
import type { FileTagAssignment } from "@/lib/types/file-tags";

const COLORS: Readonly<Record<string, string>> = {
  gray: "border-slate-300 bg-slate-100 text-slate-900 dark:border-slate-700 dark:bg-slate-950 dark:text-slate-200",
  red: "border-red-300 bg-red-100 text-red-900 dark:border-red-700 dark:bg-red-950 dark:text-red-200",
  orange:
    "border-orange-300 bg-orange-100 text-orange-900 dark:border-orange-700 dark:bg-orange-950 dark:text-orange-200",
  yellow:
    "border-yellow-300 bg-yellow-100 text-yellow-900 dark:border-yellow-700 dark:bg-yellow-950 dark:text-yellow-200",
  green:
    "border-emerald-300 bg-emerald-100 text-emerald-900 dark:border-emerald-700 dark:bg-emerald-950 dark:text-emerald-200",
  blue: "border-sky-300 bg-sky-100 text-sky-900 dark:border-sky-700 dark:bg-sky-950 dark:text-sky-200",
  purple:
    "border-violet-300 bg-violet-100 text-violet-900 dark:border-violet-700 dark:bg-violet-950 dark:text-violet-200",
};

const SYMBOLS: Readonly<Record<string, LucideIcon>> = {
  tag: Tag,
  warning: TriangleAlert,
  quality: Gauge,
  codec: CodeXml,
  subtitles: Captions,
  language: Languages,
};

const SYSTEM_TAG_KEYS: Readonly<Record<string, string>> = {
  MISSING_MEDIUM: "fileTags.missingMedium",
  LOW_QUALITY: "fileTags.lowQuality",
  NONSTANDARD_CODEC: "fileTags.nonstandardCodec",
  SUBTITLED_ONLY: "fileTags.subtitledOnly",
  UNKNOWN_LANGUAGE: "fileTags.unknownLanguage",
  EPISODE_SEGMENTS: "fileTags.episodeSegments",
};

export function FileTagBadge({ tag }: { tag: FileTagAssignment }) {
  const t = useTranslate();
  const { definition, origin } = tag;
  const { code, name, symbol } = definition;
  const key =
    name === null && Object.hasOwn(SYSTEM_TAG_KEYS, code)
      ? SYSTEM_TAG_KEYS[code]
      : null;
  const fullName = name ?? code;
  const words = fullName.split(/\s+/u, 4);
  const label = key
    ? t(key)
    : words.length > 3
      ? `${words.slice(0, 3).join(" ")}…`
      : fullName;
  const detail = key ? t(`${key}Detail`) : fullName;
  const readOnly = definition.readOnly || origin === "COMPUTED";
  const readOnlyLabel = readOnly ? t("fileTags.readOnly") : null;
  // Segments and nonstandard codecs are both seeded with purple.
  const color = key === "fileTags.episodeSegments" ? "green" : definition.color;

  return (
    <IconBadge
      icon={Object.hasOwn(SYMBOLS, symbol) ? SYMBOLS[symbol] : Tag}
      label={label}
      tone="outline"
      className={Object.hasOwn(COLORS, color) ? COLORS[color] : COLORS.gray}
      title={readOnlyLabel ? `${detail} (${readOnlyLabel})` : detail}
      trailing={
        readOnlyLabel ? (
          <>
            <Lock className="shrink-0" aria-hidden />
            <span className="sr-only"> ({readOnlyLabel})</span>
          </>
        ) : null
      }
    />
  );
}

export function FileTagBadges({
  tags,
}: {
  tags?: readonly FileTagAssignment[] | null;
}) {
  const byDefinition = new Map(tags?.map((tag) => [tag.definition.id, tag]));
  return Array.from(byDefinition, ([id, tag]) => (
    <FileTagBadge key={id} tag={tag} />
  ));
}
