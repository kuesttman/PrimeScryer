import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  ClipboardList,
  Download,
  Loader2,
  RefreshCw,
  TriangleAlert,
} from "lucide-react";
import { useMutation, useQuery, type CombinedError } from "urql";

import { FileTagBadge } from "@/components/common/file-tag-badge";
import { IconBadge } from "@/components/common/icon-badge";
import { LibraryMultiSelect } from "@/components/common/library-multi-select";
import {
  MissingOfferIndexLine,
  MissingOfferLine,
  type MissingOffer,
  type MissingOfferIndex,
} from "@/components/common/missing-offer";
import { Button } from "@/components/ui/button";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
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
  missingOfferIndexQuery,
  missingLibraryImprovementsQuery,
  missingLibraryImprovementEpisodesQuery,
  missingLibraryImprovementTotalQuery,
  missingLibraryMediumProfileQuery,
  setMissingLibraryMediumProfileMutation,
} from "@/lib/graphql/missing-inventory";
import { scryerFetch } from "@/lib/graphql/urql-client";
import { getAuthToken, useSessionUser } from "@/lib/hooks/use-auth";
import { buildAppUrl } from "@/lib/runtime-config";
import type { Facet, LibraryRecord } from "@/lib/types/titles";
import {
  qualityProfileDisplayName,
  type LibraryQualityProfile,
} from "@/lib/types/title-quality-profiles";
import { documentUiLanguage } from "@/lib/utils/cron-description";
import { missingInventoryExportErrorMessage } from "@/lib/utils/missing-inventory-export-error";
import {
  canManageCatalogSettingsPages,
  hasLibraryPermission,
  LIBRARY_PERMISSIONS,
} from "@/lib/utils/permissions";
import { saveDownloadFromRequest } from "@/lib/utils/save-download-response";

