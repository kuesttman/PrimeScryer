import { useEffect, useRef, useState, type ReactNode } from "react";
import { ClipboardList, Download, Loader2, RefreshCw } from "lucide-react";
import { useQuery, type CombinedError } from "urql";

import { LibraryMultiSelect } from "@/components/common/library-multi-select";
import { Button } from "@/components/ui/button";
import { WantedPage } from "@/components/views/wanted-view";
import { useTranslate } from "@/lib/context/translate-context";
import { useFacets } from "@/lib/facets/use-facets";
import {
  hasGraphQlErrorReason,
  userFacingGraphQlErrorMessage,
} from "@/lib/graphql/error-message";
import {
  missingInventoryTitlesQuery,
  missingInventoryTotalsQuery,
  missingInventorySeasonsQuery,
  missingInventoryEpisodesQuery,
  missingInventoryLibrariesQuery,
} from "@/lib/graphql/missing-inventory";
import { scryerFetch } from "@/lib/graphql/urql-client";
import { getAuthToken } from "@/lib/hooks/use-auth";
import { buildAppUrl } from "@/lib/runtime-config";
import type { Facet, LibraryRecord } from "@/lib/types/titles";
import { missingInventoryExportErrorMessage } from "@/lib/utils/missing-inventory-export-error";
import { saveDownloadFromRequest } from "@/lib/utils/save-download-response";

const GAP_OPTIONS = {
  ANY_GAP: "missingInventory.anyGap",
  WHOLE_SEASON_MISSING: "missingInventory.wholeSeasons",
  EXACTLY_ONE_EPISODE_MISSING: "missingInventory.singleGap",
} as const;

type InventoryFilter = {
  facets: Facet[];
  libraryIds: string[];
  gap: keyof typeof GAP_OPTIONS;
};
type Counts = { movies: number; episodes: number; wholeSeasons: number };
type InventoryTitle = {
  id: string;
  libraryId: string;
  name: string;
  year: number | null;
  facet: Facet;
  counts: Counts;
};
type InventorySeason = {
  id: string;
  collectionType: "ARC" | "SEASON" | "SPECIALS" | "MOVIE";
  number: string;
  label: string | null;
  eligibleEpisodes: number;
  missingEpisodes: number;
  wholeSeasonMissing: boolean;
};
type InventoryEpisode = {
  id: string;
  number: string | null;
  absoluteNumber: string | null;
  label: string | null;
  name: string | null;
};
type InventoryLibrary = Pick<LibraryRecord, "id" | "name" | "facet">;
type InventoryPage<T> = {
  items: T[];
  pageInfo: { endCursor: string | null; hasNextPage: boolean };
};

function InventoryError({ error }: { error: CombinedError }) {
  const t = useTranslate();
  return (
    <p role="alert" className="text-sm text-destructive">
      {hasGraphQlErrorReason(error, "LIBRARY_ACCESS_DENIED", "UNAUTHORIZED")
        ? t("status.permissionDenied")
        : userFacingGraphQlErrorMessage(error, t("status.failedToLoad"), t)}
    </p>
  );
}

