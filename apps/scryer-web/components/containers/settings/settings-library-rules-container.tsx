import {
  useCallback,
  useEffect,
  useReducer,
  useRef,
  useState,
  type RefObject,
} from "react";
import { Library as LibraryIcon, Save, TriangleAlert } from "lucide-react";
import { useBeforeUnload, useBlocker } from "react-router";
import { useClient, useQuery } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { RelatedSettings } from "@/components/views/settings/library-rules/related-settings";
import {
  LibraryRulesForm,
  LibraryRulesSkeleton,
  RULE_FIELD_LABELS,
  ruleProblemText,
} from "@/components/views/settings/library-rules/rules-form";
import { useGlobalStatus } from "@/lib/context/global-status-context";
import { useTranslate } from "@/lib/context/translate-context";
import { facetById } from "@/lib/facets/registry";
import { facetStyle } from "@/lib/facets/style";
import { useFacets } from "@/lib/facets/use-facets";
import {
  libraryRulesLibrariesQuery,
  libraryRulesQuery,
  setLibraryRulesMutation,
} from "@/lib/graphql/library-rules";
import type { Facet } from "@/lib/types/titles";
import {
  resolveLibraryDiscardPrompt,
  shouldBlockLibraryNavigation,
} from "@/lib/utils/library-navigation-guard";
import {
  blockedRuleField,
  initialRulesState,
  isRulesDirty,
  parentScope,
  rulesReducer,
  scopeInput,
  type FormatRules,
  type RuleField,
  type RulesScope,
  type ScopeRules,
} from "@/lib/utils/library-rules";
import {
  libraryRulesErrorMessage,
  refusedRuleField,
} from "@/lib/utils/library-rules-error-message";

const GENERAL: RulesScope = { kind: "GENERAL" };

type LibraryOption = { id: string; name: string; facet: Facet };

export function SettingsLibraryRulesContainer({
  canManageCatalogSettings,
  canManageSystemSettings,
}: {
  canManageCatalogSettings: boolean;
  canManageSystemSettings: boolean;
}) {
  const t = useTranslate();
  return canManageCatalogSettings ? (
    <LibraryRulesPage canManageSystemSettings={canManageSystemSettings} />
  ) : (
    <p role="status" className="text-sm text-muted-foreground">
      {t("status.permissionDenied")}
    </p>
  );
}

