import type { ViewCategoryId } from "@/components/views/media-content/indexer-category-picker";

/** A ready-made set of naming templates. Choosing one only fills the form. */
export type RenameModel = {
  id: string;
  labelKey?: string;
  server?: "Jellyfin" | "Plex" | "Kodi" | "Emby";
  folder: string;
  file: string;
  season?: string;
  specials?: string;
};

// The quality profile block is empty for the main profile; a library keeping an
// added profile's files beside the main ones refuses a template without it.
const DETAILED_FOLDER =
  "{title_without_year}{?year: ({year})}{?tmdb_id: [tmdbid-{tmdb_id}]}";

const DETAILED_MOVIE_FILE = `${DETAILED_FOLDER} - {[quality_label, bitrate]} {[edition]} {[streaming_service.source_label]} {[dynamic_range_label]} {[audio_label, video_codec_label, audio_codec]} {[quality_profile]}.{ext}`;

const detailedEpisodeFile = (audioLabel: "audio_label" | "dual_audio_label") =>
  `{title_without_year}{?year: ({year})} {episode_code} - {[quality_label, bitrate]} {[streaming_service.source_label]} {[dynamic_range_label]} {[${audioLabel}, video_codec_label, audio_codec audio_channels]} {[quality_profile]}.{ext}`;

// The defaults a new installation starts with, as the server defines them.
const DEFAULT_FILE: Record<ViewCategoryId, string> = {
  MOVIE:
    "{title} ({year}) - {quality}{?quality_profile: - {quality_profile}}.{ext}",
  SERIES:
    "{title} - S{season:2}E{episode:2} - {quality}{?quality_profile: - {quality_profile}}.{ext}",
  ANIME:
    "{title} - S{season_order:2}E{episode:2}{?absolute_episode: ({absolute_episode})}{?episode_title: - {episode_title|truncate:64}} - {quality}{?quality_profile: - {quality_profile}}.{ext}",
};

export function renameModels(scopeId: ViewCategoryId): RenameModel[] {
  const episodic = scopeId !== "MOVIE";
  const movie = "{title_with_year}";
  const episodeTitle = "{?episode_title: - {episode_title}}";
  const profileAndExtension = "{?quality_profile: - {quality_profile}}.{ext}";
  const serverModel = (
    id: string,
    server: NonNullable<RenameModel["server"]>,
    episode: string,
  ): RenameModel => ({
    id,
    server,
    folder: movie,
    file: (episodic ? episode + episodeTitle : movie) + profileAndExtension,
    ...(episodic && { season: "Season {season}", specials: "Specials" }),
  });
  return [
    {
      id: "detailed",
      labelKey: "settings.renameModelDetailed",
      server: "Jellyfin",
      folder: DETAILED_FOLDER,
      file: episodic
        ? detailedEpisodeFile(
            scopeId === "ANIME" ? "dual_audio_label" : "audio_label",
          )
        : DETAILED_MOVIE_FILE,
      ...(episodic && {
        season: "Temporada {season:2}{?season_name: - {season_name}}",
        specials: "Temporada 00",
      }),
    },
    {
      id: "default",
      labelKey: "settings.renameModelDefault",
      folder: "{title} ({year})",
      file: DEFAULT_FILE[scopeId],
      ...(episodic && { season: "Season {season}", specials: "Specials" }),
    },
    serverModel("plex", "Plex", "{title_with_year} - {episode_code}"),
    serverModel("kodi", "Kodi", "{title_without_year} {episode_code}"),
    serverModel("emby", "Emby", "{title_without_year} - {episode_code}"),
  ];
}
