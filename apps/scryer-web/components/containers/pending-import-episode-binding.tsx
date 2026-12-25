import * as React from "react";
import { ChevronDown } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible";
import { useTranslate } from "@/lib/context/translate-context";
import type {
  PendingImportBindingEpisode,
  PendingImportBindingPreview,
  PendingImportItem,
} from "@/lib/types";
import { LoadingMark } from "@/components/common/loading-mark";

export type PendingImportEpisodeBindingProps = {
  item: PendingImportItem;
  isBusy: boolean;
  isResolving: boolean;
  bindingLoading: boolean;
  bindingError: string | null;
  bindingPreview: PendingImportBindingPreview | null;
  bindingGroups: [string, PendingImportBindingEpisode[]][];
  expandedBindingSeasonKeys: string[];
  selectedEpisodeIds: string[];
  formatBindingEpisodeDisplay: (episode: PendingImportBindingEpisode) => {
    key: string | null;
    label: string;
    showSeparateLabel: boolean;
  };
  onBind: () => void;
  onToggleEpisodeSelection: (episodeId: string, checked: boolean) => void;
  onSetSelectedEpisodeIds: React.Dispatch<React.SetStateAction<string[]>>;
  onSetExpandedBindingSeasonKeys: React.Dispatch<
    React.SetStateAction<string[]>
  >;
};

