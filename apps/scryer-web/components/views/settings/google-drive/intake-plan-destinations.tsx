import * as React from "react";
import { useQuery } from "urql";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogTitle,
} from "@/components/ui/dialog";
import { SingleSelectField } from "@/components/ui/select";
import { useTranslate } from "@/lib/context/translate-context";
import { FACETS_BY_ID } from "@/lib/facets/registry";
import { useFacets } from "@/lib/facets/use-facets";
import { userFacingGraphQlErrorMessage } from "@/lib/graphql/error-message";
import { intakeDestinationLibrariesQuery } from "@/lib/graphql/intake";
import type { DriveRoot } from "@/lib/utils/drive";
import {
  type IntakeKind,
  type IntakeRoute,
  intakeRouteFacet,
} from "@/lib/utils/intake-identification";

type Library = {
  id: string;
  name: string;
  facet: ReturnType<typeof intakeRouteFacet>;
  roots: { id: string; path: string }[];
};

export function useIntakeCategories(saved: IntakeKind[] = []) {
  const { ids, isVisible } = useFacets();
  const t = useTranslate();
  const kinds = new Set<IntakeKind>(ids);
  if (isVisible("SERIES")) kinds.add("CARTOON");
  for (const kind of saved) kinds.add(kind);
  return [...kinds].map((kind) => ({
    kind,
    label: t(
      kind === "CARTOON"
        ? "intake.plan.cartoons"
        : FACETS_BY_ID.get(kind)!.navLabelKey,
    ),
  }));
}

