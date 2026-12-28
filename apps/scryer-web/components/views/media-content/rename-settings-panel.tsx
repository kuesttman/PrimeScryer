import type { ColonReplacement } from "@/lib/types/settings";
import * as React from "react";
import { createPortal } from "react-dom";
import { FileText, Folder, Save } from "lucide-react";
import { ActionTooltip } from "@/components/ui/tooltip";
import { useTranslate } from "@/lib/context/translate-context";
import type { Translate } from "@/components/root/types";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { ConfirmDialog } from "@/components/common/confirm-dialog";
import {
  TemplateTokenInput,
  updateInputValue,
  type TemplateField,
  type TemplateTokenSuggestions,
} from "@/components/common/template-token-input";
import { SettingsToggleSwitch } from "@/components/common/settings-toggle-switch";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  applyRenameTemplatePreview,
  previewRenameFileName,
  sanitizeNameComponent,
  renameTemplateWritesToken,
  splitRenameTemplateSegments,
  validateFolderTemplateSyntax,
  validateRenameTemplateSyntax,
  type FolderTemplateValidationIssue,
  type RenameTemplateSegment,
  type RenameTemplateValidationIssue,
} from "@/lib/utils/rename-template";
import { renameModels, type RenameModel } from "@/lib/utils/rename-presets";
import { FACET_REFERENCE_SLOT_ID } from "./facet-settings-section";
import type { ViewCategoryId } from "./indexer-category-picker";

const RENAME_COLLISION_POLICY_OPTIONS = [
  { value: "SKIP", label: "settings.renameCollisionPolicySkip" },
  { value: "ERROR", label: "settings.renameCollisionPolicyError" },
  {
    value: "REPLACE_IF_BETTER",
    label: "settings.renameCollisionPolicyReplaceIfBetter",
  },
];

const RENAME_MISSING_METADATA_POLICY_OPTIONS = [
  {
    value: "FALLBACK_TITLE",
    label: "settings.renameMissingMetadataPolicyFallbackTitle",
  },
  { value: "SKIP", label: "settings.renameMissingMetadataPolicySkip" },
];

type TokenDescription = {
  token: string;
  labelKey: string;
};

const TITLE_TOKEN_DESCRIPTIONS: TokenDescription[] = [
  { token: "title", labelKey: "settings.renameTokenTitle" },
  {
    token: "title_with_article",
    labelKey: "settings.renameTokenTitleWithArticle",
  },
  {
    token: "title_first_character",
    labelKey: "settings.renameTokenTitleFirstCharacter",
  },
  { token: "title_initial", labelKey: "settings.renameTokenTitleInitial" },
  { token: "title_with_year", labelKey: "settings.renameTokenTitleWithYear" },
  {
    token: "title_without_year",
    labelKey: "settings.renameTokenTitleWithoutYear",
  },
  { token: "original_title", labelKey: "discovery.originalTitle" },
  { token: "year", labelKey: "settings.renameTokenYear" },
];

const EXTERNAL_ID_RENAME_TOKEN_DESCRIPTIONS: TokenDescription[] = [
  { token: "imdb_id", labelKey: "settings.renameTokenImdbId" },
  { token: "tmdb_id", labelKey: "settings.renameTokenTmdbId" },
  { token: "tvdb_id", labelKey: "settings.renameTokenTvdbId" },
  { token: "anidb_id", labelKey: "settings.renameTokenAnidbId" },
  { token: "mal_id", labelKey: "settings.renameTokenMalId" },
  { token: "anilist_id", labelKey: "settings.renameTokenAnilistId" },
];
const SEASON_TOKEN_DESCRIPTIONS: TokenDescription[] = [
  { token: "season", labelKey: "settings.renameTokenSeason" },
  { token: "season_name", labelKey: "settings.renameTokenSeasonName" },
];
const FOLDER_TOKEN_DESCRIPTIONS = [
  ...TITLE_TOKEN_DESCRIPTIONS,
  ...EXTERNAL_ID_RENAME_TOKEN_DESCRIPTIONS,
];
const SEASON_FOLDER_TOKEN_DESCRIPTIONS = [
  ...FOLDER_TOKEN_DESCRIPTIONS,
  ...SEASON_TOKEN_DESCRIPTIONS,
];
const VALID_FOLDER_TOKENS = new Set(
  FOLDER_TOKEN_DESCRIPTIONS.map(({ token }) => token),
);
const VALID_SEASON_FOLDER_TOKENS = new Set(
  SEASON_FOLDER_TOKEN_DESCRIPTIONS.map(({ token }) => token),
);

const RENAME_TOKEN_GROUPS: { labelKey: string; tokens: TokenDescription[] }[] =
  [
    {
      labelKey: "settings.renameGroupTitle",
      tokens: TITLE_TOKEN_DESCRIPTIONS,
    },
    {
      labelKey: "settings.renameGroupEpisode",
      tokens: [
        ...SEASON_TOKEN_DESCRIPTIONS,
        { token: "season_order", labelKey: "settings.renameTokenSeasonOrder" },
        { token: "episode", labelKey: "settings.renameTokenEpisode" },
        {
          token: "absolute_episode",
          labelKey: "settings.renameTokenAbsoluteEpisode",
        },
        {
          token: "episode_title",
          labelKey: "settings.renameTokenEpisodeTitle",
        },
        { token: "episode_code", labelKey: "settings.renameTokenEpisodeCode" },
      ],
    },
    {
      labelKey: "settings.renameGroupVideo",
      tokens: [
        { token: "quality", labelKey: "settings.renameTokenQuality" },
        {
          token: "quality_label",
          labelKey: "settings.renameTokenQualityLabel",
        },
        { token: "dimensions", labelKey: "settings.renameTokenDimensions" },
        { token: "hd", labelKey: "settings.renameTokenHd" },
        { token: "frame_rate", labelKey: "settings.renameTokenFrameRate" },
        { token: "video_codec", labelKey: "settings.renameTokenVideoCodec" },
        {
          token: "video_codec_label",
          labelKey: "settings.renameTokenVideoCodecLabel",
        },
        {
          token: "video_bit_depth",
          labelKey: "settings.renameTokenVideoBitDepth",
        },
        {
          token: "dynamic_range",
          labelKey: "settings.renameTokenDynamicRange",
        },
        {
          token: "dynamic_range_label",
          labelKey: "settings.renameTokenDynamicRangeLabel",
        },
        { token: "is_3d", labelKey: "settings.renameTokenIs3d" },
        { token: "container", labelKey: "settings.renameTokenContainer" },
        { token: "ext", labelKey: "settings.renameTokenExt" },
        {
          token: "duration_minutes",
          labelKey: "settings.renameTokenDurationMinutes",
        },
        { token: "file_size", labelKey: "settings.renameTokenFileSize" },
        { token: "bitrate", labelKey: "settings.renameTokenBitrate" },
        {
          token: "video_bitrate",
          labelKey: "settings.renameTokenVideoBitrate",
        },
        {
          token: "total_bitrate",
          labelKey: "settings.renameTokenTotalBitrate",
        },
      ],
    },
    {
      labelKey: "settings.renameGroupAudioSubtitles",
      tokens: [
        { token: "audio_codec", labelKey: "settings.renameTokenAudioCodec" },
        {
          token: "audio_channels",
          labelKey: "settings.renameTokenAudioChannels",
        },
        {
          token: "audio_languages",
          labelKey: "settings.renameTokenAudioLanguages",
        },
        { token: "audio_label", labelKey: "settings.renameTokenAudioLabel" },
        {
          token: "dual_audio_label",
          labelKey: "settings.renameTokenDualAudioLabel",
        },
        {
          token: "subtitle_languages",
          labelKey: "settings.renameTokenSubtitleLanguages",
        },
      ],
    },
    {
      labelKey: "settings.renameGroupRelease",
      tokens: [
        { token: "edition", labelKey: "settings.renameTokenEdition" },
        { token: "source", labelKey: "settings.renameTokenSource" },
        { token: "source_label", labelKey: "settings.renameTokenSourceLabel" },
        {
          token: "streaming_service",
          labelKey: "settings.renameTokenStreamingService",
        },
        { token: "revision", labelKey: "settings.renameTokenRevision" },
        { token: "group", labelKey: "settings.renameTokenGroup" },
        {
          token: "quality_profile",
          labelKey: "settings.renameTokenQualityProfile",
        },
      ],
    },
    {
      labelKey: "settings.renameGroupCatalog",
      tokens: [
        ...EXTERNAL_ID_RENAME_TOKEN_DESCRIPTIONS,
        {
          token: "original_language",
          labelKey: "settings.renameTokenOriginalLanguage",
        },
        { token: "country", labelKey: "settings.renameTokenCountry" },
        { token: "network", labelKey: "settings.renameTokenNetwork" },
        { token: "studio", labelKey: "settings.renameTokenStudio" },
        { token: "status", labelKey: "settings.renameTokenStatus" },
        {
          token: "premiere_date",
          labelKey: "settings.renameTokenPremiereDate",
        },
        { token: "decade", labelKey: "settings.renameTokenDecade" },
      ],
    },
  ];
