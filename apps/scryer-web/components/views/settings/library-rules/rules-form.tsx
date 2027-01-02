import { useEffect, useId, useRef, type ReactNode } from "react";
import { Plus, RotateCcw, X } from "lucide-react";

import { DecisionTag } from "@/components/common/decision-tag";
import { Panel } from "@/components/common/panel";
import { Button } from "@/components/ui/button";
import { MultiSelectOptionList } from "@/components/ui/multi-select-dropdown";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import { useTranslate } from "@/lib/context/translate-context";
import {
  FILE_TAG_AUDIO_CHOICES,
  FILE_TAG_CONTAINER_CHOICES,
  fileTagVideoChoices,
} from "@/lib/utils/lifecycle-file-tag-templates";
import {
  effectiveRule,
  isOwnRule,
  ruleProblem,
  type ListField,
  type RuleField,
  type RulesDraft,
  type RulesState,
} from "@/lib/utils/library-rules";

type Choice = { value: string; label: string };

/** Label of each field, also used to name the field a refusal is about. */
export const RULE_FIELD_LABELS: Readonly<Record<RuleField, string>> = {
  containers: "libraryRules.containers",
  videoCodecs: "mediaInfo.sectionVideo",
  audioCodecs: "transcoding.profile.audio",
  audioScope: "fileTags.audioTracks",
  preferredContainer: "libraryRules.preferred",
  seasonContainer: "libraryRules.season",
  tieContainer: "libraryRules.tie",
};

const AUDIO_SCOPES = [
  ["PRIMARY", "fileTags.primaryTrack"],
  ["ANY", "fileTags.anyTrack"],
] as const;
const SEASON_CONTAINERS = [
  ["MAJORITY", "libraryRules.season.majority"],
  ["PREFERRED", "libraryRules.preferred"],
  ["ANY", "libraryRules.season.any"],
] as const;

/** The codes to offer, with any saved one this client does not list. */
function listChoices(field: ListField, selected: readonly string[]): Choice[] {
  const known: readonly Choice[] =
    field === "videoCodecs"
      ? fileTagVideoChoices(selected)
      : field === "audioCodecs"
        ? FILE_TAG_AUDIO_CHOICES
        : FILE_TAG_CONTAINER_CHOICES.map((value) => ({ value, label: value }));
  return [
    ...known,
    ...selected
      .filter((code) => !known.some(({ value }) => value === code))
      .map((value) => ({ value, label: value })),
  ];
}

export function LibraryRulesSkeleton() {
  const t = useTranslate();
  return (
    <Panel title={t("libraryRules.formats")}>
      <div role="status" className="space-y-5">
        <span className="sr-only">{t("label.loading")}</span>
        {Array.from({ length: 5 }, (_, row) => (
          <div
            key={row}
            className="grid gap-2 sm:grid-cols-[11rem_minmax(0,1fr)]"
          >
            <Skeleton className="h-5 w-28" />
            <Skeleton className="h-8 w-full max-w-sm" />
          </div>
        ))}
      </div>
    </Panel>
  );
}