function LibraryRulesPage({
  canManageSystemSettings,
}: {
  canManageSystemSettings: boolean;
}) {
  const t = useTranslate();
  const client = useClient();
  const setGlobalStatus = useGlobalStatus();
  const [state, dispatch] = useReducer(
    rulesReducer,
    GENERAL,
    initialRulesState,
  );
  const [pendingScope, setPendingScope] = useState<RulesScope | null>(null);
  const [{ data, error: librariesError }, reloadLibraries] = useQuery<{
    libraries: LibraryOption[];
  }>({
    query: libraryRulesLibrariesQuery,
    requestPolicy: "cache-and-network",
  });
  const libraries = data?.libraries ?? [];
  const saving = useRef(false);
  const notice = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);

  const { scope, loadId } = state;
  useEffect(() => {
    let current = true;
    const parent = parentScope(scope);
    void client
      .query<{ rules: ScopeRules; inherited?: { formats: FormatRules } }>(
        libraryRulesQuery,
        {
          scope: scopeInput(scope),
          parent: parent ? scopeInput(parent) : {},
          hasParent: parent !== null,
        },
        { requestPolicy: "network-only" },
      )
      .toPromise()
      .then(({ data: read, error }) => {
        if (!current) return;
        dispatch(
          error || !read
            ? { type: "readFailed", loadId, error: error ?? true }
            : {
                type: "loaded",
                loadId,
                rules: read.rules,
                inherited: read.inherited?.formats ?? null,
              },
        );
      });
    return () => {
      current = false;
    };
  }, [client, scope, loadId]);

  const dirty = isRulesDirty(state);
  const blocked = blockedRuleField(state);
  const blocks = shouldBlockLibraryNavigation({
    hasDraftChanges: dirty,
    saveInFlight: state.saving,
  });
  const blocker = useBlocker(blocks);
  useBeforeUnload(
    useCallback(
      (event: BeforeUnloadEvent) => {
        if (blocks) event.preventDefault();
      },
      [blocks],
    ),
  );
  const prompt = resolveLibraryDiscardPrompt({
    hasDraftChanges: dirty,
    blockerState: blocker.state,
    pendingLibrarySelection: pendingScope && scopeValue(pendingScope),
  });
  const leave = () => {
    if (pendingScope) dispatch({ type: "open", scope: pendingScope });
    setPendingScope(null);
    blocker.proceed?.();
  };
  // A save can land while a move waits on it. Nothing is left to discard then.
  useEffect(() => {
    if (prompt === "settled") leave();
  });

  const scopeName = (
    facet: string | null,
    libraryId: string | null = null,
  ): string => {
    const definition = facet ? facetById(facet) : undefined;
    const facetName = definition ? t(definition.navLabelKey) : facet;
    const library = libraries.find(({ id }) => id === libraryId);
    return (
      [facetName, library?.name].filter(Boolean).join(" / ") ||
      t("settings.general")
    );
  };
  const errorText = (error: unknown, fallback: string) => {
    const field = refusedRuleField(error);
    const message = libraryRulesErrorMessage(error, t, fallback, scopeName);
    return field && Object.hasOwn(RULE_FIELD_LABELS, field)
      ? `${t(RULE_FIELD_LABELS[field as RuleField])}: ${message}`
      : message;
  };

  async function save() {
    if (saving.current || !state.rules || !dirty) return;
    saving.current = true;
    dispatch({ type: "saving" });
    const { data: result, error } = await client
      .mutation<{ rules: ScopeRules }>(setLibraryRulesMutation, {
        input: {
          scope: scopeInput(scope),
          expectedRevision: state.rules.revision,
          formats: state.draft,
        },
      })
      .toPromise();
    saving.current = false;
    if (error || !result) {
      dispatch({ type: "saveFailed", error: error ?? true });
      return;
    }
    dispatch({ type: "saved", rules: result.rules });
    setGlobalStatus(t("setup.saved"), { level: "SUCCESS" });
    content.current?.focus();
  }

  const reload = () => dispatch({ type: "reload" });
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <ScopePicker
          scope={pendingScope ?? scope}
          libraries={libraries}
          disabled={state.saving}
          onPick={(next) => {
            if (scopeValue(next) === scopeValue(scope)) return;
            if (dirty) setPendingScope(next);
            else dispatch({ type: "open", scope: next });
          }}
        />
        {state.rules ? (
          <Badge
            tone="outline"
            title={state.rules.revision}
            className="font-[family-name:var(--font-code)]"
          >
            {t("libraryRules.revision", {
              id: state.rules.revision.slice(0, 8),
            })}
          </Badge>
        ) : null}
      </div>
      {librariesError ? (
        <ErrorLine
          message={errorText(librariesError, t("status.failedToLoad"))}
          retry={() => reloadLibraries({ requestPolicy: "network-only" })}
        />
      ) : null}
      {state.conflict ? (
        <ConflictNotice
          ref={notice}
          stale={state.conflict === "STALE"}
          loading={state.loading}
          error={
            state.readError
              ? errorText(state.readError, t("status.failedToLoad"))
              : null
          }
          onReload={() => {
            reload();
            notice.current?.focus();
          }}
        />
      ) : null}
      <div ref={content} tabIndex={-1} className="outline-none">
        {state.rules ? (
          <LibraryRulesForm
            state={state}
            scopeName={scopeName}
            onEdit={(draft) => dispatch({ type: "edit", draft })}
          />
        ) : state.loading ? (
          <LibraryRulesSkeleton />
        ) : (
          <ErrorLine
            message={errorText(state.readError, t("status.failedToLoad"))}
            retry={reload}
          />
        )}
      </div>
      <RelatedSettings
        facet={scope.kind === "GENERAL" ? null : scope.facet}
        canManageSystemSettings={canManageSystemSettings}
      />
      {dirty ? (
        <div className="sticky bottom-3 z-10 flex flex-wrap items-center gap-2 rounded-xl border border-[var(--scry-accent)] bg-[var(--scry-bg)] px-3 py-2 shadow-sm">
          <div className="min-w-0 flex-1 basis-48 text-sm">
            {state.saveError ? (
              <p role="alert" className="text-[var(--scry-danger-text)]">
                {errorText(state.saveError, t("status.failedToUpdate"))}
              </p>
            ) : (
              <p role="status">
                {blocked
                  ? `${t(RULE_FIELD_LABELS[blocked])}: ${ruleProblemText(state, blocked, t)}`
                  : t("settings.libraryUnsavedChanges")}
              </p>
            )}
          </div>
          <Button
            variant="outline"
            className="max-sm:min-h-11"
            disabled={state.saving}
            onClick={() => {
              dispatch({ type: "discard" });
              content.current?.focus();
            }}
          >
            {t("label.discard")}
          </Button>
          <Button
            className="max-sm:min-h-11"
            disabled={
              state.saving ||
              state.loading ||
              state.conflict === "STALE" ||
              blocked !== undefined
            }
            onClick={() => void save()}
          >
            <Save aria-hidden />
            {t(state.saving ? "label.saving" : "label.save")}
          </Button>
        </div>
      ) : null}
      <ConfirmDialog
        open={prompt === "open"}
        title={t("settings.requestRuleConfirmDiscardTitle")}
        description={t("libraryRules.discardHelp")}
        confirmLabel={t("label.discard")}
        cancelLabel={t("label.cancel")}
        onConfirm={leave}
        onCancel={() => {
          setPendingScope(null);
          blocker.reset?.();
        }}
      />
    </div>
  );
}

