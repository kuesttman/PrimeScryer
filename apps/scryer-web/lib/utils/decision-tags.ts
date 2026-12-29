export type DecisionTagTone =
  | "neutral"
  | "positive"
  | "warning"
  | "negative"
  | "info"
  | "accent"
  | "outline";

export type DecisionTagSymbol =
  | "alert"
  | "audio"
  | "block"
  | "bolt"
  | "dash"
  | "file"
  | "film"
  | "folder"
  | "link"
  | "move"
  | "pencil"
  | "question"
  | "screen"
  | "subtitles"
  | "sun";

type DecisionTagDefinition = {
  key: string | null;
  tone: DecisionTagTone;
  symbol: DecisionTagSymbol;
};

const DECISION_TAGS: Readonly<Record<string, DecisionTagDefinition>> = {
  NEW_TITLE: {
    key: "intake.decision.newTitle",
    tone: "positive",
    symbol: "film",
  },
  NEW_SEASON: {
    key: "intake.decision.newSeason",
    tone: "positive",
    symbol: "folder",
  },
  NEW_EPISODE: {
    key: "intake.decision.newEpisode",
    tone: "positive",
    symbol: "screen",
  },
  ADDITIONAL_VERSION: {
    key: "intake.decision.additionalVersion",
    tone: "info",
    symbol: "file",
  },
  IDENTICAL: {
    key: "intake.decision.identical",
    tone: "warning",
    symbol: "link",
  },
  ALREADY_PRESENT: {
    key: "intake.decision.alreadyPresent",
    tone: "neutral",
    symbol: "dash",
  },
  KEEP: { key: "intake.decision.keep", tone: "neutral", symbol: "block" },
  COLLISION: { key: "rename.tag.collision", tone: "warning", symbol: "alert" },
  BLOCKED: { key: "rename.tag.blocked", tone: "negative", symbol: "block" },
  RENAME_ONLY: { key: "rename.tag.rename", tone: "info", symbol: "pencil" },
  MOVE_FOLDER: { key: "rename.tag.move", tone: "accent", symbol: "folder" },
  MOVE_AND_RENAME: {
    key: "rename.tag.moveRename",
    tone: "accent",
    symbol: "move",
  },
  COMPANION: { key: "rename.tag.companion", tone: "info", symbol: "link" },
  UNCHANGED: { key: "rename.tag.unchanged", tone: "neutral", symbol: "dash" },
  DUAL: { key: "rename.tag.dual", tone: "positive", symbol: "audio" },
  MULTI: { key: "rename.tag.multi", tone: "positive", symbol: "audio" },
  LEG: { key: "rename.tag.leg", tone: "info", symbol: "subtitles" },
  PORTUGUESE_AUDIO: {
    key: "rename.tag.portuguese",
    tone: "positive",
    symbol: "audio",
  },
  EPISODE_MERGE_FOLD: {
    key: "episodeMerge.toMerge",
    tone: "positive",
    symbol: "link",
  },
  UNPROVEN: { key: "rename.tag.unproven", tone: "neutral", symbol: "question" },
};

export function decisionTagForCode(code: string): DecisionTagDefinition {
  return Object.hasOwn(DECISION_TAGS, code)
    ? DECISION_TAGS[code]
    : { key: null, tone: "neutral", symbol: "question" };
}