function InventoryRows<T extends { id: string }>({
  query,
  variables,
  render,
  onPageLoaded,
}: {
  query: string;
  variables: Record<string, unknown>;
  render: (item: T) => ReactNode;
  onPageLoaded?: (loaded: true) => void;
}) {
  const t = useTranslate();
  const [cursors, setCursors] = useState<(string | null)[]>([null]);
  const [result, reexecute] = useQuery<{ page: InventoryPage<T> }>({
    query,
    variables: { ...variables, after: cursors.at(-1) },
    requestPolicy: "network-only",
  });

  const page = result.data?.page;
  const loaded = !!page && !result.fetching && !result.error;
  useEffect(() => {
    if (loaded) onPageLoaded?.(true);
  }, [loaded, onPageLoaded]);

  if (result.fetching) {
    return <p role="status">{t("label.loading")}</p>;
  }
  if (result.error) {
    return (
      <div className="space-y-2">
        <InventoryError error={result.error} />
        <Button variant="secondary" size="sm" onClick={() => reexecute()}>
          {t("label.refresh")}
        </Button>
        {cursors.length > 1 && (
          <Button variant="ghost" size="sm" onClick={() => setCursors([null])}>
            {t("missingInventory.firstPage")}
          </Button>
        )}
      </div>
    );
  }
  if (!page) return null;
  const next = page.pageInfo.hasNextPage ? page.pageInfo.endCursor : null;
  return (
    <>
      {page.items.length ? (
        <ul className="divide-y divide-border">
          {page.items.map((item) => (
            <li key={item.id} className="py-2">
              {render(item)}
            </li>
          ))}
        </ul>
      ) : (
        <p className="py-6 text-center text-muted-foreground">
          {t("missingInventory.empty")}
        </p>
      )}
      {(cursors.length > 1 || next) && (
        <div className="mt-2 flex gap-2">
          <Button
            variant="secondary"
            size="sm"
            disabled={cursors.length < 2}
            onClick={() => setCursors(cursors.slice(0, -1))}
          >
            {t("mediaIssue.previousPage")}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            disabled={!next}
            onClick={() => next && setCursors([...cursors, next])}
          >
            {t("mediaIssue.nextPage")}
          </Button>
        </div>
      )}
    </>
  );
}

function InventoryCounts({ counts }: { counts: Counts & { titles?: number } }) {
  const t = useTranslate();
  return (
    <dl className="flex flex-wrap gap-x-4 gap-y-1 text-sm text-muted-foreground">
      {counts.titles !== undefined && (
        <div className="flex gap-1">
          <dt>{t("missingInventory.titles")}</dt>
          <dd>{counts.titles}</dd>
        </div>
      )}
      <div className="flex gap-1">
        <dt>{t("label.movies")}</dt>
        <dd>{counts.movies}</dd>
      </div>
      <div className="flex gap-1">
        <dt>{t("title.table.episodes")}</dt>
        <dd>{counts.episodes}</dd>
      </div>
      <div className="flex gap-1">
        <dt>{t("missingInventory.wholeSeasons")}</dt>
        <dd>{counts.wholeSeasons}</dd>
      </div>
    </dl>
  );
}

function InventoryTotals({ filter }: { filter: InventoryFilter }) {
  const t = useTranslate();
  const [result] = useQuery<{
    missingLibraryTitles: { totals: Counts & { titles: number } };
  }>({
    query: missingInventoryTotalsQuery,
    variables: { filter },
    requestPolicy: "network-only",
  });
  if (result.fetching) {
    return <p role="status">{t("label.loading")}</p>;
  }
  if (
    result.error &&
    !hasGraphQlErrorReason(
      result.error,
      "LIBRARY_ACCESS_DENIED",
      "UNAUTHORIZED",
    )
  ) {
    return <InventoryError error={result.error} />;
  }
  const totals = result.data?.missingLibraryTitles.totals;
  return totals && <InventoryCounts counts={totals} />;
}