function ErrorLine({ message, retry }: { message: string; retry: () => void }) {
  const t = useTranslate();
  return (
    <div
      role="alert"
      className="flex flex-wrap items-center gap-3 rounded-2xl border bg-card p-4 text-sm text-[var(--scry-danger-text)]"
    >
      <span className="min-w-0">{message}</span>
      <Button variant="outline" className="max-sm:min-h-11" onClick={retry}>
        {t("label.retry")}
      </Button>
    </div>
  );
}

/** Stays mounted through the reload, so it can keep the focus. */
function ConflictNotice({
  ref,
  stale,
  loading,
  error,
  onReload,
}: {
  ref: RefObject<HTMLDivElement | null>;
  stale: boolean;
  loading: boolean;
  error: string | null;
  onReload: () => void;
}) {
  const t = useTranslate();
  return (
    <div
      ref={ref}
      role="alert"
      tabIndex={-1}
      className="flex flex-wrap items-center gap-3 rounded-xl border border-[var(--scry-warning-border)] bg-[var(--scry-warning-bg)] p-3 text-sm text-[var(--scry-warning-text)] outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      <TriangleAlert className="size-4 shrink-0" aria-hidden />
      <div className="min-w-0 flex-1 basis-56">
        <p>{t(stale ? "libraryRules.conflict" : "libraryRules.compare")}</p>
        {error ? <p>{error}</p> : null}
      </div>
      {stale ? (
        <Button
          variant="outline"
          className="max-sm:min-h-11"
          disabled={loading}
          onClick={onReload}
        >
          {t(loading ? "label.loading" : "libraryRules.reload")}
        </Button>
      ) : null}
    </div>
  );
}

function scopeValue(scope: RulesScope): string {
  if (scope.kind === "FACET") return scope.facet;
  return scope.kind === "LIBRARY" ? `library:${scope.libraryId}` : scope.kind;
}

/** The instance, then each type, then each library under its type's name. */
function ScopePicker({
  scope,
  libraries,
  disabled,
  onPick,
}: {
  scope: RulesScope;
  libraries: readonly LibraryOption[];
  disabled: boolean;
  onPick: (scope: RulesScope) => void;
}) {
  const t = useTranslate();
  const { facets } = useFacets();
  const offered = facets.flatMap((facet) =>
    libraries
      .filter((library) => library.facet === facet.id)
      .map((library) => ({ library, facet })),
  );
  const scopes = new Map<string, RulesScope>([
    [scopeValue(GENERAL), GENERAL],
    ...facets.map(({ id }) => [id, { kind: "FACET", facet: id }] as const),
    ...offered.map(({ library }) => {
      const next: RulesScope = {
        kind: "LIBRARY",
        libraryId: library.id,
        facet: library.facet,
      };
      return [scopeValue(next), next] as const;
    }),
  ]);
  return (
    <div className="flex w-full min-w-0 flex-col gap-1.5 sm:w-80">
      <label
        htmlFor="library-rules-scope"
        className="text-sm font-medium text-[var(--scry-ink2)]"
      >
        {t("settings.delayProfileFacetsLabel")}
      </label>
      <Select
        value={scopeValue(scope)}
        disabled={disabled}
        onValueChange={(value) => {
          const next = scopes.get(value);
          if (next) onPick(next);
        }}
      >
        <SelectTrigger id="library-rules-scope" className="w-full max-sm:h-11">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectGroup>
            <SelectItem value={scopeValue(GENERAL)}>
              {t("settings.general")}
            </SelectItem>
          </SelectGroup>
          <SelectGroup>
            <SelectLabel>{t("libraryRules.types")}</SelectLabel>
            {facets.map((facet) => (
              <SelectItem key={facet.id} value={facet.id}>
                <facet.icon
                  aria-hidden
                  style={{ color: facetStyle(facet.id).dot }}
                />
                {t(facet.navLabelKey)}
              </SelectItem>
            ))}
          </SelectGroup>
          {offered.length ? (
            <SelectGroup>
              <SelectLabel>{t("settings.librariesLabel")}</SelectLabel>
              {offered.map(({ library, facet }) => (
                <SelectItem key={library.id} value={`library:${library.id}`}>
                  <LibraryIcon
                    aria-hidden
                    style={{ color: facetStyle(facet.id).dot }}
                  />
                  {t(facet.navLabelKey)} / {library.name}
                </SelectItem>
              ))}
            </SelectGroup>
          ) : null}
        </SelectContent>
      </Select>
    </div>
  );
}
