import type { ReactNode } from "react";
import { ArrowRight } from "lucide-react";
import { Link } from "react-router";
import { useQuery } from "urql";

import { Panel } from "@/components/common/panel";
import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import { useFacets } from "@/lib/facets/use-facets";
import {
  libraryRulesDiscardsQuery,
  libraryRulesSourcesQuery,
} from "@/lib/graphql/library-rules";
import type { Facet } from "@/lib/types/titles";
import { buildViewPath } from "@/lib/utils/routing";

const SOURCES_SHOWN = 3;

/** Rules kept on pages of their own. Only pages the viewer may open. */
export function RelatedSettings({
  facet,
  canManageSystemSettings,
}: {
  /** The facet on screen, or null while the whole instance is. */
  facet: Facet | null;
  canManageSystemSettings: boolean;
}) {
  const t = useTranslate();
  const { facets } = useFacets();
  const shown = facet ? facets.filter(({ id }) => id === facet) : facets;
  return (
    <Panel
      title={t("libraryRules.related")}
      bodyClassName="divide-y divide-[var(--scry-border3)] py-0 sm:py-0"
    >
      <Row label={t("libraryRules.naming")}>
        {shown.map((entry) => (
          <OpenLink
            key={entry.id}
            to={`/${entry.viewId}/settings/renaming`}
            context={t("libraryRules.naming")}
          >
            {t(entry.navLabelKey)}
          </OpenLink>
        ))}
      </Row>
      {canManageSystemSettings ? (
        <>
          <DiscardsRow />
          <SourcesRow />
        </>
      ) : null}
    </Panel>
  );
}

function DiscardsRow() {
  const t = useTranslate();
  const label = t("intake.archive.discardPath");
  const [{ data, error }] = useQuery<{
    externalLibraryRules: { discards: { path: string }[] };
  }>({ query: libraryRulesDiscardsQuery, requestPolicy: "cache-and-network" });
  const discards = data?.externalLibraryRules.discards;
  return (
    <Row
      label={label}
      summary={
        discards?.length
          ? [
              t("libraryRules.drives", { count: discards.length }),
              ...new Set(discards.map(({ path }) => path)),
            ].join(" · ")
          : error
            ? t("status.failedToLoad")
            : null
      }
    >
      <OpenLink to={buildViewPath("settings", "googleDrive")} context={label}>
        {t("settings.googleDrive")}
      </OpenLink>
    </Row>
  );
}

function SourcesRow() {
  const t = useTranslate();
  const label = t("settings.sources");
  const [{ data, error }] = useQuery<{
    acquisitionSources: { nodes: { name: string | null }[]; hasMore: boolean };
  }>({
    query: libraryRulesSourcesQuery,
    variables: { first: SOURCES_SHOWN },
    requestPolicy: "cache-and-network",
  });
  const sources = data?.acquisitionSources;
  return (
    <Row
      label={label}
      summary={
        sources
          ? sources.nodes
              .map(
                ({ name }, index) =>
                  `${index + 1} ${name ?? t("label.unknown")}`,
              )
              .concat(sources.hasMore ? "…" : [])
              .join(" · ")
          : error
            ? t("status.failedToLoad")
            : null
      }
    >
      <OpenLink
        to={buildViewPath("settings", "acquisitionSources")}
        context={label}
      >
        {t("title.changeFolderOpen")}
      </OpenLink>
    </Row>
  );
}

function Row({
  label,
  summary,
  children,
}: {
  label: string;
  summary?: string | null;
  children: ReactNode;
}) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-2 py-3">
      <div className="min-w-0 flex-1 basis-56">
        <p className="text-sm font-medium text-[var(--scry-ink2)]">{label}</p>
        {summary ? (
          <p className="text-xs text-[var(--scry-muted3)] wrap-anywhere">
            {summary}
          </p>
        ) : null}
      </div>
      <div className="flex flex-wrap gap-2">{children}</div>
    </div>
  );
}

function OpenLink({
  to,
  context,
  children,
}: {
  to: string;
  /** The row, so the link still says what it opens when read on its own. */
  context: string;
  children: ReactNode;
}) {
  return (
    <Button asChild variant="outline" size="sm" className="max-sm:min-h-11">
      <Link to={to}>
        {children}
        <span className="sr-only">: {context}</span>
        <ArrowRight aria-hidden />
      </Link>
    </Button>
  );
}
