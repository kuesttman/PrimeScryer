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
      undo = { fileId: before, expectedPrimaryFileId: fileId, action: "set" };
    } else if (
      episodes.length === 1 &&
      typeof episodes[0] === "string" &&
      episodes[0].trim()
    ) {
      undo = {
        fileId: before,
        expectedPrimaryFileId: fileId,
        action: "set",
        episodeId: episodes[0],
      };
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

type HistoryRow = Pick<
  TitleHistoryEvent,
  "id" | "eventType" | "titleId" | "dataJson" | "occurredAt"
>;

function replacedFileRemoved(data: Record<string, unknown>): boolean {
  return (
    Array.isArray(data.media_updates) &&
    data.media_updates.some((update) =>
      ["deleted", "modified"].includes(
        historyHoverString(historyHoverData(update), "update_type") ?? "",
      ),
    )
  );
}

// A page can prove that a particular file lost its role, but another
// promotion on the same title might belong to a different quality profile.
// Only use explicit file ids. The server rechecks even a partial history.
export function primaryUndoBlocks(events: HistoryRow[]) {
  const blocked = new Map<string, string>();
  const missing = new Map<string, boolean>();
  const demoted = new Map<string, boolean>();
  const rows = events.filter((row) =>
    [
      "primary_file_changed",
      "file_deleted",
      "file_recycled",
      "file_restored",
      "file_upgraded",
    ].includes(row.eventType),
  );
  rows.sort((a, b) => Date.parse(b.occurredAt) - Date.parse(a.occurredAt));
  for (const row of rows) {
    if (!row.titleId) continue;
    const data = historyHoverData(historyHoverData(row.dataJson)?.data);
    const file = historyHoverString(
      data,
      row.eventType === "file_upgraded" ? "previous_file_id" : "file_id",
    );
    if (!data || !file) continue;
    const key = (id: string) => JSON.stringify([row.titleId, id]);
    const episodes = data.episode_ids;
    if (row.eventType === "file_upgraded") {
      // The replacement took the role. A library may keep the replaced file,
      // and then no update says that its path was deleted or overwritten.
      const scopes =
        Array.isArray(episodes) && episodes.length ? episodes : [null];
      for (const episode of scopes) {
        const scope = JSON.stringify([row.titleId, file, episode]);
        if (!demoted.has(scope)) demoted.set(scope, true);
      }
      if (!replacedFileRemoved(data)) continue;
    }
    if (row.eventType !== "primary_file_changed") {
      if (!missing.has(key(file)))
        missing.set(key(file), row.eventType !== "file_restored");
      continue;
    }
    const previous = data.previous_file_ids;
    if (
      !Array.isArray(episodes) ||
      episodes.length > 1 ||
      !Array.isArray(previous)
    )
      continue;
    const scope = (id: string) =>
      JSON.stringify([row.titleId, id, episodes[0] ?? null]);
    if (
      data.automatic === true &&
      previous.length === 1 &&
      typeof previous[0] === "string"
    ) {
      if (missing.get(key(previous[0]))) {
        blocked.set(row.id, "error.reason.CATALOG_PRIMARY_UNDO_FILE_MISSING");
      } else if (missing.get(key(file)) || demoted.get(scope(file))) {
        blocked.set(row.id, "error.reason.CATALOG_PRIMARY_UNDO_STALE");
      }
    }
    if (data.manual !== true && data.automatic !== true) continue;
    if (!demoted.has(scope(file))) demoted.set(scope(file), false);
    for (const old of previous) {
      if (typeof old === "string" && !demoted.has(scope(old)))
        demoted.set(scope(old), true);
    }
  }
  return blocked;
}