const allRenameTokens = (episodic: boolean) =>
  RENAME_TOKEN_GROUPS.flatMap(({ labelKey, tokens }) =>
    episodic || labelKey !== "settings.renameGroupEpisode" ? tokens : [],
  );
const MOVIE_RENAME_TOKENS = allRenameTokens(false);
const EPISODE_RENAME_TOKENS = allRenameTokens(true);
const VALID_MOVIE_RENAME_TOKENS = new Set(
  MOVIE_RENAME_TOKENS.map(({ token }) => token),
);
const VALID_EPISODE_RENAME_TOKENS = new Set(
  EPISODE_RENAME_TOKENS.map(({ token }) => token),
);

const RENAME_SPACE_FILTER_REFERENCES: { code: string; labelKey: string }[] = [
  { code: "space:_", labelKey: "settings.renameSpaceUnderscoreFilterLabel" },
  { code: "space:.", labelKey: "settings.renameSpaceDotFilterLabel" },
  { code: "space:-", labelKey: "settings.renameSpaceDashFilterLabel" },
  { code: "space:", labelKey: "settings.renameSpaceRemoveFilterLabel" },
];

type TokenApplicability = "files" | "folders";

type TokenReference = TokenDescription & {
  appliesTo: TokenApplicability[];
  example?: string;
};

type TemplateFilterSuggestion = {
  code: string;
  insert: string;
  labelKey: string;
  aliases?: string[];
  selectStart?: number;
  selectEnd?: number;
};

const RENAME_FILTER_AUTOCOMPLETE_SUGGESTIONS: TemplateFilterSuggestion[] = [
  {
    code: "truncate:N",
    insert: "truncate:N",
    labelKey: "settings.renameTruncateFilterLabel",
    aliases: ["length", "size"],
    selectStart: "truncate:".length,
    selectEnd: "truncate:N".length,
  },
  ...RENAME_SPACE_FILTER_REFERENCES.map((item) => ({
    code: item.code,
    insert: item.code,
    labelKey: item.labelKey,
  })),
];

function getRenameTokenDescriptions(
  scopeId: ViewCategoryId,
): TokenDescription[] {
  if (scopeId === "MOVIE") return MOVIE_RENAME_TOKENS;
  return EPISODE_RENAME_TOKENS.filter(({ token }) =>
    scopeId === "SERIES" ? token !== "group" : token !== "episode_code",
  );
}

function getValidRenameTokens(scopeId: ViewCategoryId): ReadonlySet<string> {
  return scopeId === "MOVIE"
    ? VALID_MOVIE_RENAME_TOKENS
    : VALID_EPISODE_RENAME_TOKENS;
}

type TokenReferenceGroup = { labelKey: string; tokens: TokenReference[] };

function getRenameReferenceGroups(
  renameTokenDescriptions: TokenDescription[],
  scopeId: ViewCategoryId,
): TokenReferenceGroup[] {
  const fileTokens = new Set(renameTokenDescriptions.map(({ token }) => token));
  const folderTokens =
    scopeId === "MOVIE" ? VALID_FOLDER_TOKENS : VALID_SEASON_FOLDER_TOKENS;
  const examples = getRenameSampleValues(scopeId);

  return RENAME_TOKEN_GROUPS.map(({ labelKey, tokens }) => ({
    labelKey,
    tokens: tokens.flatMap((item) => {
      const appliesTo: TokenApplicability[] = [];
      if (fileTokens.has(item.token)) appliesTo.push("files");
      if (folderTokens.has(item.token)) appliesTo.push("folders");
      return appliesTo.length
        ? [{ ...item, appliesTo, example: examples[item.token] }]
        : [];
    }),
  })).filter(({ tokens }) => tokens.length > 0);
}

function validateRenameTemplate(
  template: string,
  scopeId: ViewCategoryId,
  t: Translate,
): string | null {
  return formatRenameValidationIssue(
    validateRenameTemplateSyntax(template, getValidRenameTokens(scopeId)),
    t,
  );
}

function formatRenameValidationIssue(
  issue: RenameTemplateValidationIssue | null,
  t: Translate,
): string | null {
  if (!issue) {
    return null;
  }

  switch (issue.kind) {
    case "empty":
      return t("settings.renameValidationEmpty");
    case "unmatchedOpen":
      return t("settings.renameValidationUnmatchedOpen");
    case "unmatchedClose":
      return t("settings.renameValidationUnmatchedClose");
    case "unknownToken":
      return t("settings.renameValidationUnknownToken", { token: issue.token });
    case "invalidPadding":
      return t("settings.renameValidationInvalidPadding", {
        padding: issue.padding,
      });
    case "invalidFilter":
      return t("settings.renameValidationInvalidFilter", {
        filter: issue.filter,
      });
    case "invalidOptionalGroup":
      return t("settings.renameValidationInvalidOptionalGroup");
    case "invalidBlock":
      return t("settings.renameValidationInvalidBlock");
    case "nestedOptionalGroup":
      return t("settings.renameValidationNestedOptionalGroup");
    case "unsupportedOptionalFallback":
      return t("settings.renameValidationUnsupportedOptionalFallback");
  }

  return null;
}

function validateFolderTemplate(
  template: string,
  t: Translate,
  validTokens: ReadonlySet<string> = VALID_FOLDER_TOKENS,
  requiredToken?: string,
  allowPathComponents = false,
): string | null {
  const issue: FolderTemplateValidationIssue | null =
    validateFolderTemplateSyntax(
      template,
      validTokens,
      requiredToken,
      allowPathComponents,
    );
  if (!issue) return null;

  switch (issue.kind) {
    case "empty":
      return t("settings.folderValidationEmpty");
    case "unmatchedOpen":
      return t("settings.renameValidationUnmatchedOpen");
    case "unmatchedClose":
      return t("settings.renameValidationUnmatchedClose");
    case "unknownToken": {
      const key =
        validTokens === VALID_SEASON_FOLDER_TOKENS
          ? "settings.seasonFolderValidationUnknownToken"
          : "settings.folderValidationUnknownToken";
      return t(key, { token: issue.token });
    }
    case "invalidPadding":
      return t("settings.renameValidationInvalidPadding", {
        padding: issue.padding,
      });
    case "invalidFilter":
      return t("settings.renameValidationInvalidFilter", {
        filter: issue.filter,
      });
    case "invalidOptionalGroup":
      return t("settings.renameValidationInvalidOptionalGroup");
    case "invalidBlock":
      return t("settings.renameValidationInvalidBlock");
    case "nestedOptionalGroup":
      return t("settings.renameValidationNestedOptionalGroup");
    case "unsupportedOptionalFallback":
      return t("settings.renameValidationUnsupportedOptionalFallback");
    case "illegalCharacter":
      return t("settings.folderValidationIllegalCharacter", {
        character: JSON.stringify(issue.character),
      });
    case "missingRequiredToken":
      return t("settings.seasonFolderTemplateMustContainSeason");
    case "missingLeafTitleToken":
      return t("settings.folderValidationLeafTitleToken");
  }
}

