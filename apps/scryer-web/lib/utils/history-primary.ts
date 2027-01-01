import { historyHoverData, historyHoverString } from "./history-hover.ts";
import { redactHistoryApiKeys } from "./history-redaction.ts";
import type { TitleHistoryEvent } from "../types/title-history.ts";
import type { PrimaryFileChange } from "../types/titles.ts";

export function automaticPrimaryChange(
  event: Pick<
    TitleHistoryEvent,
    "eventType" | "titleId" | "dataJson" | "sourcePath" | "destPath"
  >,
): {
  previous: string | null;
  selected: string;
  undo: PrimaryFileChange | null;
} | null {
  if (event.eventType !== "primary_file_changed") return null;
  const payload = historyHoverData(event.dataJson);
  const data = historyHoverData(payload?.data);
  // Clearing a pin is also manual=false. Only an explicit promotion can be undone.
  if (data?.automatic !== true || data.manual !== false) return null;
  const fileId = historyHoverString(data, "file_id");
  if (!fileId) return null;
  const previousIds = data.previous_file_ids;
  const before =
    Array.isArray(previousIds) &&
    previousIds.length === 1 &&
    typeof previousIds[0] === "string" &&
    previousIds[0].trim()
      ? previousIds[0]
      : null;
  const episodes = data.episode_ids;
  let undo: PrimaryFileChange | null = null;
  if (event.titleId && before && before !== fileId && Array.isArray(episodes)) {
    if (episodes.length === 0) {
      undo = { fileId: before, action: "set" };
    } else if (
      episodes.length === 1 &&
      typeof episodes[0] === "string" &&
      episodes[0].trim()
    ) {
      undo = { fileId: before, action: "set", episodeId: episodes[0] };
    }
  }
  const previous =
    event.sourcePath ?? historyHoverString(data, "previous_path") ?? before;
  const selected =
    event.destPath ?? historyHoverString(data, "selected_path") ?? fileId;
  return {
    previous: previous ? redactHistoryApiKeys(previous) : null,
    selected: redactHistoryApiKeys(selected),
    undo,
  };
}