const GAP_OPTIONS = {
  ANY_GAP: "missingInventory.anyGap",
  WHOLE_SEASON_MISSING: "missingInventory.wholeSeasons",
  EXACTLY_ONE_EPISODE_MISSING: "missingInventory.singleGap",
} as const;
const REASON_LABELS = {
  LOW_QUALITY: "fileTags.lowQuality",
  UNSUPPORTED_VIDEO_CODEC: "fileTags.unsupportedVideoCodecDetail",
  UNSUPPORTED_AUDIO_CODEC: "fileTags.unsupportedAudioCodecDetail",
  LEGACY_CONTAINER: "fileTags.legacyContainerDetail",
  MISSING_MEDIUM: "fileTags.missingMedium",
  CUT_CONFIRMED: "missingInventory.cutConfirmed",
} as const;
type ImprovementReason = keyof typeof REASON_LABELS;
const FILTER_SELECT =
  "h-9 min-w-0 max-w-full rounded-md border border-input bg-background px-2 text-sm";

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
  offer: MissingOffer | null;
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
  offer: MissingOffer | null;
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
  emptyKey = "missingInventory.empty",
}: {
  query: string;
  variables: Record<string, unknown>;
  render: (item: T) => ReactNode;
  onPageLoaded?: (loaded: true) => void;
  emptyKey?: string;
}) {
  const t = useTranslate();
  const [cursors, setCursors] = useState<(string | null)[]>([null]);
  const after = cursors.at(-1);
  const [result, reexecute] = useQuery<{ page: InventoryPage<T> }>({
    query,
    variables: { ...variables, after },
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
        <p className="py-6 text-center text-muted-foreground">{t(emptyKey)}</p>
      )}
      {(cursors.length > 1 || next) && (
        <div className="mt-2 flex flex-wrap gap-2">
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

type ImprovementFilter = Pick<InventoryFilter, "facets" | "libraryIds"> & {
  reason: ImprovementReason | null;
};
type ImprovementTitle = Omit<InventoryTitle, "counts" | "offer"> & {
  reasons: { reason: ImprovementReason; count: number | null }[];
};
type ImprovementEpisode = {
  id: string;
  seasonNumber: string | null;
  episodeNumber: string | null;
  episodeName: string | null;
  reasons: ImprovementReason[];
  mediumPresent: boolean | null;
};

function ImprovementBadge({ reason }: { reason: ImprovementReason }) {
  const t = useTranslate();
  return reason === "CUT_CONFIRMED" ||
    reason === "LEGACY_CONTAINER" ||
    reason === "UNSUPPORTED_AUDIO_CODEC" ||
    reason === "UNSUPPORTED_VIDEO_CODEC" ? (
    <IconBadge
      icon={TriangleAlert}
      tone="warning"
      label={t(REASON_LABELS[reason])}
    />
  ) : (
    <FileTagBadge
      tag={{
        definition: {
          id: reason,
          code: reason,
          name: null,
          color: reason === "LOW_QUALITY" ? "red" : "orange",
          symbol: reason === "LOW_QUALITY" ? "quality" : "warning",
          readOnly: false,
        },
      }}
    />
  );
}

function ImprovementEpisodeRow({ episode }: { episode: ImprovementEpisode }) {
  const t = useTranslate();
  const label = [
    episode.seasonNumber &&
      t("title.seasonNumber", { number: episode.seasonNumber }),
    episode.episodeNumber &&
      t("pendingImports.episodeNumberLabel", { number: episode.episodeNumber }),
    episode.episodeName,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <div className="space-y-1">
      <span>{label || t("episode.numberLabel")}</span>
      <div className="flex flex-wrap items-center gap-2">
        {episode.reasons.map((reason) => (
          <ImprovementBadge key={reason} reason={reason} />
        ))}
        {episode.mediumPresent && (
          <span className="text-sm text-muted-foreground">
            {t("missingInventory.mediumPresent")}
          </span>
        )}
      </div>
    </div>
  );
}

function ImprovementCard({
  item,
  libraryName,
  filter,
}: {
  item: ImprovementTitle;
  libraryName?: string;
  filter: ImprovementFilter;
}) {
  const t = useTranslate();
  const label = (
    <>
      <span className="font-medium">
        {item.name}
        {item.year && ` (${item.year})`}
      </span>
      {libraryName && (
        <span className="ms-2 text-sm text-muted-foreground">
          {libraryName}
        </span>
      )}
      <span className="mt-1 flex flex-wrap items-center gap-2">
        {item.reasons.map(({ reason, count }) => (
          <span className="inline-flex items-center gap-1" key={reason}>
            <ImprovementBadge reason={reason} />
            {count !== null && (
              <span className="text-sm tabular-nums text-muted-foreground">
                <span aria-hidden="true">{count}</span>
                <span className="sr-only">
                  {t(
                    count === 1
                      ? "title.episodeCountOne"
                      : "title.episodeCountOther",
                    { count },
                  )}
                </span>
              </span>
            )}
          </span>
        ))}
      </span>
    </>
  );
  return (
    <article className="min-w-0 space-y-2 rounded-lg border border-border px-3 py-2">
      {item.facet === "MOVIE" ? (
        <div className="px-2 py-1">{label}</div>
      ) : (
        <InventoryDisclosure label={label}>
          <InventoryRows<ImprovementEpisode>
            query={missingLibraryImprovementEpisodesQuery}
            variables={{
              titleId: item.id,
              facets: filter.facets,
              reason: filter.reason,
            }}
            emptyKey="missingInventory.improvementsEmpty"
            render={(episode) => <ImprovementEpisodeRow episode={episode} />}
          />
        </InventoryDisclosure>
      )}
    </article>
  );
}

function ImprovementTotal({ filter }: { filter: ImprovementFilter }) {
  const t = useTranslate();
  const [result] = useQuery<{
    missingLibraryImprovementTotal: { count: number; truncated: boolean };
  }>({
    query: missingLibraryImprovementTotalQuery,
    variables: filter,
    requestPolicy: "network-only",
  });
  if (result.error) return <InventoryError error={result.error} />;
  const total = result.data?.missingLibraryImprovementTotal;
  if (!total) return null;
  return (
    <p className="text-sm text-muted-foreground">
      {total.truncated
        ? t("missingInventory.improvementTotalTruncated", {
            count: total.count.toLocaleString(
              documentUiLanguage() ?? undefined,
              { useGrouping: "always" },
            ),
          })
        : `${t("missingInventory.titles")} ${total.count}`}
    </p>
  );
}

function ImprovementResults({
  filter,
  libraryNames,
}: {
  filter: ImprovementFilter;
  libraryNames: Map<string, string>;
}) {
  const [pageLoaded, setPageLoaded] = useState(false);
  return (
    <>
      {pageLoaded && <ImprovementTotal filter={filter} />}
      <InventoryRows<ImprovementTitle>
        query={missingLibraryImprovementsQuery}
        variables={filter}
        onPageLoaded={setPageLoaded}
        emptyKey="missingInventory.improvementsEmpty"
        render={(item) => (
          <ImprovementCard
            item={item}
            libraryName={libraryNames.get(item.libraryId)}
            filter={filter}
          />
        )}
      />
    </>
  );
}

function MediumProfileEditor({
  libraryId,
  onSaved,
}: {
  libraryId: string;
  onSaved: () => void;
}) {
  const t = useTranslate();
  const [draft, setDraft] = useState<string>();
  const [saved, setSaved] = useState<string>();
  const [result, retry] = useQuery<{
    libraryAddedQualityProfiles: Pick<
      LibraryQualityProfile,
      "key" | "qualityProfileName"
    >[];
    missingLibraryMediumProfile: string | null;
  }>({
    query: missingLibraryMediumProfileQuery,
    variables: { libraryId },
    requestPolicy: "network-only",
  });
  const [mutation, setMediumProfile] = useMutation(
    setMissingLibraryMediumProfileMutation,
  );
  if (result.fetching) return <p role="status">{t("label.loading")}</p>;
  if (result.error) {
    return (
      <div className="space-y-2">
        <InventoryError error={result.error} />
        <Button variant="secondary" size="sm" onClick={() => retry()}>
          {t("label.refresh")}
        </Button>
      </div>
    );
  }
  if (!result.data) return null;
  const current = saved ?? result.data.missingLibraryMediumProfile ?? "";
  const value = draft ?? current;
  return (
    <form
      className="flex min-w-0 flex-wrap items-center gap-2"
      onSubmit={async (event) => {
        event.preventDefault();
        if (mutation.fetching || value === current) return;
        const response = await setMediumProfile({
          libraryId,
          profileSlot: value || null,
        });
        if (!response.error && response.data?.setMissingLibraryMediumProfile) {
          setSaved(value);
          setDraft(undefined);
          onSaved();
        }
      }}
    >
      <select
        className={FILTER_SELECT}
        aria-label={t("missingInventory.mediumProfile")}
        value={value}
        disabled={mutation.fetching}
        onChange={(event) => setDraft(event.target.value)}
      >
        <option value="">{t("label.none")}</option>
        {result.data.libraryAddedQualityProfiles.map((profile) => (
          <option key={profile.key} value={profile.key}>
            {qualityProfileDisplayName({ ...profile, isMain: false }, t)}
          </option>
        ))}
      </select>
      <Button
        type="submit"
        size="sm"
        disabled={mutation.fetching || value === current}
      >
        {t(mutation.fetching ? "label.saving" : "label.save")}
      </Button>
      <span role="status" className="text-sm text-muted-foreground">
        {saved !== undefined &&
          draft === undefined &&
          t("settings.qualitySettingsSaved")}
      </span>
      {mutation.error && <InventoryError error={mutation.error} />}
    </form>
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
  offersListed,
}: {
  titleId: string;
  season: InventorySeason;
  facets: Facet[];
  offersListed: boolean;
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
            <>
              <span>
                {number
                  ? t("pendingImports.episodeNumberLabel", { number })
                  : t("episode.numberLabel")}
                {name && ` · ${name}`}
              </span>
              {offersListed && <MissingOfferLine offer={episode.offer} />}
            </>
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
  offersListed,
}: {
  item: InventoryTitle;
  libraryName: string;
  filter: InventoryFilter;
  offersListed: boolean;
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
        <div className="px-2 py-1">
          {label}
          {offersListed && <MissingOfferLine offer={item.offer} />}
        </div>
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
                offersListed={offersListed}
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
  const [indexResult] = useQuery<{
    missingOfferIndex: MissingOfferIndex | null;
  }>({ query: missingOfferIndexQuery, requestPolicy: "network-only" });
  const offerIndex = indexResult.data?.missingOfferIndex;
  return (
    <div className="space-y-3">
      {offerIndex !== undefined && <MissingOfferIndexLine index={offerIndex} />}
      {pageLoaded && <InventoryTotals filter={filter} />}
      <InventoryRows<InventoryTitle>
        query={missingInventoryTitlesQuery}
        variables={{ filter }}
        onPageLoaded={setPageLoaded}
        render={(item) => (
          <TitleItem
            item={item}
            filter={filter}
            offersListed={!!offerIndex}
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
  const user = useSessionUser();
  const [tab, setTab] = useState("missing");
  const [facet, setFacet] = useState<Facet | null>(null);
  const [libraryIds, setLibraryIds] = useState<string[]>([]);
  const [gap, setGap] = useState<InventoryFilter["gap"]>("ANY_GAP");
  const [reason, setReason] = useState<ImprovementReason | null>(null);
  const [profileLibrary, setProfileLibrary] = useState("");
  const [revision, setRevision] = useState(0);
  const [profileRevision, setProfileRevision] = useState(0);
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
  const scope = {
    facets: selectedFacet ? [selectedFacet] : ids,
    libraryIds,
  };
  const filter = { ...scope, gap };
  const configurationLibraries = libraries.filter(
    ({ id, facet }) =>
      isVisible(facet) &&
      (canManageCatalogSettingsPages(user) ||
        hasLibraryPermission(user, id, LIBRARY_PERMISSIONS.manageLibrary)),
  );
  const selectedProfileLibrary = configurationLibraries.some(
    ({ id }) => id === profileLibrary,
  )
    ? profileLibrary
    : (configurationLibraries[0]?.id ?? "");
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
      <Tabs value={tab} onValueChange={setTab} className="min-w-0">
        <TabsList className="max-w-full flex-wrap">
          <TabsTrigger value="missing">
            {t("missingInventory.title")}
          </TabsTrigger>
          <TabsTrigger value="improvements">
            {t("missingInventory.improvements")}
          </TabsTrigger>
        </TabsList>
        <section className="space-y-3 rounded-xl border border-border bg-card p-4">
          <div className="flex flex-wrap items-center gap-3">
            <select
              className={FILTER_SELECT}
              aria-label={t("label.type")}
              value={selectedFacet ?? ""}
              onChange={(event) =>
                setFacet(
                  facets.find(({ id }) => id === event.target.value)?.id ??
                    null,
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
              triggerClassName="h-9 w-full sm:w-64"
            />
            {tab === "missing" ? (
              <select
                className={FILTER_SELECT}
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
            ) : (
              <select
                className={FILTER_SELECT}
                aria-label={t("mediaIssue.reasonLabel")}
                value={reason ?? ""}
                onChange={(event) =>
                  setReason(
                    (event.target.value || null) as ImprovementReason | null,
                  )
                }
              >
                <option value="">{t("label.all")}</option>
                {Object.entries(REASON_LABELS).map(([value, key]) => (
                  <option key={value} value={value}>
                    {t(key)}
                  </option>
                ))}
              </select>
            )}
          </div>
          {libraryResult.error && (
            <InventoryError error={libraryResult.error} />
          )}
          <TabsContent
            value="missing"
            forceMount
            hidden={tab !== "missing"}
            className="space-y-3"
          >
            <InventoryExport filter={filter} />
            {tab === "missing" && (
              <InventoryResults
                key={JSON.stringify([filter, revision])}
                filter={filter}
                libraryNames={libraryNames}
              />
            )}
          </TabsContent>
          <TabsContent value="improvements" className="min-w-0 space-y-3">
            {selectedProfileLibrary && (
              <fieldset className="min-w-0 space-y-2 rounded-lg border border-border px-3 pb-3">
                <legend className="px-1 text-sm font-medium">
                  {t("missingInventory.mediumProfile")}
                </legend>
                <select
                  className={FILTER_SELECT}
                  aria-label={t("intake.plan.chooseLibrary")}
                  value={selectedProfileLibrary}
                  onChange={(event) => setProfileLibrary(event.target.value)}
                >
                  {configurationLibraries.map((library) => (
                    <option key={library.id} value={library.id}>
                      {library.name}
                    </option>
                  ))}
                </select>
                <MediumProfileEditor
                  key={JSON.stringify([selectedProfileLibrary, revision])}
                  libraryId={selectedProfileLibrary}
                  onSaved={() => setProfileRevision((previous) => previous + 1)}
                />
              </fieldset>
            )}
            <ImprovementResults
              key={JSON.stringify([scope, reason, revision, profileRevision])}
              filter={{ ...scope, reason }}
              libraryNames={libraryNames}
            />
          </TabsContent>
        </section>
      </Tabs>
    </WantedPage>
  );
}
