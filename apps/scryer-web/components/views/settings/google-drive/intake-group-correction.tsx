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
  intakeGroupLinkKey,
  type IntakeGroupCorrection,
  type IntakeKind,
  type IntakeRoute,
  intakeRouteFacet,
} from "@/lib/utils/intake-identification";

import { useIntakeCategories } from "./intake-plan-destinations";

const maxSeason = 2_147_483_647;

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

  return (
    <>
      {result.data.titles.items.length === 0 ? (
        <p role="status">{t("search.noMatchesFor", { query })}</p>
      ) : null}
      <SingleSelectField
        id={id}
        label={t("intake.plan.catalogTitle")}
        options={[
          { value: "none", label: t("intake.plan.keepCurrent") },
          ...result.data.titles.items.map(({ id, name, year }) => ({
            value: id,
            label: year ? `${name} (${year})` : name,
          })),
        ]}
        value={titleId || "none"}
        onValueChange={(value) => onChange(value === "none" ? "" : value)}
        disabled={disabled}
      />
    </>
  );
}

export function IntakeGroupCorrectionDialog({
  label,
  currentTitleId,
  routes,
  busy,
  error,
  onClose,
  onCloseFocus,
  onSubmit,
}: {
  label: string;
  currentTitleId: string | null;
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
  const options = categories.filter((category) =>
    routes.some((route) => route.kind === category.kind),
  );
  const [keep, setKeep] = React.useState(false);
  const [kind, setKind] = React.useState<IntakeKind | undefined>(() =>
    routes.length === 1 ? options[0]?.kind : undefined,
  );
  const [season, setSeason] = React.useState("");
  const [badSeasonInput, setBadSeasonInput] = React.useState(false);
  const [query, setQuery] = React.useState("");
  const [search, setSearch] = React.useState("");
  const [titleId, setTitleId] = React.useState("");
  const route = options.some((option) => option.kind === kind)
    ? routes.find((route) => route.kind === kind)
    : undefined;
  const episodic = route?.kind !== "MOVIE";
  const seasonNumber = episodic && season !== "" ? Number(season) : undefined;
  const invalidSeason =
    episodic &&
    (badSeasonInput ||
      (seasonNumber !== undefined &&
        (!Number.isInteger(seasonNumber) ||
          seasonNumber < 0 ||
          seasonNumber > maxSeason)));
  const requiredCorrection = !keep && !route && seasonNumber === undefined;
  const submitHint = busy
    ? t("label.saving")
    : !keep && invalidSeason
      ? t("intake.plan.invalidSeason", { max: maxSeason })
      : requiredCorrection
        ? t("intake.plan.correctionRequired")
        : null;
  const titleHintId = route ? undefined : `${id}-title-hint`;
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
        <DialogDescription className="wrap-anywhere">
          {label}
          <span className="block">{t(intakeGroupLinkKey(currentTitleId))}</span>
        </DialogDescription>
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
                  label: t("intake.plan.keepCurrent"),
                },
                ...options.map(({ kind, label }) => ({ value: kind, label })),
              ]}
              onValueChange={(value) => {
                setKind(options.find((option) => option.kind === value)?.kind);
                setSeason("");
                setBadSeasonInput(false);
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
                  placeholder={t("intake.plan.keepCurrent")}
                  min={0}
                  max={maxSeason}
                  step={1}
                  aria-invalid={invalidSeason}
                  aria-describedby={
                    invalidSeason ? `${id}-save-hint` : undefined
                  }
                  onChange={(event) => {
                    setSeason(event.currentTarget.value);
                    setBadSeasonInput(event.currentTarget.validity.badInput);
                  }}
                />
              </div>
            ) : null}
            <form
              className="min-w-0 space-y-2"
              onSubmit={(event) => {
                event.preventDefault();
                const term = query.trim();
                if (!route || !term || term === search) return;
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
                  disabled={!route}
                  aria-describedby={titleHintId}
                  placeholder={t("queue.assignTitlePlaceholder")}
                  onChange={(event) => setQuery(event.target.value)}
                />
                <Button
                  type="submit"
                  variant="outline"
                  disabled={!route || !query.trim()}
                  aria-describedby={titleHintId}
                >
                  {t("label.search")}
                </Button>
              </div>
              {!route ? (
                <p id={titleHintId} className="text-sm text-muted-foreground">
                  {t("intake.plan.chooseTitleKind")}
                </p>
              ) : search ? (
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
          </fieldset>
        ) : null}
        {error ? (
          <p role="alert" className="text-[var(--scry-danger-text)]">
            {error}
          </p>
        ) : null}
        {submitHint ? (
          <p id={`${id}-save-hint`} className="text-sm text-muted-foreground">
            {submitHint}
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
            disabled={!!submitHint}
            aria-describedby={submitHint ? `${id}-save-hint` : undefined}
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