const RENAME_PREVIEW_MOVIE_SAMPLE: Record<string, string> = {
  title: "The Grey Harbor",
  title_with_year: "The Grey Harbor (2008)",
  title_without_year: "The Grey Harbor",
  original_title: "El puerto gris",
  year: "2008",
  quality: "2160p",
  edition: "IMAX",
  title_with_article: "Grey Harbor, The",
  title_first_character: "G",
  title_initial: "T",
  source: "BluRay",
  dynamic_range: "HDR10",
  revision: "Proper",
  is_3d: "3D",
  video_codec: "x265",
  audio_codec: "DTS-HD MA",
  audio_channels: "5.1",
  audio_languages: "ENG",
  video_bit_depth: "10",
  group: "FraMeSToR",
  ext: "mkv",
  imdb_id: "tt0468569",
  tmdb_id: "155",
  tvdb_id: "123456",
  anidb_id: "",
  mal_id: "",
  anilist_id: "",
  season: "1",
  episode: "5",
  episode_title: "Pilot",
  quality_label: "4K",
  bitrate: "21 Mbps",
  streaming_service: "NF",
  source_label: "WEB-DL",
  dynamic_range_label: "Dolby Vision",
  audio_label: "Dual",
  dual_audio_label: "Dual",
  video_codec_label: "x265",
  dimensions: "3840x2160",
  hd: "UHD",
  duration_minutes: "117",
  file_size: "18 GiB",
  video_bitrate: "19 Mbps",
  total_bitrate: "21 Mbps",
  original_language: "spa",
  country: "ES",
  network: "Canal 8",
  studio: "Harbor Studios",
  status: "Released",
  premiere_date: "2008-07-18",
  decade: "2000s",
  frame_rate: "23.976",
  container: "mkv",
  subtitle_languages: "ENG+POR",
};

const RENAME_PREVIEW_SERIES_SAMPLE: Record<string, string> = {
  title: "Harbor Lights",
  title_initial: "H",
  title_with_year: "Harbor Lights (1994)",
  title_without_year: "Harbor Lights",
  original_title: "Les feux du port",
  year: "1994",
  quality: "1080p",
  edition: "Director's Cut",
  source: "WEB-DL",
  dynamic_range: "HDR10+",
  revision: "Proper",
  is_3d: "3D",
  video_codec: "x264",
  audio_codec: "AAC",
  audio_channels: "2.0",
  audio_languages: "ENG",
  video_bit_depth: "8",
  group: "NTb",
  ext: "mkv",
  imdb_id: "tt0108778",
  tmdb_id: "1668",
  tvdb_id: "79168",
  anidb_id: "",
  mal_id: "",
  anilist_id: "",
  season: "5",
  season_order: "5",
  season_name: "",
  episode: "12",
  absolute_episode: "97",
  episode_title: "The One with the Embryos",
  quality_label: "1080p",
  bitrate: "8.3 Mbps",
  streaming_service: "AMZN",
  source_label: "WEB-DL",
  dynamic_range_label: "",
  audio_label: "Dual",
  dual_audio_label: "Dual",
  video_codec_label: "x264",
  dimensions: "1920x1080",
  hd: "FHD",
  duration_minutes: "24",
  file_size: "1.5 GiB",
  video_bitrate: "7.5 Mbps",
  total_bitrate: "8.3 Mbps",
  original_language: "fra",
  country: "FR",
  network: "Canal 8",
  studio: "Harbor Studios",
  status: "Ended",
  premiere_date: "1994-09-22",
  decade: "1990s",
  frame_rate: "23.976",
  container: "mkv",
  subtitle_languages: "ENG+POR",
};

const RENAME_PREVIEW_ANIME_SAMPLE: Record<string, string> = {
  title: "Tidebreaker",
  title_initial: "T",
  title_with_year: "Tidebreaker (1999)",
  title_without_year: "Tidebreaker",
  original_title: "Shio no Kiseki",
  year: "1999",
  quality: "1080p",
  edition: "Director's Cut",
  source: "WEB-DL",
  dynamic_range: "DV",
  revision: "REPACK",
  is_3d: "3D",
  video_codec: "x265",
  audio_codec: "AAC",
  audio_channels: "2.0",
  audio_languages: "JPN+ENG",
  video_bit_depth: "10",
  group: "SubsPlease",
  ext: "mkv",
  imdb_id: "tt0388629",
  tmdb_id: "37854",
  tvdb_id: "81797",
  anidb_id: "69",
  mal_id: "21",
  anilist_id: "21",
  season: "1",
  season_order: "1",
  season_name: "First Tide",
  episode: "1",
  absolute_episode: "1",
  episode_title: "Romance Dawn",
  quality_label: "1080p",
  bitrate: "1.4 Mbps",
  streaming_service: "CR",
  source_label: "WEB-DL",
  dynamic_range_label: "",
  audio_label: "LEG",
  dual_audio_label: "",
  video_codec_label: "x264",
  dimensions: "1920x1080",
  hd: "FHD",
  duration_minutes: "24",
  file_size: "251 MiB",
  video_bitrate: "1.2 Mbps",
  total_bitrate: "1.4 Mbps",
  original_language: "jpn",
  country: "JP",
  network: "TV Tokyo",
  studio: "Harbor Studios",
  status: "Continuing",
  premiere_date: "1999-10-20",
  decade: "1990s",
  frame_rate: "23.976",
  container: "mkv",
  subtitle_languages: "ENG+POR",
};

function getRenameSampleValues(
  scopeId: ViewCategoryId,
): Record<string, string> {
  const sampleValues =
    scopeId === "MOVIE"
      ? RENAME_PREVIEW_MOVIE_SAMPLE
      : scopeId === "ANIME"
        ? RENAME_PREVIEW_ANIME_SAMPLE
        : RENAME_PREVIEW_SERIES_SAMPLE;
  const { season, episode } = sampleValues;
  return {
    ...sampleValues,
    ...(season && {
      episode_code: `S${season.padStart(2, "0")}E${episode.padStart(2, "0")}`,
    }),
  };
}

function applyRenameTemplate(
  template: string,
  scopeId: ViewCategoryId,
): string | null {
  return previewRenameFileName(
    template,
    getValidRenameTokens(scopeId),
    getRenameSampleValues(scopeId),
  );
}

function applyFolderTemplate(
  template: string,
  scopeId: ViewCategoryId,
  validTokens: ReadonlySet<string> = VALID_FOLDER_TOKENS,
  season?: string,
): string | null {
  const baseSampleValues =
    scopeId === "MOVIE"
      ? RENAME_PREVIEW_MOVIE_SAMPLE
      : scopeId === "ANIME"
        ? RENAME_PREVIEW_ANIME_SAMPLE
        : RENAME_PREVIEW_SERIES_SAMPLE;
  const sampleValues =
    season === undefined ? baseSampleValues : { ...baseSampleValues, season };
  const rendered = applyRenameTemplatePreview(
    template,
    validTokens,
    sampleValues,
  );
  return (
    rendered?.split("/").map(sanitizeNameComponent).join("/").trim() || null
  );
}

function splitFolderTemplateSegments(
  template: string,
  validTokens: ReadonlySet<string> = VALID_FOLDER_TOKENS,
): RenameTemplateSegment[] {
  return splitRenameTemplateSegments(template, validTokens);
}

function splitRenameInputSegments(
  template: string,
  scopeId: ViewCategoryId,
): RenameTemplateSegment[] {
  return splitRenameTemplateSegments(template, getValidRenameTokens(scopeId));
}

type TemplateTokenContext = {
  kind: "token" | "filter";
  key: string;
  query: string;
  replaceStart: number;
  replaceEnd: number;
  shouldCloseBrace: boolean;
};

function insertTemplateToken(
  input: TemplateField,
  currentValue: string,
  token: string,
) {
  const insertion = `{${token}}`;
  const start = input.selectionStart ?? currentValue.length;
  const end = input.selectionEnd ?? start;
  const nextValue =
    currentValue.slice(0, start) + insertion + currentValue.slice(end);
  updateInputValue(input, nextValue, start + insertion.length);
}