function InventoryDisclosure({
  label,
  children,
}: {
  label: ReactNode;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  return (
    <details onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary className="cursor-pointer rounded-sm px-2 py-1 hover:bg-muted">
        {label}
      </summary>
      {open && (
        <div className="ms-4 border-s border-border px-3">{children}</div>
      )}
    </details>
  );
}

function SeasonItem({
  titleId,
  season,
  facets,
}: {
  titleId: string;
  season: InventorySeason;
  facets: Facet[];
}) {
  const t = useTranslate();
  const number = {
    ARC: t("missingInventory.arc", { number: season.number }),
    SEASON: t("title.seasonNumber", { number: season.number }),
    SPECIALS: t("title.specials"),
    MOVIE: t("search.facetMovie"),
  }[season.collectionType];
  return (
    <InventoryDisclosure
      label={
        <>
          <span className="font-medium">
            {number}
            {season.label && ` · ${season.label}`}
          </span>
          <span className="ms-2 text-sm text-muted-foreground">
            {season.wholeSeasonMissing
              ? t("missingInventory.wholeSeasons")
              : t("title.table.episodes")}{" "}
            {season.missingEpisodes}/{season.eligibleEpisodes}
          </span>
        </>
      }
    >
      <InventoryRows<InventoryEpisode>
        query={missingInventoryEpisodesQuery}
        variables={{ titleId, collectionId: season.id, facets }}
        render={(episode) => {
          const number = episode.number ?? episode.absoluteNumber;
          const name = episode.name ?? episode.label;
          return (
            <span>
              {number
                ? t("pendingImports.episodeNumberLabel", { number })
                : t("episode.numberLabel")}
              {name && ` · ${name}`}
            </span>
          );
        }}
      />
    </InventoryDisclosure>
  );
}

function TitleItem({
  item,
  libraryName,
  filter,
}: {
  item: InventoryTitle;
  libraryName: string;
  filter: InventoryFilter;
}) {
  const label = (
    <>
      <span className="font-medium">
        {item.name}
        {item.year && ` (${item.year})`}
      </span>
      <span className="ms-2 text-sm text-muted-foreground">{libraryName}</span>
    </>
  );
  return (
    <>
      {item.facet === "MOVIE" ? (
        <div className="px-2 py-1">{label}</div>
      ) : (
        <InventoryDisclosure label={label}>
          <InventoryRows<InventorySeason>
            query={missingInventorySeasonsQuery}
            variables={{ titleId: item.id, filter }}
            render={(season) => (
              <SeasonItem
                titleId={item.id}
                season={season}
                facets={filter.facets}
              />
            )}
          />
        </InventoryDisclosure>
      )}
      <div className="px-2">
        <InventoryCounts counts={item.counts} />
      </div>
    </>
  );
}

function InventoryResults({
  filter,
  libraryNames,
}: {
  filter: InventoryFilter;
  libraryNames: Map<string, string>;
}) {
  const [pageLoaded, setPageLoaded] = useState(false);
  return (
    <div className="space-y-3">
      {pageLoaded && <InventoryTotals filter={filter} />}
      <InventoryRows<InventoryTitle>
        query={missingInventoryTitlesQuery}
        variables={{ filter }}
        onPageLoaded={setPageLoaded}
        render={(item) => (
          <TitleItem
            item={item}
            filter={filter}
            libraryName={libraryNames.get(item.libraryId) ?? item.libraryId}
          />
        )}
      />
    </div>
  );
}

function InventoryExport({ filter }: { filter: InventoryFilter }) {
  const t = useTranslate();
  const [format, setFormat] = useState<"m3u" | "csv">("m3u");
  const [exporting, setExporting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const active = useRef<AbortController | null>(null);

  useEffect(() => () => active.current?.abort(), []);

  async function exportInventory() {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    setExporting(true);
    setError(null);
    try {
      await saveDownloadFromRequest(
        // A dated name keeps the picker from offering to replace an earlier export.
        `primescryer-missing-${new Date().toISOString().slice(0, 19).replace(/[T:]/g, "-")}.${format}`,
        async () => {
          const token = getAuthToken();
          const response = await scryerFetch(
            buildAppUrl("/api/missing-inventory/export"),
            {
              method: "POST",
              headers: {
                "Content-Type": "application/json",
                ...(token ? { Authorization: `Bearer ${token}` } : {}),
              },
              body: JSON.stringify({
                format,
                filter: {
                  ...filter,
                  facets: filter.facets.map((facet) => facet.toLowerCase()),
                },
              }),
              signal: controller.signal,
            },
          );
          if (!response.ok) {
            const message = await missingInventoryExportErrorMessage(
              response,
              t,
            );
            if (!controller.signal.aborted) setError(message);
            return;
          }
          return response;
        },
        controller.signal,
      );
    } catch {
      if (!controller.signal.aborted)
        setError(t("missingInventory.exportFailed"));
    } finally {
      if (!controller.signal.aborted) setExporting(false);
      controller.abort();
      active.current = null;
    }
  }

  return (
    <>
      <div className="flex flex-wrap items-center gap-2">
        <select
          className="h-9 rounded-md border border-input bg-background px-3 text-sm"
          aria-label={t("missingInventory.exportFormat")}
          value={format}
          disabled={exporting}
          onChange={(event) =>
            setFormat(event.target.value === "csv" ? "csv" : "m3u")
          }
        >
          <option value="m3u">M3U</option>
          <option value="csv">CSV</option>
        </select>
        <Button
          variant="secondary"
          disabled={exporting}
          aria-busy={exporting}
          onClick={() => void exportInventory()}
        >
          {exporting ? <Loader2 className="animate-spin" /> : <Download />}
          <span role="status">
            {exporting
              ? t("missingInventory.exporting")
              : t("missingInventory.export")}
          </span>
        </Button>
      </div>
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
    </>
  );
}

export function MissingInventoryView() {
  const t = useTranslate();
  const { facets, ids, isVisible } = useFacets();
  const [facet, setFacet] = useState<Facet | null>(null);
  const [libraryIds, setLibraryIds] = useState<string[]>([]);
  const [gap, setGap] = useState<InventoryFilter["gap"]>("ANY_GAP");
  const [revision, setRevision] = useState(0);
  const [libraryResult, refreshLibraries] = useQuery<{
    missingLibraryTitles: { libraries: InventoryLibrary[] };
  }>({
    query: missingInventoryLibrariesQuery,
    requestPolicy: "network-only",
  });
  const libraries = libraryResult.data?.missingLibraryTitles.libraries ?? [];
  const libraryNames = new Map(
    libraries.map((library) => [library.id, library.name]),
  );
  const selectedFacet = isVisible(facet) ? facet : null;
  const filter = {
    facets: selectedFacet ? [selectedFacet] : ids,
    libraryIds,
    gap,
  };
  return (
    <WantedPage
      title={t("missingInventory.title")}
      icon={ClipboardList}
      actions={
        <Button
          variant="secondary"
          size="sm"
          onClick={() => {
            setRevision(revision + 1);
            refreshLibraries();
          }}
        >
          <RefreshCw className="h-3 w-3" />
          {t("label.refresh")}
        </Button>
      }
    >
      <section className="space-y-3 rounded-xl border border-border bg-card p-4">
        <div className="flex flex-wrap items-center gap-3">
          <select
            className="h-9 rounded-md border border-input bg-background px-3 text-sm"
            aria-label={t("label.type")}
            value={selectedFacet ?? ""}
            onChange={(event) =>
              setFacet(
                facets.find(({ id }) => id === event.target.value)?.id ?? null,
              )
            }
          >
            <option value="">{t("label.all")}</option>
            {facets.map((option) => (
              <option key={option.id} value={option.id}>
                {t(option.navLabelKey)}
              </option>
            ))}
          </select>
          <LibraryMultiSelect
            libraries={libraries}
            selectedLibraryIds={libraryIds}
            onSelectedLibraryIdsChange={setLibraryIds}
            disabled={libraryResult.fetching && !libraryResult.data}
          />
          <select
            className="h-9 rounded-md border border-input bg-background px-3 text-sm"
            aria-label={t("missingInventory.title")}
            value={gap}
            onChange={(event) =>
              setGap(event.target.value as InventoryFilter["gap"])
            }
          >
            {Object.entries(GAP_OPTIONS).map(([value, key]) => (
              <option key={value} value={value}>
                {t(key)}
              </option>
            ))}
          </select>
        </div>
        <InventoryExport filter={filter} />
        {libraryResult.error && <InventoryError error={libraryResult.error} />}
        <InventoryResults
          key={JSON.stringify([filter, revision])}
          filter={filter}
          libraryNames={libraryNames}
        />
      </section>
    </WantedPage>
  );
}
