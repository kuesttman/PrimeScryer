import { useCallback, useEffect, useId, useRef, useState } from "react";
import { Copy, Tag } from "lucide-react";
import { Link, useSearchParams } from "react-router";
import { useClient, useQuery } from "urql";

import { FacetSelect, LibrarySelect } from "@/components/common/facet-select";
import { FileTagBadges } from "@/components/common/file-tag-badge";
import { PageHeader } from "@/components/common/page-header";
import { Button } from "@/components/ui/button";
import { SingleSelectField } from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import { toast } from "@/components/ui/sonner";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { TableDisclosureButton } from "@/components/ui/table-disclosure-button";
import { useTranslate } from "@/lib/context/translate-context";
import { viewFromFacet } from "@/lib/facets/helpers";
import { facetById } from "@/lib/facets/registry";
import { useFacets } from "@/lib/facets/use-facets";
import { userFacingGraphQlErrorMessage } from "@/lib/graphql/error-message";
import {
  fileTagDefinitionsQuery,
  taggedMediaFilesQuery,
} from "@/lib/graphql/file-tags";
import { missingInventoryLibrariesQuery } from "@/lib/graphql/missing-inventory";
import { fileTagLabel, type FileTagAssignment } from "@/lib/types/file-tags";
import type { Facet, LibraryRecord } from "@/lib/types/titles";
import { copyText } from "@/lib/utils/clipboard";
import { episodeTargetLabel } from "@/lib/utils/episode-target";
import {
  formatBitrateBps,
  resolveVideoCodec,
} from "@/lib/utils/media-info-format";
import { overviewTitlePath } from "@/lib/utils/routing";

type Filters = {
  tagId: string | null;
  libraryId: string | null;
  facet: Facet | null;
};
type TagOption = { id: string; code: string; name: string | null };
type TagOptions = { fileTagDefinitions: TagOption[] };
type LibraryOption = Pick<LibraryRecord, "id" | "name" | "facet">;
type Episode = {
  id: string;
  seasonNumber: string | null;
  episodeNumber: string | null;
  label: string | null;
};
type TaggedFile = {
  fileId: string;
  title: { id: string; name: string; slug: string | null };
  library: { slug: string | null };
  facet: Facet;
  filePath: string;
  resolution: string | null;
  videoBitrateKbps: number | null;
  videoCodec: string | null;
  tags: FileTagAssignment[];
  episodePreview: { episodes: Episode[]; hasMore: boolean };
};
type Page = {
  nodes: TaggedFile[];
  pageInfo: { endCursor: string | null; hasNextPage: boolean };
};

const OPTION_LIMIT = 200;
const ALL_TAGS = "__all_tags__";

function TagSelect({
  value,
  onChange,
}: {
  value: string | null;
  onChange: (value: string | null) => void;
}) {
  const t = useTranslate();
  const client = useClient();
  const [result, retry] = useQuery<TagOptions>({
    query: fileTagDefinitionsQuery,
    variables: { limit: OPTION_LIMIT },
    requestPolicy: "network-only",
  });
  const [more, setMore] = useState<TagOption[]>([]);
  const [next, setNext] = useState<string | null | undefined>(undefined);
  const [loadingMore, setLoadingMore] = useState(false);
  const [failedAfter, setFailedAfter] = useState<string | null>(null);
  const loadingPage = useRef(false);
  const first = result.data?.fileTagDefinitions ?? [];
  const nextCode =
    next === undefined
      ? first.length === OPTION_LIMIT
        ? first.at(-1)?.code
        : null
      : next;
  const tags = new Map([...first, ...more].map((tag) => [tag.id, tag]));
  const options = [
    { value: ALL_TAGS, label: t("fileTags.allTags") },
    ...Array.from(tags.values(), (tag) => ({
      value: tag.id,
      label: fileTagLabel(tag, t),
    })),
  ];
  const missingSelection = value !== null && !tags.has(value);
  const lookupAfter =
    missingSelection && nextCode !== failedAfter ? nextCode : null;
  if (value && missingSelection) {
    options.push({
      value,
      label: t(
        result.fetching || lookupAfter || loadingMore
          ? "label.loading"
          : "fileTags.tagUnavailable",
      ),
    });
  }

  const loadMore = useCallback(
    async (after: string) => {
      if (loadingPage.current) return;
      loadingPage.current = true;
      setLoadingMore(true);
      setFailedAfter(null);
      try {
        const page = await client
          .query<TagOptions>(
            fileTagDefinitionsQuery,
            { after, limit: OPTION_LIMIT },
            { requestPolicy: "network-only" },
          )
          .toPromise();
        if (page.error || !page.data) {
          setFailedAfter(after);
          toast.error(
            userFacingGraphQlErrorMessage(
              page.error,
              t("status.failedToLoad"),
              t,
            ),
          );
          return;
        }
        const definitions = page.data.fileTagDefinitions;
        setMore((previous) => [...previous, ...definitions]);
        setNext(
          definitions.length === OPTION_LIMIT
            ? (definitions.at(-1)?.code ?? null)
            : null,
        );
      } finally {
        loadingPage.current = false;
        setLoadingMore(false);
      }
    },
    [client, t],
  );

  // The URL can select a definition beyond the currently loaded options.
  useEffect(() => {
    if (lookupAfter && !result.fetching && !loadingMore) {
      void loadMore(lookupAfter);
    }
  }, [loadMore, loadingMore, lookupAfter, result.fetching]);

  return (
    <div className="flex min-w-0 flex-wrap items-end gap-2">
      <SingleSelectField
        id="file-tags-tag-filter"
        label={t("fileTags.title")}
        className="w-full sm:max-w-xs"
        value={value ?? ALL_TAGS}
        onValueChange={(id) => onChange(id === ALL_TAGS ? null : id)}
        options={options}
        disabled={result.fetching && !value}
      />
      {result.error && (
        <div className="flex flex-wrap items-center gap-2">
          <p role="alert" className="text-sm text-destructive">
            {userFacingGraphQlErrorMessage(
              result.error,
              t("status.failedToLoad"),
              t,
            )}
          </p>
          <Button
            size="sm"
            variant="secondary"
            onClick={() => retry({ requestPolicy: "network-only" })}
          >
            {t("label.retry")}
          </Button>
        </div>
      )}
      {nextCode && (
        <Button
          size="sm"
          variant="secondary"
          disabled={loadingMore}
          onClick={() => void loadMore(nextCode)}
        >
          {t(loadingMore ? "label.loading" : "label.loadMore")}
        </Button>
      )}
    </div>
  );
}