function resolveTemplateTokenContext(
  value: string,
  cursor: number,
  tokenDescriptions: TokenDescription[],
): TemplateTokenContext | null {
  const lastOpen = value.lastIndexOf("{", cursor - 1);
  const lastClose = value.lastIndexOf("}", cursor - 1);
  if (lastOpen === -1 || lastOpen < lastClose) {
    return null;
  }

  if (value[lastOpen - 1] === "{" || value[lastOpen + 1] === "{") {
    return null;
  }

  const tokenBody = value.slice(lastOpen + 1, cursor);
  if (!tokenBody || tokenBody.includes("{") || tokenBody.includes("}")) {
    return null;
  }
  const isOptionalGroupGuard = tokenBody.startsWith("?");
  const guardOrTokenBody = isOptionalGroupGuard
    ? tokenBody.slice(1)
    : tokenBody;

  const nextOpen = value.indexOf("{", lastOpen + 1);
  const nextClose = value.indexOf("}", lastOpen + 1);
  const shouldCloseBrace =
    nextClose === -1 || (nextOpen !== -1 && nextOpen < nextClose);
  const pipeIndex = guardOrTokenBody.lastIndexOf("|");
  if (pipeIndex !== -1) {
    if (isOptionalGroupGuard) {
      return null;
    }
    const tokenName = guardOrTokenBody
      .slice(0, pipeIndex)
      .split("|", 1)[0]
      ?.trim();
    if (!tokenName || tokenName.includes(":")) {
      return null;
    }
    const query = guardOrTokenBody
      .slice(pipeIndex + 1)
      .trim()
      .toLowerCase();
    return {
      kind: "filter",
      key: `filter:${lastOpen}:${pipeIndex}:${query}`,
      query,
      replaceStart: lastOpen + 1 + pipeIndex + 1,
      replaceEnd: lastOpen + 1 + tokenBody.length,
      shouldCloseBrace,
    };
  }

  const colonIndex = guardOrTokenBody.indexOf(":");
  if (colonIndex !== -1) {
    return null;
  }

  const query = guardOrTokenBody.trim().toLowerCase();

  const matches = tokenDescriptions
    .filter(({ token }) => token.toLowerCase().includes(query))
    .sort((left, right) => {
      const leftToken = left.token.toLowerCase();
      const rightToken = right.token.toLowerCase();
      const leftStarts = leftToken.startsWith(query) ? 0 : 1;
      const rightStarts = rightToken.startsWith(query) ? 0 : 1;
      return leftStarts - rightStarts || leftToken.localeCompare(rightToken);
    });
  if (matches.length === 0) {
    return null;
  }

  return {
    kind: "token",
    key: `${lastOpen}:${isOptionalGroupGuard ? "?" : ""}${query}`,
    query,
    replaceStart: lastOpen + 1 + (isOptionalGroupGuard ? 1 : 0),
    replaceEnd: lastOpen + 1 + tokenBody.length,
    shouldCloseBrace: isOptionalGroupGuard ? false : shouldCloseBrace,
  };
}

/** What completes the token or filter at the cursor of a naming template. */
function suggestRenameTokens(
  value: string,
  cursor: number,
  tokenDescriptions: TokenDescription[],
  t: Translate,
): TemplateTokenSuggestions | null {
  const context = resolveTemplateTokenContext(value, cursor, tokenDescriptions);
  if (!context) {
    return null;
  }
  const { key, query, replaceStart: start, replaceEnd: end } = context;
  const suffix = context.shouldCloseBrace ? "}" : "";
  const matchOrder = (left: string, right: string) => {
    const leftStarts = left.toLowerCase().startsWith(query) ? 0 : 1;
    const rightStarts = right.toLowerCase().startsWith(query) ? 0 : 1;
    return leftStarts - rightStarts || left.localeCompare(right);
  };

  if (context.kind === "filter") {
    const matches = RENAME_FILTER_AUTOCOMPLETE_SUGGESTIONS.filter(
      (item) =>
        item.code.toLowerCase().includes(query) ||
        item.aliases?.some((alias) => alias.includes(query)),
    );
    if (query) {
      matches.sort((left, right) => matchOrder(left.code, right.code));
    }
    return {
      key,
      items: matches.map((item) => ({
        key: `filter:${item.code}`,
        code: `|${item.code}`,
        label: t(item.labelKey),
        insert: {
          text: item.insert + suffix,
          start,
          end,
          selectionStart:
            item.selectStart === undefined
              ? undefined
              : start + item.selectStart,
          selectionEnd:
            item.selectEnd === undefined ? undefined : start + item.selectEnd,
        },
      })),
    };
  }

  return {
    key,
    items: tokenDescriptions
      .filter(({ token }) => token.toLowerCase().includes(query))
      .sort((left, right) => matchOrder(left.token, right.token))
      .map((item) => ({
        key: `token:${item.token}`,
        code: `{${item.token}}`,
        label: t(item.labelKey),
        insert: { text: item.token + suffix, start, end },
      })),
  };
}

function RenameTokenReferenceList({
  groups,
  onFileTokenClick,
  onFolderTokenClick,
  t,
}: {
  groups: TokenReferenceGroup[];
  onFileTokenClick: (token: string) => void;
  onFolderTokenClick: (token: string) => void;
  t: Translate;
}) {
  const applicabilityIcons: Record<TokenApplicability, typeof Folder> = {
    files: FileText,
    folders: Folder,
  };
  const applicabilityLabels: Record<TokenApplicability, string> = {
    files: t("settings.renameReferenceFiles"),
    folders: t("settings.renameReferenceFolders"),
  };
  const applicabilityActions: Record<
    TokenApplicability,
    (token: string) => void
  > = {
    files: onFileTokenClick,
    folders: onFolderTokenClick,
  };

  return (
    <section className="space-y-2.5">
      <h3 className="text-xs font-semibold uppercase text-muted-foreground">
        {t("settings.renameReferenceTokens")}
      </h3>
      {groups.map(({ labelKey, tokens }) => (
        <div key={labelKey} className="space-y-1.5">
          <h4 className="text-xs font-semibold text-card-foreground">
            {t(labelKey)}
          </h4>
          <div className="grid gap-1.5 2xl:grid-cols-2">
            {tokens.map((item) => (
              <div
                key={item.token}
                className="flex items-center justify-between gap-3 rounded-md border border-border/70 bg-muted/40 px-2.5 py-2"
              >
                <div className="min-w-0 space-y-1">
                  <code className="block font-[family-name:var(--font-code)] text-xs text-[var(--scry-accent-text)]">
                    {`{${item.token}}`}
                  </code>
                  <p className="text-xs leading-snug text-muted-foreground">
                    {t(item.labelKey)}
                  </p>
                  {item.example && (
                    <samp className="block break-words text-xs text-card-foreground">
                      {item.example}
                    </samp>
                  )}
                </div>
                <div className="flex shrink-0 flex-wrap justify-end gap-1.5">
                  {item.appliesTo.map((scope) => {
                    const Icon = applicabilityIcons[scope];
                    return (
                      <ActionTooltip
                        key={`${item.token}-${scope}`}
                        content={applicabilityLabels[scope]}
                      >
                        <button
                          type="button"
                          aria-label={applicabilityLabels[scope]}
                          className="inline-flex size-7 items-center justify-center rounded-full border border-border bg-background/70 text-muted-foreground transition-colors hover:border-[var(--scry-accent)] hover:bg-accent hover:text-foreground"
                          onClick={() =>
                            applicabilityActions[scope](item.token)
                          }
                        >
                          <Icon className="size-3.5" aria-hidden="true" />
                        </button>
                      </ActionTooltip>
                    );
                  })}
                </div>
              </div>
            ))}
          </div>
        </div>
      ))}
    </section>
  );
}