/** Episode picker that binds one title-bound pending import. */
export function PendingImportEpisodeBinding({
  item,
  isBusy,
  isResolving,
  bindingLoading,
  bindingError,
  bindingPreview,
  bindingGroups,
  expandedBindingSeasonKeys,
  selectedEpisodeIds,
  formatBindingEpisodeDisplay,
  onBind,
  onToggleEpisodeSelection,
  onSetSelectedEpisodeIds,
  onSetExpandedBindingSeasonKeys,
}: PendingImportEpisodeBindingProps) {
  const t = useTranslate();

  return (
    <>
      {bindingLoading ? (
        <div className="flex items-center gap-2 text-sm text-muted-foreground">
          <LoadingMark className="h-4 w-4" />
          {t("pendingImports.loadingEpisodeBindings")}
        </div>
      ) : null}
      {bindingError ? (
        <div className="text-sm text-destructive">{bindingError}</div>
      ) : null}
      {bindingPreview ? (
        <div className="space-y-4">
          <div className="space-y-1">
            <div className="text-sm font-medium text-foreground">
              {bindingPreview.title.name}
            </div>
            <div className="text-xs text-muted-foreground">
              {bindingPreview.file.fileName}
            </div>
            <div className="text-xs text-muted-foreground">
              {t("pendingImports.parsedHints")}
              {bindingPreview.file.parsedSeason != null
                ? t("pendingImports.parsedHintSeason", {
                    season: bindingPreview.file.parsedSeason,
                  })
                : ""}
              {bindingPreview.file.parsedEpisodes.length > 0
                ? t("pendingImports.parsedHintEpisodes", {
                    episodes: bindingPreview.file.parsedEpisodes.join(", "),
                  })
                : ""}
              {bindingPreview.file.parsedAbsoluteNumbers.length > 0
                ? t("pendingImports.parsedHintAbsolute", {
                    absolute:
                      bindingPreview.file.parsedAbsoluteNumbers.join(", "),
                  })
                : ""}
            </div>
          </div>

          <div className="flex flex-wrap gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={isBusy}
              onClick={() => {
                const suggestedEpisodeIds =
                  bindingPreview.file.suggestedEpisodeIds;
                onSetSelectedEpisodeIds(suggestedEpisodeIds);
                onSetExpandedBindingSeasonKeys(
                  bindingSeasonKeysForSelection(
                    bindingPreview.availableEpisodes,
                    suggestedEpisodeIds,
                  ),
                );
              }}
            >
              {t("pendingImports.useSuggested")}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={isBusy}
              onClick={() => {
                onSetSelectedEpisodeIds([]);
                onSetExpandedBindingSeasonKeys([]);
              }}
            >
              {t("label.clear")}
            </Button>
          </div>

          <div className="space-y-4">
            {bindingGroups.map(([seasonKey, episodes]) => {
              const seasonOpen = expandedBindingSeasonKeys.includes(seasonKey);
              return (
                <Collapsible
                  key={seasonKey}
                  open={seasonOpen}
                  onOpenChange={(open) =>
                    onSetExpandedBindingSeasonKeys((current) =>
                      open
                        ? current.includes(seasonKey)
                          ? current
                          : [...current, seasonKey]
                        : current.filter((key) => key !== seasonKey),
                    )
                  }
                  className="space-y-2"
                >
                  <div className="flex items-center justify-between gap-3">
                    <CollapsibleTrigger asChild>
                      <button
                        type="button"
                        className="flex min-w-0 items-center gap-2 text-left text-sm font-medium text-foreground"
                      >
                        <ChevronDown
                          className={`h-4 w-4 shrink-0 transition-transform ${
                            seasonOpen ? "rotate-0" : "-rotate-90"
                          }`}
                        />
                        <span>
                          {seasonKey === "specials"
                            ? t("pendingImports.specials")
                            : t("pendingImports.seasonNumber", {
                                number: seasonKey,
                              })}
                        </span>
                      </button>
                    </CollapsibleTrigger>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      disabled={isBusy}
                      onClick={() => {
                        onSetSelectedEpisodeIds((current) => {
                          const next = new Set(current);
                          for (const episode of episodes) {
                            next.add(episode.id);
                          }
                          return Array.from(next);
                        });
                        onSetExpandedBindingSeasonKeys((current) =>
                          current.includes(seasonKey)
                            ? current
                            : [...current, seasonKey],
                        );
                      }}
                    >
                      {t("pendingImports.selectSeason")}
                    </Button>
                  </div>
                  <CollapsibleContent>
                    <div className="space-y-2 rounded-md border border-border/70 p-3">
                      {episodes.map((episode) => {
                        const episodeDisplay =
                          formatBindingEpisodeDisplay(episode);
                        return (
                          <label
                            key={episode.id}
                            className="flex items-start gap-3 text-sm text-foreground"
                          >
                            <Checkbox
                              checked={selectedEpisodeIds.includes(episode.id)}
                              onCheckedChange={(checked) =>
                                onToggleEpisodeSelection(
                                  episode.id,
                                  Boolean(checked),
                                )
                              }
                              disabled={isBusy}
                            />
                            <span className="min-w-0">
                              {episodeDisplay.showSeparateLabel ? (
                                <>
                                  <span className="font-medium">
                                    {episodeDisplay.key}
                                  </span>
                                  <span className="ml-2 text-muted-foreground">
                                    {episodeDisplay.label}
                                  </span>
                                </>
                              ) : (
                                <span>
                                  {episodeDisplay.key ?? episodeDisplay.label}
                                </span>
                              )}
                            </span>
                          </label>
                        );
                      })}
                    </div>
                  </CollapsibleContent>
                </Collapsible>
              );
            })}
          </div>

          <div className="flex justify-end">
            <Button
              type="button"
              id={`pending-import-bind-selected-${item.id}`}
              disabled={isBusy || selectedEpisodeIds.length === 0}
              onClick={() => void onBind()}
            >
              {isResolving ? <LoadingMark className="mr-2 h-4 w-4" /> : null}
              {t("pendingImports.bindSelectedEpisodes")}
            </Button>
          </div>
        </div>
      ) : null}
    </>
  );
}

export function bindingSeasonKeyForEpisode(
  episode: PendingImportBindingEpisode,
): string {
  return episode.seasonNumber?.trim() || "specials";
}

export function bindingSeasonKeysForSelection(
  episodes: PendingImportBindingEpisode[],
  selectedEpisodeIds: string[],
): string[] {
  if (selectedEpisodeIds.length === 0) {
    return [];
  }

  const selectedIds = new Set(selectedEpisodeIds);
  const expandedKeys = new Set<string>();
  for (const episode of episodes) {
    if (selectedIds.has(episode.id)) {
      expandedKeys.add(bindingSeasonKeyForEpisode(episode));
    }
  }
  return Array.from(expandedKeys);
}