function FilePath({ path }: { path: string }) {
  const t = useTranslate();
  async function copyPath() {
    if (await copyText(path)) toast.success(t("label.copied"));
    else toast.error(t("status.copyFailed"));
  }

  return (
    <div className="flex min-w-0 items-start gap-1">
      <span className="min-w-0 flex-1 font-mono text-xs [overflow-wrap:anywhere]">
        {path}
      </span>
      <Button
        type="button"
        variant="ghost"
        size="icon-sm"
        className="shrink-0"
        aria-label={`${t("label.copy")} ${t("mediaInfo.path")}`}
        onClick={() => void copyPath()}
      >
        <Copy aria-hidden="true" />
      </Button>
    </div>
  );
}

function FileRow({ file }: { file: TaggedFile }) {
  const t = useTranslate();
  const [expanded, setExpanded] = useState(false);
  const detailId = useId();
  const bitrate =
    formatBitrateBps(
      file.videoBitrateKbps === null ? null : file.videoBitrateKbps * 1000,
    ) ?? "—";
  const codec = resolveVideoCodec(file.videoCodec) ?? "—";
  const view = viewFromFacet(file.facet);
  const target = { ...file.title, librarySlug: file.library.slug };
  const titlePath = overviewTitlePath(view, target);
  const linkClass =
    "rounded-sm underline-offset-4 hover:underline focus-visible:outline-2 focus-visible:outline-ring";

  return (
    <>
      <TableRow>
        <TableCell className="align-top [overflow-wrap:anywhere]">
          <Link
            className={`${linkClass} font-medium text-foreground`}
            to={titlePath}
          >
            {file.title.name}
          </Link>
          {file.tags.length > 0 && (
            <div className="mt-1 flex flex-wrap gap-1">
              <FileTagBadges tags={file.tags} />
            </div>
          )}
          {file.episodePreview.episodes.length > 0 && (
            <ul className="mt-1 flex flex-wrap gap-x-2 gap-y-1 text-xs text-muted-foreground">
              {file.episodePreview.episodes.map((episode) => (
                <li key={episode.id}>
                  <Link
                    className={linkClass}
                    to={overviewTitlePath(view, target, episode.id)}
                  >
                    {episode.label?.trim() ||
                      episodeTargetLabel({ ...episode, title: null })}
                  </Link>
                </li>
              ))}
            </ul>
          )}
          {file.episodePreview.hasMore && (
            <Link
              to={titlePath}
              className={`${linkClass} mt-1 block text-xs text-muted-foreground`}
            >
              {t("fileTags.moreEpisodes")}
            </Link>
          )}
        </TableCell>
        <TableCell className="align-top [overflow-wrap:anywhere]">
          {file.resolution ?? "—"}
        </TableCell>
        <TableCell className="hidden align-top lg:table-cell">
          {bitrate}
        </TableCell>
        <TableCell className="hidden align-top lg:table-cell [overflow-wrap:anywhere]">
          {codec}
        </TableCell>
        <TableCell className="hidden align-top lg:table-cell">
          <FilePath path={file.filePath} />
        </TableCell>
        <TableCell className="px-2 text-right align-top lg:hidden">
          <TableDisclosureButton
            expanded={expanded}
            aria-label={`${t(expanded ? "queue.hideDetails" : "queue.showDetails")} · ${file.title.name}`}
            aria-controls={expanded ? detailId : undefined}
            onClick={() => setExpanded(!expanded)}
          />
        </TableCell>
      </TableRow>
      {expanded && (
        <TableRow id={detailId} className="lg:hidden">
          <TableCell colSpan={3} className="bg-muted/50">
            <dl className="grid gap-2 text-sm">
              <div>
                <dt className="text-xs text-muted-foreground">
                  {t("mediaInfo.videoBitrate")}
                </dt>
                <dd>{bitrate}</dd>
              </div>
              <div>
                <dt className="text-xs text-muted-foreground">
                  {t("mediaInfo.videoCodec")}
                </dt>
                <dd>{codec}</dd>
              </div>
              <div>
                <dt className="text-xs text-muted-foreground">
                  {t("mediaInfo.path")}
                </dt>
                <dd>
                  <FilePath path={file.filePath} />
                </dd>
              </div>
            </dl>
          </TableCell>
        </TableRow>
      )}
    </>
  );
}