function RenameFunctionReference({ t }: { t: Translate }) {
  return (
    <section className="space-y-2.5">
      <h3 className="text-xs font-semibold uppercase text-muted-foreground">
        {t("settings.renameReferenceFunctions")}
      </h3>
      <div className="space-y-3">
        <div className="rounded-md border border-border/70 bg-muted/40 px-3 py-2.5">
          <p className="text-sm font-medium text-card-foreground">
            {t("settings.renameFunctionTruncateTitle")}
          </p>
          <code className="mt-1 block break-all font-[family-name:var(--font-code)] text-xs text-[var(--scry-accent-text)]">
            {"{title|truncate:N}"}
          </code>
          <p className="mt-1 text-xs leading-snug text-muted-foreground">
            {t("settings.renameTruncateFilterLabel")}
          </p>
        </div>

        <div className="rounded-md border border-border/70 bg-muted/40 px-3 py-2.5">
          <p className="text-sm font-medium text-card-foreground">
            {t("settings.renameFunctionOptionalGroupTitle")}
          </p>
          <code className="mt-1 block break-all font-[family-name:var(--font-code)] text-xs text-[var(--scry-accent-text)]">
            {"{?absolute_episode: ({absolute_episode})}"}
          </code>
          <p className="mt-1 text-xs leading-snug text-muted-foreground">
            {t("settings.renameOptionalGroupDescription")}
          </p>
        </div>

        <div className="rounded-md border border-border/70 bg-muted/40 px-3 py-2.5">
          <p className="text-sm font-medium text-card-foreground">
            {t("settings.renameFunctionBlockTitle")}
          </p>
          <code className="mt-1 block break-all font-[family-name:var(--font-code)] text-xs text-[var(--scry-accent-text)]">
            {"{[quality_label, bitrate]}"}
          </code>
          <p className="mt-1 text-xs leading-snug text-muted-foreground">
            {t("settings.renameBlockDescription")}
          </p>
        </div>

        <div className="rounded-md border border-border/70 bg-muted/40 px-3 py-2.5">
          <p className="text-sm font-medium text-card-foreground">
            {t("settings.renameFunctionQualityProfileTitle")}
          </p>
          <code className="mt-1 block break-all font-[family-name:var(--font-code)] text-xs text-[var(--scry-accent-text)]">
            {"{?quality_profile: - {quality_profile}}"}
          </code>
          <p className="mt-1 text-xs leading-snug text-muted-foreground">
            {t("settings.renameQualityProfileGroupDescription")}
          </p>
        </div>

        <div className="rounded-md border border-border/70 bg-muted/40 px-3 py-2.5">
          <p className="text-sm font-medium text-card-foreground">
            {t("settings.renameFunctionWhitespaceTitle")}
          </p>
          <p className="mt-1 text-xs leading-snug text-muted-foreground">
            {t("settings.renameFunctionWhitespaceDescription")}
          </p>
          <div className="mt-2 grid gap-1.5 sm:grid-cols-2 xl:grid-cols-1 2xl:grid-cols-2">
            {RENAME_SPACE_FILTER_REFERENCES.map((item) => (
              <div
                key={item.code}
                className="rounded border border-border/60 bg-background/50 px-2 py-1.5"
              >
                <code className="font-[family-name:var(--font-code)] text-xs text-[var(--scry-accent-text)]">
                  {item.code}
                </code>
                <p className="mt-0.5 text-[11px] leading-snug text-muted-foreground">
                  {t(item.labelKey)}
                </p>
              </div>
            ))}
          </div>
        </div>

        <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-1 2xl:grid-cols-2">
          <div className="rounded-md border border-border/70 bg-muted/40 px-3 py-2.5">
            <p className="text-sm font-medium text-card-foreground">
              {t("settings.renameFunctionPaddingTitle")}
            </p>
            <code className="mt-1 block break-all font-[family-name:var(--font-code)] text-xs text-[var(--scry-accent-text)]">
              {"{season:2}"}
            </code>
            <p className="mt-1 text-xs leading-snug text-muted-foreground">
              {t("settings.renameNumberPaddingLabel")}
            </p>
          </div>

          <div className="rounded-md border border-border/70 bg-muted/40 px-3 py-2.5">
            <p className="text-sm font-medium text-card-foreground">
              {t("settings.renameFunctionChainTitle")}
            </p>
            <code className="mt-1 block break-all font-[family-name:var(--font-code)] text-xs text-[var(--scry-accent-text)]">
              {"{title|truncate:64|space:_}"}
            </code>
            <p className="mt-1 text-xs leading-snug text-muted-foreground">
              {t("settings.renameFilterChainLabel")}
            </p>
          </div>

          <div className="rounded-md border border-border/70 bg-muted/40 px-3 py-2.5">
            <p className="text-sm font-medium text-card-foreground">
              {t("settings.renameFunctionBracesTitle")}
            </p>
            <code className="mt-1 block break-all font-[family-name:var(--font-code)] text-xs text-[var(--scry-accent-text)]">
              {"{{edition-{edition}}}"}
            </code>
            <p className="mt-1 text-xs leading-snug text-muted-foreground">
              {t("settings.renameLiteralBracesLabel")}
            </p>
          </div>
        </div>
      </div>
    </section>
  );
}

function RenameReferencePanel({
  groups,
  onFolderTokenClick,
  onRenameTokenClick,
  t,
}: {
  groups: TokenReferenceGroup[];
  onFolderTokenClick: (token: string) => void;
  onRenameTokenClick: (token: string) => void;
  t: Translate;
}) {
  return (
    <Card className="min-w-0 rounded-[16px] border-[var(--scry-border)] bg-[var(--scry-surf)]">
      <CardHeader>
        <CardTitle>{t("settings.renameReferenceTitle")}</CardTitle>
      </CardHeader>
      <CardContent className="space-y-5">
        <RenameTokenReferenceList
          groups={groups}
          onFileTokenClick={onRenameTokenClick}
          onFolderTokenClick={onFolderTokenClick}
          t={t}
        />

        <RenameFunctionReference t={t} />
      </CardContent>
    </Card>
  );
}

type RenameSectionIcon = React.ComponentType<{ className?: string }>;

function RenameSettingsSection({
  icon: Icon,
  title,
  action,
  children,
}: {
  icon: RenameSectionIcon;
  title: string;
  action?: React.ReactNode;
  children?: React.ReactNode;
}) {
  return (
    <section className="rounded-[16px] border border-[var(--scry-border)] bg-[var(--scry-surf)] p-5 sm:p-6">
      <div className="flex items-start justify-between gap-4">
        <div className="flex items-center gap-2.5">
          <Icon className="h-[17px] w-[17px] text-[var(--scry-accent-text)]" />
          <h2 className="text-[16px] font-bold text-[var(--scry-ink2)]">
            {title}
          </h2>
        </div>
        {action ? <div className="shrink-0">{action}</div> : null}
      </div>
      {children ? <div className="mt-5 space-y-5">{children}</div> : null}
    </section>
  );
}

function TemplateExample({
  value,
  outputId,
}: {
  value: string | null;
  outputId?: string;
}) {
  const t = useTranslate();
  return (
    <div className="w-full space-y-2">
      <Label className="text-[11px] font-bold uppercase tracking-[0.06em] text-[var(--scry-faint2)]">
        {t("settings.downloadClientRemotePathMappingsExampleLabel")}
      </Label>
      {value ? (
        <div className="rounded-[12px] border border-[var(--scry-border)] bg-[var(--scry-card2)] px-3.5 py-2.5">
          <p
            id={outputId}
            className="break-all font-[family-name:var(--font-code)] text-[13.5px] text-[var(--scry-text2)]"
          >
            {value}
          </p>
        </div>
      ) : (
        <div className="rounded-[12px] border border-dashed border-[var(--scry-border2)] bg-well px-3.5 py-2.5">
          <p className="text-[13px] text-[var(--scry-faint)]">&mdash;</p>
        </div>
      )}
    </div>
  );
}

const TITLE_NAMING_LANGUAGE_ORDERS = [
  ["portuguese", "english", "original"],
  ["portuguese", "original", "english"],
  ["english", "portuguese", "original"],
  ["english", "original", "portuguese"],
  ["original", "portuguese", "english"],
  ["original", "english", "portuguese"],
] as const;

const TITLE_NAMING_LANGUAGE_LABELS = {
  portuguese: "settings.titleNamingPortuguese",
  english: "settings.titleNamingEnglish",
  original: "settings.titleNamingOriginalLatin",
} as const;