export function IntakePlanDestinations({
  drives,
  savedRoutes,
  busy,
  error,
  onClose,
  onCloseFocus,
  onSubmit,
}: {
  drives: DriveRoot[];
  savedRoutes?: readonly IntakeRoute[];
  busy: boolean;
  error?: string | null;
  onClose?: () => void;
  onCloseFocus?: () => void;
  onSubmit: (routes: IntakeRoute[]) => void;
}) {
  const t = useTranslate();
  const id = React.useId();
  const [draft, setDraft] = React.useState<
    Partial<Record<IntakeKind, IntakeRoute>>
  >(() =>
    Object.fromEntries((savedRoutes ?? []).map((route) => [route.kind, route])),
  );
  // Saved destinations stay available to clear, including a facet hidden
  // after the preview was created.
  const categories = useIntakeCategories(
    Object.values(draft).flatMap((route) =>
      route?.libraryId ? [route.kind] : [],
    ),
  );
  const [result, retry] = useQuery<{ libraries: Library[] }>({
    query: intakeDestinationLibrariesQuery,
  });

  const libraries = result.data?.libraries ?? [];
  const librariesById = new Map(
    libraries.map((library) => [library.id, library]),
  );
  const drivesById = new Map(drives.map((drive) => [drive.driveId, drive]));

  const missing = new Set<string>();
  const routes = categories.flatMap(({ kind }) => {
    const route = draft[kind];
    if (!route?.libraryId) return [];
    const library = librariesById.get(route.libraryId);
    if (library?.facet !== intakeRouteFacet(kind)) {
      missing.add("intake.plan.chooseLibrary");
      return [];
    }
    const hasRoot = library.roots.some((root) => root.id === route.rootId);
    const hasDrive = drivesById.has(route.driveId);
    if (!hasRoot) missing.add("intake.plan.chooseRoot");
    if (!hasDrive) missing.add("intake.chooseDrive");
    return hasRoot && hasDrive ? [route] : [];
  });
  if (routes.length === 0 && missing.size === 0) {
    missing.add("intake.plan.chooseLibrary");
  }
  const submitHint = busy
    ? t("label.loading")
    : result.error
      ? null
      : result.fetching || !result.data
        ? t("label.loading")
        : [...missing].map((key) => t(key)).join(" · ");
  const submitHintId = `${id}-destination-hint`;
  const describedBy = submitHint
    ? submitHintId
    : result.error
      ? `${id}-libraries-error`
      : undefined;
  const submitText = t(
    onClose ? "intake.plan.rebuild" : "intake.plan.identify",
  );

  const fields = (
    <fieldset disabled={busy} className="min-w-0 space-y-2">
      <legend className="font-medium">{t("intake.plan.destinations")}</legend>
      {result.error ? (
        <div className="space-y-2">
          <p
            id={`${id}-libraries-error`}
            role="alert"
            className="text-[var(--scry-danger-text)]"
          >
            {userFacingGraphQlErrorMessage(
              result.error,
              t("status.failedToLoad"),
              t,
            )}
          </p>
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => retry({ requestPolicy: "network-only" })}
          >
            {t("label.retry")}
          </Button>
        </div>
      ) : result.data ? (
        categories.map(({ kind, label }) => {
          const options = libraries.filter(
            ({ facet }) => facet === intakeRouteFacet(kind),
          );
          const route = draft[kind];
          const library = options.find(({ id }) => id === route?.libraryId);
          const root = library?.roots.find(({ id }) => id === route?.rootId);
          const drive = route && drivesById.get(route.driveId);
          const patch = (changes: Partial<IntakeRoute>) =>
            setDraft((previous) => ({
              ...previous,
              [kind]: {
                kind,
                libraryId: "",
                rootId: "",
                driveId: "",
                ...previous[kind],
                ...changes,
              },
            }));
          const missingLibrary = !!route?.libraryId && !library;
          return (
            <fieldset
              key={kind}
              className="min-w-0 rounded-md border px-3 pb-3"
            >
              <legend className="px-1 font-medium">{label}</legend>
              <div className="grid min-w-0 gap-2 lg:grid-cols-3">
                <SingleSelectField
                  id={`${id}-${kind}-library`}
                  label={t("search.addConfigLibrary")}
                  size="sm"
                  value={library?.id ?? (missingLibrary ? "" : "none")}
                  placeholder={t("intake.plan.chooseDestination")}
                  options={[
                    { value: "none", label: t("intake.plan.noDestination") },
                    ...options.map(({ id, name }) => ({
                      value: id,
                      label: name,
                    })),
                  ]}
                  onValueChange={(value) =>
                    patch({
                      libraryId: value === "none" ? "" : value,
                      rootId: "",
                      driveId: "",
                    })
                  }
                />
                {library ? (
                  <>
                    <SingleSelectField
                      id={`${id}-${kind}-root`}
                      label={t("search.addConfigRootFolder")}
                      size="sm"
                      value={root?.id ?? ""}
                      placeholder={t("intake.plan.chooseDestination")}
                      options={library.roots.map(({ id, path }) => ({
                        value: id,
                        label: path,
                      }))}
                      onValueChange={(rootId) => patch({ rootId })}
                    />
                    <SingleSelectField
                      id={`${id}-${kind}-drive`}
                      label={t("intake.plan.sharedDrive")}
                      size="sm"
                      value={drive?.driveId ?? ""}
                      placeholder={t("intake.plan.chooseDestination")}
                      options={drives.map(({ driveId, driveName }) => ({
                        value: driveId,
                        label: driveName,
                      }))}
                      onValueChange={(driveId) => patch({ driveId })}
                    />
                  </>
                ) : null}
              </div>
            </fieldset>
          );
        })
      ) : null}
    </fieldset>
  );
  const hint = submitHint ? (
    <p id={submitHintId} className="text-sm text-muted-foreground">
      {submitHint}
    </p>
  ) : null;
  const submit = (
    <Button
      type="button"
      disabled={!!describedBy}
      aria-describedby={describedBy}
      onClick={() => onSubmit(routes)}
    >
      {submitText}
    </Button>
  );
  if (!onClose) {
    return (
      <div className="space-y-3">
        {fields}
        {hint}
        {submit}
      </div>
    );
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <DialogContent
        className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-2xl"
        showCloseButton={false}
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          onCloseFocus?.();
        }}
      >
        <DialogTitle>{submitText}</DialogTitle>
        <DialogDescription>{t("intake.plan.rebuildConfirm")}</DialogDescription>
        {fields}
        {error ? (
          <p role="alert" className="text-[var(--scry-danger-text)]">
            {error}
          </p>
        ) : null}
        {hint}
        <DialogFooter>
          <Button
            type="button"
            variant="outline"
            disabled={busy}
            onClick={onClose}
          >
            {t("label.cancel")}
          </Button>
          {submit}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
