import * as React from "react";
import { useQuery } from "urql";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { SingleSelectField } from "@/components/ui/select";
import { useTranslate } from "@/lib/context/translate-context";
import { userFacingGraphQlErrorMessage } from "@/lib/graphql/error-message";
import { intakeCorrectionTitlesQuery } from "@/lib/graphql/intake";
import {
  type IntakeGroupCorrection,
  type IntakeKind,
  type IntakeRoute,
  intakeRouteFacet,
} from "@/lib/utils/intake-identification";

import { useIntakeCategories } from "./intake-plan-destinations";

function TitleOptions({
  route,
  query,
  id,
  titleId,
  onChange,
  disabled,
}: {
  route: IntakeRoute;
  query: string;
  id: string;
  titleId: string;
  onChange: (id: string) => void;
  disabled: boolean;
}) {
  const t = useTranslate();
  const [result, retry] = useQuery<{
    titles: { items: { id: string; name: string; year: number | null }[] };
  }>({
    query: intakeCorrectionTitlesQuery,
    variables: {
      facet: intakeRouteFacet(route.kind),
      libraryId: route.libraryId,
      rootId: route.rootId,
      query,
    },
  });
  if (result.error) {
    return (
      <div className="space-y-2">
        <p role="alert">
          {userFacingGraphQlErrorMessage(
            result.error,
            t("status.failedToLoad"),
            t,
          )}
        </p>
        <Button
          type="button"
          size="sm"
          variant="outline"
          onClick={() => retry({ requestPolicy: "network-only" })}
        >
          {t("label.retry")}
        </Button>
      </div>
    );
  }
  if (!result.data) return <p role="status">{t("label.loading")}</p>;
  if (!result.data.titles.items.length)
    return <p role="status">{t("label.none")}</p>;

  return (
    <SingleSelectField
      id={id}
      label={t("intake.plan.catalogTitle")}
      options={[
        { value: "none", label: t("label.none") },
        ...result.data.titles.items.map(({ id, name, year }) => ({
          value: id,
          label: year ? `${name} (${year})` : name,
        })),
      ]}
      value={titleId || "none"}
      onValueChange={(value) => onChange(value === "none" ? "" : value)}
      disabled={disabled}
    />
  );
}

export function IntakeGroupCorrectionDialog({
  label,
  routes,
  busy,
  error,
  onClose,
  onCloseFocus,
  onSubmit,
}: {
  label: string;
  routes: IntakeRoute[];
  busy: boolean;
  error: string | null;
  onClose: () => void;
  onCloseFocus: () => void;
  onSubmit: (correction: IntakeGroupCorrection) => void;
}) {
  const t = useTranslate();
  const id = React.useId();
  const categories = useIntakeCategories();
  const [keep, setKeep] = React.useState(false);
  const [kind, setKind] = React.useState<IntakeKind | undefined>();
  const [season, setSeason] = React.useState("");
  const [query, setQuery] = React.useState("");
  const [search, setSearch] = React.useState("");
  const [titleId, setTitleId] = React.useState("");
  const options = categories.filter((category) =>
    routes.some((route) => route.kind === category.kind),
  );
  const route = options.some((option) => option.kind === kind)
    ? routes.find((route) => route.kind === kind)
    : undefined;
  const episodic = route?.kind !== "MOVIE";
  const seasonNumber = episodic && season !== "" ? Number(season) : undefined;
  const invalidSeason =
    seasonNumber !== undefined &&
    (!Number.isInteger(seasonNumber) ||
      seasonNumber < 0 ||
      seasonNumber > 2_147_483_647);
  const invalidCorrection =
    !keep && (invalidSeason || (!route && seasonNumber === undefined));
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <DialogContent
        className="max-h-[calc(100dvh-2rem)] overflow-y-auto"
        showCloseButton={false}
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          onCloseFocus();
        }}
      >
        <DialogTitle>{t("intake.plan.correct")}</DialogTitle>
        <DialogDescription className="wrap-anywhere">{label}</DialogDescription>
        <div className="flex items-center gap-2">
          <Checkbox
            id={`${id}-keep`}
            checked={keep}
            disabled={busy}
            onCheckedChange={(checked) => setKeep(checked === true)}
          />
          <label htmlFor={`${id}-keep`}>{t("intake.plan.leave")}</label>
        </div>
        {!keep ? (
          <fieldset disabled={busy} className="min-w-0 space-y-3">
            <SingleSelectField
              id={`${id}-kind`}
              label={t("label.type")}
              value={route?.kind ?? "none"}
              options={[
                {
                  value: "none",
                  label: t("settings.indexerDownloadClientAutomatic"),
                },
                ...options.map(({ kind, label }) => ({ value: kind, label })),
              ]}
              onValueChange={(value) => {
                setKind(options.find((option) => option.kind === value)?.kind);
                setSeason("");
                setSearch("");
                setTitleId("");
              }}
            />
            {episodic ? (
              <div className="space-y-1">
                <label htmlFor={`${id}-season`}>{t("grabDialog.season")}</label>
                <Input
                  type="number"
                  id={`${id}-season`}
                  value={season}
                  min={0}
                  max={2_147_483_647}
                  step={1}
                  aria-invalid={invalidSeason}
                  onChange={(event) => setSeason(event.target.value)}
                />
              </div>
            ) : null}
            {route ? (
              <form
                className="min-w-0 space-y-2"
                onSubmit={(event) => {
                  event.preventDefault();
                  const term = query.trim();
                  if (!term || term === search) return;
                  setSearch(term);
                  setTitleId("");
                }}
              >
                <label htmlFor={`${id}-query`}>
                  {t("intake.plan.catalogTitle")}
                </label>
                <div className="flex flex-wrap gap-2">
                  <Input
                    className="min-w-0 flex-1"
                    id={`${id}-query`}
                    value={query}
                    placeholder={t("queue.assignTitlePlaceholder")}
                    onChange={(event) => setQuery(event.target.value)}
                  />
                  <Button
                    type="submit"
                    variant="outline"
                    disabled={!query.trim()}
                  >
                    {t("label.search")}
                  </Button>
                </div>
                {search ? (
                  <TitleOptions
                    key={`${route.kind}:${search}`}
                    route={route}
                    query={search}
                    id={`${id}-title`}
                    titleId={titleId}
                    onChange={setTitleId}
                    disabled={busy}
                  />
                ) : null}
              </form>
            ) : null}
          </fieldset>
        ) : null}
        {error ? (
          <p role="alert" className="text-[var(--scry-danger-text)]">
            {error}
          </p>
        ) : null}
        <DialogFooter>
          <Button
            type="button"
            variant="outline"
            disabled={busy}
            onClick={onClose}
          >
            {t("label.cancel")}
          </Button>
          <Button
            type="button"
            disabled={busy || invalidCorrection}
            onClick={() =>
              onSubmit(
                keep
                  ? { keep: true }
                  : {
                      keep: false,
                      kind: route?.kind,
                      season: seasonNumber,
                      titleId: route && titleId ? titleId : undefined,
                    },
              )
            }
          >
            {t("label.save")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