export function RenameSettingsPanel({
  activeQualityScopeId,
  mediaSettingsLoading,
  mediaSettingsSaving,
  colonReplacement,
  onColonReplacementChange,
  keepMovieCategory,
  onKeepMovieCategoryChange,
  categoryFolderTemplates,
  handleFolderTemplateChange,
  categorySeasonFolderTemplates,
  handleSeasonFolderTemplateChange,
  categoryUseSeasonFolders,
  handleUseSeasonFoldersChange,
  categorySpecialsFolderTemplates,
  handleSpecialsFolderTemplateChange,
  categoryRenameTemplates,
  handleRenameTemplateChange,
  titleNamingLanguageOrder,
  onTitleNamingLanguageOrderChange,
  categoryRenameEnabled,
  handleRenameEnabledChange,
  categoryRenameCollisionPolicies,
  handleRenameCollisionPolicyChange,
  categoryRenameMissingMetadataPolicies,
  handleRenameMissingMetadataPolicyChange,
  updateCategoryMediaProfileSettings,
}: {
  activeQualityScopeId: ViewCategoryId;
  mediaSettingsLoading: boolean;
  mediaSettingsSaving: boolean;
  colonReplacement: ColonReplacement;
  onColonReplacementChange: (value: ColonReplacement) => void;
  keepMovieCategory: boolean | null;
  onKeepMovieCategoryChange: (checked: boolean) => void;
  categoryFolderTemplates: Record<ViewCategoryId, string>;
  handleFolderTemplateChange: (
    event: React.ChangeEvent<HTMLInputElement>,
  ) => void;
  categorySeasonFolderTemplates: Record<ViewCategoryId, string>;
  handleSeasonFolderTemplateChange: (
    event: React.ChangeEvent<HTMLInputElement>,
  ) => void;
  categoryUseSeasonFolders: Record<ViewCategoryId, boolean>;
  handleUseSeasonFoldersChange: (checked: boolean) => void;
  categorySpecialsFolderTemplates: Record<ViewCategoryId, string>;
  handleSpecialsFolderTemplateChange: (
    event: React.ChangeEvent<HTMLInputElement>,
  ) => void;
  categoryRenameTemplates: Record<ViewCategoryId, string>;
  handleRenameTemplateChange: (
    event: React.ChangeEvent<HTMLInputElement>,
  ) => void;
  titleNamingLanguageOrder: string[] | undefined;
  onTitleNamingLanguageOrderChange: (order: string[]) => void;
  categoryRenameEnabled: Record<ViewCategoryId, string>;
  handleRenameEnabledChange: (checked: boolean) => void;
  categoryRenameCollisionPolicies: Record<ViewCategoryId, string>;
  handleRenameCollisionPolicyChange: (value: string) => void;
  categoryRenameMissingMetadataPolicies: Record<ViewCategoryId, string>;
  handleRenameMissingMetadataPolicyChange: (value: string) => void;
  updateCategoryMediaProfileSettings: (
    event: React.FormEvent<HTMLFormElement>,
  ) => Promise<void> | void;
}) {
  const t = useTranslate();
  const folderTemplateValue = categoryFolderTemplates[activeQualityScopeId];
  const episodicScope = activeQualityScopeId !== "MOVIE";
  const folderTokens = VALID_FOLDER_TOKENS;
  const useSeasonFolders =
    categoryUseSeasonFolders[activeQualityScopeId] !== false;
  const seasonFolderTemplateValue =
    categorySeasonFolderTemplates[activeQualityScopeId];
  const specialsFolderTemplateValue =
    categorySpecialsFolderTemplates[activeQualityScopeId];
  const renameEnabled = categoryRenameEnabled[activeQualityScopeId] !== "false";
  const templateValue = categoryRenameTemplates[activeQualityScopeId];
  const folderValidationError = React.useMemo(
    () =>
      validateFolderTemplate(
        folderTemplateValue,
        t,
        folderTokens,
        undefined,
        true,
      ),
    [folderTemplateValue, folderTokens, t],
  );
  const renameValidationError = React.useMemo(
    () =>
      renameEnabled
        ? validateRenameTemplate(templateValue, activeQualityScopeId, t)
        : null,
    [activeQualityScopeId, renameEnabled, templateValue, t],
  );
  const seasonFolderValidationError = React.useMemo(
    () =>
      episodicScope
        ? validateFolderTemplate(
            seasonFolderTemplateValue,
            t,
            VALID_SEASON_FOLDER_TOKENS,
            "season",
          )
        : null,
    [episodicScope, seasonFolderTemplateValue, t],
  );
  const specialsFolderValidationError = React.useMemo(
    () =>
      episodicScope
        ? validateFolderTemplate(
            specialsFolderTemplateValue,
            t,
            VALID_SEASON_FOLDER_TOKENS,
          )
        : null,
    [episodicScope, specialsFolderTemplateValue, t],
  );

  const folderPreview = React.useMemo(
    () =>
      applyFolderTemplate(
        folderTemplateValue,
        activeQualityScopeId,
        folderTokens,
      ),
    [activeQualityScopeId, folderTemplateValue, folderTokens],
  );
  const seasonFolderPreview = React.useMemo(
    () =>
      applyFolderTemplate(
        seasonFolderTemplateValue,
        activeQualityScopeId,
        VALID_SEASON_FOLDER_TOKENS,
        "1",
      ),
    [activeQualityScopeId, seasonFolderTemplateValue],
  );
  const specialsFolderPreview = React.useMemo(
    () =>
      applyFolderTemplate(
        specialsFolderTemplateValue,
        activeQualityScopeId,
        VALID_SEASON_FOLDER_TOKENS,
        "0",
      ),
    [activeQualityScopeId, specialsFolderTemplateValue],
  );

  const renamePreview = React.useMemo(
    () =>
      renameEnabled
        ? applyRenameTemplate(templateValue, activeQualityScopeId)
        : null,
    [activeQualityScopeId, renameEnabled, templateValue],
  );

  const folderInputRef = React.useRef<TemplateField>(null);
  const seasonFolderInputRef = React.useRef<TemplateField>(null);
  const specialsFolderInputRef = React.useRef<TemplateField>(null);
  const templateInputRef = React.useRef<TemplateField>(null);
  const renameTokenDescriptions = React.useMemo(
    () => getRenameTokenDescriptions(activeQualityScopeId),
    [activeQualityScopeId],
  );
  const referenceGroups = React.useMemo(
    () =>
      getRenameReferenceGroups(renameTokenDescriptions, activeQualityScopeId),
    [activeQualityScopeId, renameTokenDescriptions],
  );
  const [referenceSlot, setReferenceSlot] = React.useState<HTMLElement | null>(
    null,
  );

  React.useEffect(() => {
    setReferenceSlot(document.getElementById(FACET_REFERENCE_SLOT_ID));
  }, []);

  const insertFolderToken = React.useCallback(
    (token: string) => {
      const seasonToken = episodicScope && token === "season";
      const input = seasonToken
        ? seasonFolderInputRef.current
        : folderInputRef.current;
      if (!input) return;
      insertTemplateToken(
        input,
        seasonToken ? seasonFolderTemplateValue : folderTemplateValue,
        token,
      );
    },
    [episodicScope, folderTemplateValue, seasonFolderTemplateValue],
  );

  const insertToken = React.useCallback(
    (token: string) => {
      const input = templateInputRef.current;
      if (!input) return;
      insertTemplateToken(input, templateValue, token);
    },
    [templateValue],
  );

  // What the fields held before a model filled them, to put back.
  const [replaced, setReplaced] = React.useState<{
    scope: ViewCategoryId;
    values: Partial<
      Pick<RenameModel, "folder" | "file" | "season" | "specials">
    >;
  } | null>(null);
  const fillFields = (values: Partial<RenameModel>) => {
    const fill = (input: TemplateField | null, value?: string) => {
      if (input && value !== undefined) {
        updateInputValue(input, value, value.length, value.length, false);
      }
    };
    fill(folderInputRef.current, values.folder);
    fill(seasonFolderInputRef.current, values.season);
    fill(specialsFolderInputRef.current, values.specials);
    fill(templateInputRef.current, values.file);
  };
  // Fill the fields on screen with a ready-made model; nothing is saved.
  const applyModel = (model: RenameModel) => {
    setReplaced({
      scope: activeQualityScopeId,
      values: {
        folder: folderTemplateValue,
        file: templateValue,
        season: seasonFolderTemplateValue,
        specials: specialsFolderTemplateValue,
      },
    });
    fillFields(model);
  };
  const applyFileModel = (file: string) => {
    setReplaced({
      scope: activeQualityScopeId,
      values: { file: templateValue },
    });
    fillFields({ file });
  };
  const models = renameModels(activeQualityScopeId);

  // A file template without the extension token still saves, but only after
  // the person confirms it. The held submit event is replayed on confirm.
  const [pendingNoExtensionSubmit, setPendingNoExtensionSubmit] =
    React.useState<React.FormEvent<HTMLFormElement> | null>(null);
  const handleSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    if (
      renameEnabled &&
      templateValue.trim() &&
      !renameTemplateWritesToken(templateValue, "ext")
    ) {
      event.preventDefault();
      setPendingNoExtensionSubmit(event);
      return;
    }
    // The undo stays: the server may still refuse the save.
    return updateCategoryMediaProfileSettings(event);
  };

  return (
    <>
      <form onSubmit={handleSubmit} className="space-y-[18px]">
        <div className="space-y-2 rounded-[16px] border border-[var(--scry-border)] bg-[var(--scry-surf)] p-5 sm:p-6">
          <Label className="text-sm text-card-foreground">
            {t("settings.renameModelLabel")}
          </Label>
          <Select
            // Choosing a model is an action, so no choice stays selected.
            value=""
            onValueChange={(id) => {
              const model = models.find((candidate) => candidate.id === id);
              if (model) applyModel(model);
            }}
            disabled={mediaSettingsLoading}
          >
            <SelectTrigger id="rename-settings-model" className="w-full">
              <SelectValue placeholder={t("settings.renameModelPlaceholder")} />
            </SelectTrigger>
            <SelectContent>
              {models.map(
                (model) =>
                  model.labelKey && (
                    <SelectItem key={model.id} value={model.id}>
                      {t(model.labelKey)}
                    </SelectItem>
                  ),
              )}
            </SelectContent>
          </Select>
          <p className="text-xs text-muted-foreground">
            {t("settings.renameModelHelp")}
          </p>
          <div className="flex flex-wrap gap-2">
            {models.map(
              (model) =>
                model.server && (
                  <Button
                    key={model.id}
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={mediaSettingsLoading}
                    onClick={() => applyFileModel(model.file)}
                  >
                    {model.server}
                  </Button>
                ),
            )}
          </div>
          {replaced?.scope === activeQualityScopeId ? (
            <Button
              type="button"
              variant="outline"
              size="sm"
              id="rename-settings-model-undo"
              onClick={() => {
                fillFields(replaced.values);
                setReplaced(null);
              }}
            >
              {t("settings.renameModelUndo")}
            </Button>
          ) : null}
        </div>

        <RenameSettingsSection
          icon={Folder}
          title={t("settings.folderRenameSectionTitle")}
        >
          <div className="space-y-3">
            <div className="space-y-2.5">
              <Label className="text-sm text-card-foreground">
                {t("settings.folderTemplateLabel")}
              </Label>
              <TemplateTokenInput
                inputRef={folderInputRef}
                multiline
                value={folderTemplateValue}
                onChange={handleFolderTemplateChange}
                getSuggestions={(value, cursor) =>
                  suggestRenameTokens(
                    value,
                    cursor,
                    FOLDER_TOKEN_DESCRIPTIONS,
                    t,
                  )
                }
                getSegments={(value) => splitFolderTemplateSegments(value)}
                placeholder={t("settings.folderTemplatePlaceholder")}
                disabled={mediaSettingsLoading}
                className={
                  folderTemplateValue.trim()
                    ? folderValidationError
                      ? "border-[var(--scry-danger-border-strong)]"
                      : "border-[var(--scry-accent)]"
                    : undefined
                }
              />
              {folderValidationError ? (
                <p className="text-xs text-[var(--scry-danger-text-soft)]">
                  {folderValidationError}
                </p>
              ) : null}
            </div>

            <TemplateExample value={folderPreview} />

            {!episodicScope && (
              <div className="flex items-center justify-between gap-4 rounded-[10px] border border-[var(--scry-border2)] bg-[var(--scry-card2)] px-3.5 py-3">
                <div>
                  <Label htmlFor="rename-settings-keep-movie-category">
                    {t("settings.keepMovieCategoryLabel")}
                  </Label>
                  <p className="mt-0.5 text-xs text-muted-foreground">
                    {keepMovieCategory === null
                      ? t("settings.keepMovieCategoryUnsupported")
                      : t("settings.keepMovieCategoryHelp", {
                          example: "Sci-Fi/Dune (2021)",
                        })}
                  </p>
                </div>
                <SettingsToggleSwitch
                  id="rename-settings-keep-movie-category"
                  checked={keepMovieCategory === true}
                  disabled={
                    keepMovieCategory === null ||
                    mediaSettingsLoading ||
                    mediaSettingsSaving
                  }
                  ariaLabel={t("settings.keepMovieCategoryLabel")}
                  onChange={onKeepMovieCategoryChange}
                />
              </div>
            )}

            {episodicScope ? (
              <div className="space-y-5 border-t border-[var(--scry-border)] pt-5">
                <div className="flex items-center justify-between gap-4 rounded-[10px] border border-[var(--scry-border2)] bg-[var(--scry-card2)] px-3.5 py-3">
                  <div>
                    <Label className="text-sm text-card-foreground">
                      {t("settings.useSeasonFoldersLabel")}
                    </Label>
                    <p className="mt-0.5 text-xs text-muted-foreground">
                      {t("settings.useSeasonFoldersHelp")}
                    </p>
                  </div>
                  <SettingsToggleSwitch
                    id="rename-settings-use-season-folders-toggle"
                    checked={useSeasonFolders}
                    disabled={mediaSettingsLoading}
                    ariaLabel={
                      useSeasonFolders
                        ? t("label.enabled")
                        : t("label.disabled")
                    }
                    onChange={handleUseSeasonFoldersChange}
                  />
                </div>
                <div className="grid grid-cols-1 gap-5 @xl/facet-page:grid-cols-2">
                  <div className="space-y-3">
                    <div className="space-y-2.5">
                      <Label className="text-sm text-card-foreground">
                        {t("settings.seasonFolderTemplateLabel")}
                      </Label>
                      <TemplateTokenInput
                        inputRef={seasonFolderInputRef}
                        multiline
                        value={seasonFolderTemplateValue}
                        onChange={handleSeasonFolderTemplateChange}
                        getSuggestions={(value, cursor) =>
                          suggestRenameTokens(
                            value,
                            cursor,
                            SEASON_FOLDER_TOKEN_DESCRIPTIONS,
                            t,
                          )
                        }
                        getSegments={(value) =>
                          splitFolderTemplateSegments(
                            value,
                            VALID_SEASON_FOLDER_TOKENS,
                          )
                        }
                        placeholder={t(
                          "settings.seasonFolderTemplatePlaceholder",
                        )}
                        disabled={mediaSettingsLoading}
                        className={
                          seasonFolderTemplateValue.trim()
                            ? seasonFolderValidationError
                              ? "border-[var(--scry-danger-border-strong)]"
                              : "border-[var(--scry-accent)]"
                            : undefined
                        }
                      />
                      {seasonFolderValidationError ? (
                        <p className="text-xs text-[var(--scry-danger-text-soft)]">
                          {seasonFolderValidationError}
                        </p>
                      ) : null}
                    </div>
                    <TemplateExample value={seasonFolderPreview} />
                  </div>

                  <div className="space-y-3">
                    <div className="space-y-2.5">
                      <Label className="text-sm text-card-foreground">
                        {t("settings.specialsFolderTemplateLabel")}
                      </Label>
                      <TemplateTokenInput
                        inputRef={specialsFolderInputRef}
                        multiline
                        value={specialsFolderTemplateValue}
                        onChange={handleSpecialsFolderTemplateChange}
                        getSuggestions={(value, cursor) =>
                          suggestRenameTokens(
                            value,
                            cursor,
                            SEASON_FOLDER_TOKEN_DESCRIPTIONS,
                            t,
                          )
                        }
                        getSegments={(value) =>
                          splitFolderTemplateSegments(
                            value,
                            VALID_SEASON_FOLDER_TOKENS,
                          )
                        }
                        placeholder={t(
                          "settings.specialsFolderTemplatePlaceholder",
                        )}
                        disabled={mediaSettingsLoading}
                        className={
                          specialsFolderTemplateValue.trim()
                            ? specialsFolderValidationError
                              ? "border-[var(--scry-danger-border-strong)]"
                              : "border-[var(--scry-accent)]"
                            : undefined
                        }
                      />
                      {specialsFolderValidationError ? (
                        <p className="text-xs text-[var(--scry-danger-text-soft)]">
                          {specialsFolderValidationError}
                        </p>
                      ) : null}
                    </div>
                    <TemplateExample value={specialsFolderPreview} />
                  </div>
                </div>
              </div>
            ) : null}
          </div>
        </RenameSettingsSection>

        <RenameSettingsSection
          icon={FileText}
          title={t("settings.renameSectionTitle")}
          action={
            <SettingsToggleSwitch
              id="rename-settings-enabled-toggle"
              checked={renameEnabled}
              disabled={mediaSettingsLoading}
              ariaLabel={
                renameEnabled ? t("label.enabled") : t("label.disabled")
              }
              onChange={handleRenameEnabledChange}
            />
          }
        >
          <div className="space-y-2">
            <Label htmlFor="rename-settings-title-language-order">
              {t("settings.titleNamingLanguageOrder")}
            </Label>
            <Select
              value={(
                titleNamingLanguageOrder ?? TITLE_NAMING_LANGUAGE_ORDERS[0]
              ).join(",")}
              onValueChange={(value) => {
                const order = TITLE_NAMING_LANGUAGE_ORDERS.find(
                  (option) => option.join(",") === value,
                );
                if (order) onTitleNamingLanguageOrderChange([...order]);
              }}
              disabled={mediaSettingsLoading || mediaSettingsSaving}
            >
              <SelectTrigger
                id="rename-settings-title-language-order"
                className="w-full"
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {TITLE_NAMING_LANGUAGE_ORDERS.map((order) => (
                  <SelectItem key={order.join(",")} value={order.join(",")}>
                    {order
                      .map((language) =>
                        t(TITLE_NAMING_LANGUAGE_LABELS[language]),
                      )
                      .join(" → ")}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <div className="space-y-2">
            <Label htmlFor="rename-settings-colon-replacement">
              {t("settings.colonReplacementLabel")}
            </Label>
            <Select
              value={colonReplacement}
              onValueChange={(value) => {
                if (
                  value === "REMOVE" ||
                  value === "SMART_DASH" ||
                  value === "DASH"
                ) {
                  onColonReplacementChange(value);
                }
              }}
              disabled={mediaSettingsLoading || mediaSettingsSaving}
            >
              <SelectTrigger
                id="rename-settings-colon-replacement"
                className="w-full"
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="REMOVE">
                  {t("settings.colonReplacementRemove")}
                </SelectItem>
                <SelectItem value="SMART_DASH">
                  {t("settings.colonReplacementSmartDash")}
                </SelectItem>
                <SelectItem value="DASH">
                  {t("settings.colonReplacementDash")}
                </SelectItem>
              </SelectContent>
            </Select>
          </div>
          {renameEnabled ? (
            <div className="space-y-5">
              <div className="space-y-3">
                <div className="space-y-2.5">
                  <Label className="text-sm text-card-foreground">
                    {t("settings.renameTemplateLabel")}
                  </Label>
                  <TemplateTokenInput
                    id="rename-settings-template-input"
                    inputRef={templateInputRef}
                    multiline
                    value={templateValue}
                    onChange={handleRenameTemplateChange}
                    getSuggestions={(value, cursor) =>
                      suggestRenameTokens(
                        value,
                        cursor,
                        renameTokenDescriptions,
                        t,
                      )
                    }
                    getSegments={(value) =>
                      splitRenameInputSegments(value, activeQualityScopeId)
                    }
                    placeholder={t("settings.renameTemplatePlaceholder")}
                    disabled={mediaSettingsLoading}
                    className={
                      templateValue.trim()
                        ? renameValidationError
                          ? "border-[var(--scry-danger-border-strong)]"
                          : "border-[var(--scry-accent)]"
                        : undefined
                    }
                  />
                  {renameValidationError ? (
                    <p
                      id="rename-settings-validation-message"
                      className="text-xs text-[var(--scry-danger-text-soft)]"
                    >
                      {renameValidationError}
                    </p>
                  ) : null}
                </div>

                <TemplateExample
                  value={renamePreview}
                  outputId="rename-settings-preview-output"
                />
              </div>

              <div className="rounded-[12px] border border-[var(--scry-border)] bg-[var(--scry-card2)] p-4">
                <div className="grid grid-cols-1 gap-4 @xl/facet-page:grid-cols-2">
                  <label className="space-y-2">
                    <Label className="text-sm text-card-foreground">
                      {t("settings.renameCollisionPolicyLabel")}
                    </Label>
                    <Select
                      value={
                        categoryRenameCollisionPolicies[activeQualityScopeId]
                      }
                      onValueChange={handleRenameCollisionPolicyChange}
                      disabled={mediaSettingsLoading}
                    >
                      <SelectTrigger className="w-full">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        {RENAME_COLLISION_POLICY_OPTIONS.map((option) => (
                          <SelectItem key={option.value} value={option.value}>
                            {t(option.label)}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </label>
                  <label className="space-y-2">
                    <Label className="text-sm text-card-foreground">
                      {t("settings.renameMissingMetadataPolicyLabel")}
                    </Label>
                    <Select
                      value={
                        categoryRenameMissingMetadataPolicies[
                          activeQualityScopeId
                        ]
                      }
                      onValueChange={handleRenameMissingMetadataPolicyChange}
                      disabled={mediaSettingsLoading}
                    >
                      <SelectTrigger className="w-full">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        {RENAME_MISSING_METADATA_POLICY_OPTIONS.map(
                          (option) => (
                            <SelectItem key={option.value} value={option.value}>
                              {t(option.label)}
                            </SelectItem>
                          ),
                        )}
                      </SelectContent>
                    </Select>
                  </label>
                </div>
              </div>
            </div>
          ) : null}
        </RenameSettingsSection>

        <div className="flex justify-end">
          <Button
            id="rename-settings-save"
            type="submit"
            disabled={
              mediaSettingsSaving ||
              folderValidationError !== null ||
              seasonFolderValidationError !== null ||
              specialsFolderValidationError !== null ||
              renameValidationError !== null
            }
          >
            <Save className="mr-1.5 h-4 w-4" />
            {mediaSettingsSaving ? t("label.saving") : t("label.save")}
          </Button>
        </div>
      </form>
      <ConfirmDialog
        open={pendingNoExtensionSubmit !== null}
        title={t("settings.renameTemplateNoExtensionTitle")}
        description={t("settings.renameTemplateNoExtensionDescription")}
        confirmLabel={t("settings.renameTemplateNoExtensionConfirm")}
        cancelLabel={t("label.cancel")}
        contentId="rename-settings-no-extension-dialog"
        confirmButtonId="rename-settings-no-extension-confirm"
        cancelButtonId="rename-settings-no-extension-cancel"
        confirmButtonVariant="default"
        onConfirm={() => {
          const event = pendingNoExtensionSubmit;
          setPendingNoExtensionSubmit(null);
          if (event) {
            return updateCategoryMediaProfileSettings(event);
          }
        }}
        onCancel={() => setPendingNoExtensionSubmit(null)}
      />
      {referenceSlot
        ? createPortal(
            <RenameReferencePanel
              groups={referenceGroups}
              onFolderTokenClick={insertFolderToken}
              onRenameTokenClick={insertToken}
              t={t}
            />,
            referenceSlot,
          )
        : null}
    </>
  );
}