export function LibraryRulesForm({
  state,
  scopeName,
  onEdit,
}: {
  state: RulesState;
  /** Names a facet, or the instance when there is none. */
  scopeName: (facet: string | null) => string;
  onEdit: (draft: RulesDraft) => void;
}) {
  const t = useTranslate();
  const disabled = state.saving || state.loading;
  const row = { state, scopeName, onEdit, disabled };
  const accepted = effectiveRule(state, "containers")?.value ?? [];
  const audioScope = effectiveRule(state, "audioScope");
  const season = effectiveRule(state, "seasonContainer");

  const list = (field: ListField) => (
    <RuleRow {...row} field={field}>
      {(labelId) => (
        <CodeList
          field={field}
          labelId={labelId}
          selected={effectiveRule(state, field)?.value ?? []}
          disabled={disabled}
          onChange={(codes) => onEdit({ [field]: codes })}
        />
      )}
    </RuleRow>
  );
  const container = (field: "preferredContainer" | "tieContainer") => {
    const value = effectiveRule(state, field)?.value ?? "";
    return (
      <RuleRow {...row} field={field}>
        {(labelId, noteId) => (
          <Select
            value={value}
            disabled={disabled}
            onValueChange={(code) => code && onEdit({ [field]: code })}
          >
            <SelectTrigger
              id={`library-rules-${field}`}
              aria-labelledby={labelId}
              aria-describedby={noteId}
              aria-invalid={ruleProblem(state, field) !== null}
              className="w-full max-w-48 max-sm:h-11"
            >
              <SelectValue placeholder={t("libraryRules.default")} />
            </SelectTrigger>
            <SelectContent>
              {[
                ...accepted,
                ...(value && !accepted.includes(value) ? [value] : []),
              ].map((code) => (
                <SelectItem
                  key={code}
                  value={code}
                  disabled={!accepted.includes(code)}
                >
                  {code}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      </RuleRow>
    );
  };

  return (
    <Panel
      id="library-rules-formats"
      title={t("libraryRules.formats")}
      description={t("libraryRules.help")}
      bodyClassName="divide-y divide-[var(--scry-border3)] py-0 sm:py-0"
    >
      {list("containers")}
      {list("videoCodecs")}
      {list("audioCodecs")}
      <RuleRow {...row} field="audioScope">
        {(labelId) => (
          <ChoiceRadio
            field="audioScope"
            labelId={labelId}
            value={audioScope?.value}
            disabled={disabled}
            choices={AUDIO_SCOPES}
            onChange={(value) => onEdit({ audioScope: value })}
          />
        )}
      </RuleRow>
      {container("preferredContainer")}
      <RuleRow {...row} field="seasonContainer">
        {(labelId) => (
          <ChoiceRadio
            field="seasonContainer"
            labelId={labelId}
            value={season?.value}
            disabled={disabled}
            choices={SEASON_CONTAINERS}
            onChange={(value) => onEdit({ seasonContainer: value })}
          />
        )}
      </RuleRow>
      {container("tieContainer")}
    </Panel>
  );
}

function RuleRow({
  state,
  field,
  scopeName,
  onEdit,
  disabled,
  children,
}: {
  state: RulesState;
  field: RuleField;
  scopeName: (facet: string | null) => string;
  onEdit: (draft: RulesDraft) => void;
  disabled: boolean;
  children: (labelId: string, noteId: string) => ReactNode;
}) {
  const t = useTranslate();
  const id = useId();
  const group = useRef<HTMLDivElement>(null);
  const acted = useRef(false);
  // Undoing or inheriting can take its own button away. The field keeps the
  // focus then, so the keyboard does not start over at the top of the page.
  useEffect(() => {
    if (!acted.current) return;
    acted.current = false;
    if (document.activeElement === document.body) group.current?.focus();
  });

  const label = t(RULE_FIELD_LABELS[field]);
  const rule = effectiveRule(state, field);
  const problem = ruleProblem(state, field);
  const edited = state.draft[field] !== undefined;
  const own = isOwnRule(state, field);
  const elsewhere = state.changedElsewhere.includes(field);
  const saved = state.rules?.formats[field].value;
  const act = (draft: RulesDraft) => {
    acted.current = true;
    onEdit(draft);
  };

  const source = !rule
    ? null
    : rule.source === "DEFAULT"
      ? ({ label: t("libraryRules.default"), symbol: "dash" } as const)
      : rule.source === "FACET" && state.scope.kind === "LIBRARY"
        ? ({
            label: t("libraryRules.inherited", {
              scope: scopeName(state.scope.facet),
            }),
            symbol: "link",
            tone: "info",
          } as const)
        : rule.source === "GLOBAL" && state.scope.kind !== "GENERAL"
          ? ({
              label: t("libraryRules.inherited", { scope: scopeName(null) }),
              symbol: "link",
              tone: "info",
            } as const)
          : ({
              label: t("libraryRules.own"),
              symbol: "pencil",
              tone: "accent",
            } as const);
  const inheritLabel = t(
    state.scope.kind === "GENERAL"
      ? "libraryRules.reset"
      : "libraryRules.inherit",
  );

  return (
    <div
      ref={group}
      role="group"
      tabIndex={-1}
      aria-labelledby={`${id}-label`}
      aria-describedby={`${id}-note`}
      data-rule={field}
      className="grid min-w-0 gap-x-4 gap-y-2 py-4 outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset sm:grid-cols-[11rem_minmax(0,1fr)] lg:grid-cols-[11rem_minmax(0,1fr)_auto]"
    >
      <span
        id={`${id}-label`}
        className="text-sm font-medium text-[var(--scry-ink2)] sm:pt-1.5"
      >
        {label}
      </span>
      <div className="flex min-w-0 flex-col gap-2">
        {children(`${id}-label`, `${id}-note`)}
        <div id={`${id}-note`} className="space-y-1 text-xs empty:hidden">
          {rule ? null : (
            <p className="text-[var(--scry-muted3)]">
              {t("libraryRules.resetPending")}
            </p>
          )}
          {problem ? (
            <p className="text-[var(--scry-danger-text)]">
              {ruleProblemText(state, field, t)}
            </p>
          ) : null}
          {elsewhere && edited && saved !== undefined ? (
            <p className="text-[var(--scry-muted2)]">
              {t("libraryRules.savedNow", {
                value: ruleValueText(field, saved, t),
              })}
            </p>
          ) : null}
        </div>
      </div>
      <div className="flex min-w-0 flex-wrap items-center gap-2 self-start sm:col-start-2 lg:col-start-3 lg:min-h-8 lg:justify-end">
        {elsewhere ? (
          <DecisionTag
            label={t("libraryRules.changedElsewhere")}
            symbol="alert"
            tone="warning"
          />
        ) : null}
        {source ? <DecisionTag {...source} /> : null}
        {edited || own ? (
          <Button
            variant="ghost"
            size="sm"
            disabled={disabled}
            className="max-sm:min-h-11"
            aria-label={`${edited ? t("settings.renameModelUndo") : inheritLabel}: ${label}`}
            onClick={() => act({ [field]: edited ? undefined : null })}
          >
            <RotateCcw aria-hidden />
            {edited ? t("settings.renameModelUndo") : inheritLabel}
          </Button>
        ) : null}
      </div>
    </div>
  );
}

/** Why the field cannot be saved as it is, or null when it can. */
export function ruleProblemText(
  state: RulesState,
  field: RuleField,
  t: ReturnType<typeof useTranslate>,
): string | null {
  const problem = ruleProblem(state, field);
  if (!problem) return null;
  return problem === "EMPTY"
    ? t("libraryRules.empty")
    : t("libraryRules.notAccepted", {
        value: String(effectiveRule(state, field)?.value),
      });
}

function ruleValueText(
  field: RuleField,
  value: string | readonly string[],
  t: ReturnType<typeof useTranslate>,
): string {
  if (typeof value !== "string") {
    const choices = listChoices(field as ListField, value);
    return choices
      .filter((choice) => value.includes(choice.value))
      .map((choice) => choice.label)
      .join(", ");
  }
  const named: readonly (readonly [string, string])[] =
    field === "audioScope"
      ? AUDIO_SCOPES
      : field === "seasonContainer"
        ? SEASON_CONTAINERS
        : [];
  const key = named.find(([code]) => code === value)?.[1];
  return key ? t(key) : value;
}

function CodeList({
  field,
  labelId,
  selected,
  disabled,
  onChange,
}: {
  field: ListField;
  labelId: string;
  selected: readonly string[];
  disabled: boolean;
  onChange: (codes: string[]) => void;
}) {
  const t = useTranslate();
  const add = useRef<HTMLButtonElement>(null);
  const choices = listChoices(field, selected);
  const label = t(RULE_FIELD_LABELS[field]);
  return (
    <div className="flex flex-wrap items-center gap-2">
      <ul aria-labelledby={labelId} className="contents">
        {choices
          .filter(({ value }) => selected.includes(value))
          .map((choice) => (
            <li
              key={choice.value}
              className="inline-flex min-h-8 items-center gap-1 rounded-full border border-[var(--scry-baccent)] bg-[rgba(var(--scry-accent-rgb),0.16)] ps-3 pe-1 text-sm font-medium text-[var(--scry-accent-text)] max-sm:min-h-11"
            >
              {choice.label}
              <button
                type="button"
                disabled={disabled}
                aria-label={`${t("label.remove")}: ${choice.label}`}
                className="inline-flex size-6 items-center justify-center rounded-full outline-none hover:bg-[var(--scry-hover)] focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50 max-sm:size-11"
                onClick={() => {
                  onChange(selected.filter((code) => code !== choice.value));
                  add.current?.focus();
                }}
              >
                <X className="size-3.5" aria-hidden />
              </button>
            </li>
          ))}
      </ul>
      <Popover>
        <PopoverTrigger asChild>
          <Button
            ref={add}
            id={`library-rules-${field}-add`}
            variant="outline"
            size="sm"
            disabled={disabled}
            className="rounded-full max-sm:min-h-11"
            aria-label={`${t("label.add")}: ${label}`}
          >
            <Plus aria-hidden />
            {t("label.add")}
          </Button>
        </PopoverTrigger>
        <PopoverContent
          align="start"
          aria-label={label}
          className="w-56 border-[var(--scry-border2)] bg-[var(--scry-bg)] p-2"
        >
          <MultiSelectOptionList
            groups={[{ options: choices }]}
            selectedValues={[...selected]}
            onSelectedValuesChange={onChange}
            optionIdPrefix={`library-rules-${field}`}
          />
        </PopoverContent>
      </Popover>
    </div>
  );
}

function ChoiceRadio<T extends string>({
  field,
  labelId,
  value,
  disabled,
  choices,
  onChange,
}: {
  field: RuleField;
  labelId: string;
  value: T | undefined;
  disabled: boolean;
  choices: readonly (readonly [T, string])[];
  onChange: (value: T) => void;
}) {
  const t = useTranslate();
  return (
    <RadioGroup
      aria-labelledby={labelId}
      value={value ?? ""}
      disabled={disabled}
      className="flex flex-wrap gap-x-5 gap-y-1"
      onValueChange={(next) => {
        const choice = choices.find(([code]) => code === next);
        if (choice) onChange(choice[0]);
      }}
    >
      {choices.map(([code, key]) => {
        const id = `library-rules-${field}-${code}`;
        return (
          <div key={code} className="flex items-center gap-2">
            <RadioGroupItem id={id} value={code} />
            <label
              htmlFor={id}
              className="flex min-h-8 items-center text-sm max-sm:min-h-11"
            >
              {t(key)}
            </label>
          </div>
        );
      })}
    </RadioGroup>
  );
}