function FilePage({
  filters,
  facets,
  clearFilters,
}: {
  filters: Filters;
  facets: readonly Facet[];
  clearFilters: () => void;
}) {
  const t = useTranslate();
  const [cursors, setCursors] = useState<(string | null)[]>([null]);
  const after = cursors.at(-1) ?? null;
  const [result, retry] = useQuery<{ taggedMediaFiles: Page }>({
    query: taggedMediaFilesQuery,
    variables: {
      filter: { tagId: filters.tagId, libraryId: filters.libraryId, facets },
      after,
    },
    requestPolicy: "network-only",
  });
  // urql can keep the previous operation's data while changing variables.
  // The component is keyed by filter and verifies the operation for each cursor.
  const loading =
    result.fetching || result.operation?.variables?.after !== after;
  const page =
    loading || result.error ? undefined : result.data?.taggedMediaFiles;
  const next = page?.pageInfo.hasNextPage ? page.pageInfo.endCursor : null;
  const filtered = Object.values(filters).some(Boolean);

  return (
    <section
      aria-label={t("fileTags.title")}
      aria-busy={loading}
      className="space-y-3"
    >
      {loading ? (
        <>
          <p
            role="status"
            className={
              after === null ? "sr-only" : "text-sm text-muted-foreground"
            }
          >
            {t("label.loading")}
          </p>
          {after === null && (
            <div aria-hidden="true" className="grid gap-2">
              <Skeleton className="h-10 w-full" />
              <Skeleton className="h-16 w-full" />
              <Skeleton className="h-16 w-full" />
            </div>
          )}
        </>
      ) : result.error ? (
        <div className="flex flex-wrap items-center gap-2 p-3">
          <p role="alert" className="text-sm text-destructive">
            {userFacingGraphQlErrorMessage(
              result.error,
              t("status.failedToLoad"),
              t,
            )}
          </p>
          <Button variant="secondary" size="sm" onClick={() => retry()}>
            {t("label.retry")}
          </Button>
          {after !== null && (
            <Button
              variant="ghost"
              size="sm"
              onClick={() => setCursors([null])}
            >
              {t("missingInventory.firstPage")}
            </Button>
          )}
        </div>
      ) : page?.nodes.length ? (
        <Table
          layout="fixed"
          density="dense"
          wrapperClassName="rounded-lg border"
        >
          <TableHeader>
            <TableRow>
              <TableHead scope="col">{t("label.title")}</TableHead>
              <TableHead
                scope="col"
                className="w-[6.5rem] lg:w-[8rem] [overflow-wrap:anywhere]"
              >
                {t("mediaInfo.resolution")}
              </TableHead>
              <TableHead scope="col" className="hidden w-[8rem] lg:table-cell">
                {t("mediaInfo.videoBitrate")}
              </TableHead>
              <TableHead scope="col" className="hidden w-[7rem] lg:table-cell">
                {t("mediaInfo.videoCodec")}
              </TableHead>
              <TableHead scope="col" className="hidden w-[37%] lg:table-cell">
                {t("mediaInfo.path")}
              </TableHead>
              <TableHead scope="col" className="w-11 px-0 lg:hidden">
                <span className="sr-only">{t("queue.showDetails")}</span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {page.nodes.map((file) => (
              <FileRow key={file.fileId} file={file} />
            ))}
          </TableBody>
        </Table>
      ) : (
        <div className="space-y-2 rounded-lg border p-5">
          <p role="status" className="text-sm text-muted-foreground">
            {t(
              filtered ? "fileTags.noMatchingFiles" : "fileTags.noTaggedFiles",
            )}
          </p>
          {filtered && (
            <Button variant="secondary" size="sm" onClick={clearFilters}>
              {t("fileTags.clearFilters")}
            </Button>
          )}
        </div>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <Button
          variant="secondary"
          size="sm"
          disabled={loading || !after}
          onClick={() => setCursors((current) => current.slice(0, -1))}
        >
          {t("pendingImports.prev")}
        </Button>
        <Button
          variant="secondary"
          size="sm"
          disabled={!next}
          onClick={() => next && setCursors((current) => [...current, next])}
        >
          {t("pendingImports.next")}
        </Button>
      </div>
    </section>
  );
}

export function FileTagsView() {
  const t = useTranslate();
  const { ids: visibleFacets } = useFacets();
  const [params, setParams] = useSearchParams();
  const filters: Filters = {
    tagId: params.get("tag")?.trim() || null,
    libraryId: params.get("library")?.trim() || null,
    facet:
      facetById(params.get("facet")?.trim().toUpperCase() ?? "")?.id ?? null,
  };
  const [libraryResult, retryLibraries] = useQuery<{
    missingLibraryTitles: { libraries: LibraryOption[] };
  }>({
    // The existing projection returns libraries with privileged access and
    // does not read inventory rows when only libraries is selected.
    query: missingInventoryLibrariesQuery,
    requestPolicy: "network-only",
  });
  const libraries = libraryResult.data?.missingLibraryTitles.libraries ?? [];
  const libraryOptions =
    filters.libraryId &&
    !libraries.some((library) => library.id === filters.libraryId)
      ? [
          ...libraries,
          {
            id: filters.libraryId,
            facet: "",
            name: t(
              libraryResult.fetching
                ? "label.loading"
                : "fileTags.libraryUnavailable",
            ),
          },
        ]
      : libraries;
  const selectedLibrary = filters.libraryId ? [filters.libraryId] : [];
  const selectedFacet = filters.facet ? [filters.facet] : [];
  const facetOptions = [...new Set([...visibleFacets, ...selectedFacet])];
  // A facet in the URL is an explicit choice, so it applies even when hidden.
  const pageFacets = filters.facet ? selectedFacet : visibleFacets;
  function changeFilter(
    key: "tag" | "library" | "facet",
    value: string | null,
  ) {
    const next = new URLSearchParams(params);
    if (value) next.set(key, value);
    else next.delete(key);
    setParams(next);
  }
  function clearFilters() {
    const next = new URLSearchParams(params);
    for (const key of ["tag", "library", "facet"]) next.delete(key);
    setParams(next);
  }

  return (
    <div className="min-w-0 flex-1 overflow-y-auto bg-transparent">
      <div className="mx-auto flex min-w-0 max-w-none flex-col gap-4 px-4 py-5 sm:px-6 md:px-[30px] md:py-[26px]">
        <PageHeader
          className="mb-0"
          trail={[t("nav.group.automation")]}
          icon={Tag}
          title={t("fileTags.title")}
        />
        <div className="grid gap-3 rounded-lg border bg-card p-3">
          <TagSelect
            value={filters.tagId}
            onChange={(tag) => changeFilter("tag", tag)}
          />
          <div role="group" aria-label={t("title.table.library")}>
            <LibrarySelect
              libraries={libraryOptions}
              selected={selectedLibrary}
              onChange={(next) => changeFilter("library", next.at(-1) ?? null)}
              emptyLabel={t(
                libraryResult.fetching ? "label.loading" : "label.all",
              )}
              idPrefix="file-tags-library"
              disabled={libraryResult.fetching}
            />
            {libraryResult.error && (
              <div className="flex flex-wrap items-center gap-2">
                <p role="alert" className="text-sm text-destructive">
                  {userFacingGraphQlErrorMessage(
                    libraryResult.error,
                    t("status.failedToLoad"),
                    t,
                  )}
                </p>
                <Button
                  size="sm"
                  variant="secondary"
                  onClick={() =>
                    retryLibraries({ requestPolicy: "network-only" })
                  }
                >
                  {t("label.retry")}
                </Button>
              </div>
            )}
          </div>
          <FacetSelect
            values={facetOptions}
            selected={selectedFacet}
            onChange={(next) =>
              changeFilter("facet", next.at(-1)?.toLowerCase() ?? null)
            }
            idPrefix="file-tags-facet"
          />
          {(filters.tagId || filters.libraryId || filters.facet) && (
            <Button
              size="sm"
              variant="ghost"
              className="justify-self-start"
              onClick={clearFilters}
            >
              {t("fileTags.clearFilters")}
            </Button>
          )}
        </div>
        <FilePage
          key={JSON.stringify([filters, pageFacets])}
          filters={filters}
          facets={pageFacets}
          clearFilters={clearFilters}
        />
      </div>
    </div>
  );
}
