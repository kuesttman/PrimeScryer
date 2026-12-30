import * as React from "react";
import { ArrowDown, ArrowUp, FolderOpen, Trash2 } from "lucide-react";
import { useClient } from "urql";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { SingleSelectField } from "@/components/ui/select";
import { useTranslate } from "@/lib/context/translate-context";
import {
  hasGraphQlErrorReason,
  userFacingGraphQlErrorMessage,
} from "@/lib/graphql/error-message";
import {
  cancelIntakeBatchMutation,
  currentIntakeBatchQuery,
  deleteIntakeProfileMutation,
  intakeBatchQuery,
  intakeItemsQuery,
  intakeProfilesQuery,
  pauseIntakeBatchMutation,
  previewIntakeFilterPageQuery,
  resumeIntakeBatchMutation,
  saveIntakeProfileMutation,
  startIntakePreviewMutation,
} from "@/lib/graphql/intake";
import { useBackoffPoller } from "@/lib/hooks/use-backoff-poller";
import { formatBytes } from "@/lib/utils/activity-utils";
import type { DriveRoot } from "@/lib/utils/drive";
import { DRIVE_REFUSAL_KEYS } from "@/lib/utils/drive-refusal-keys";
import {
  EXAMPLE_INTAKE_RULE,
  type IntakeDraft,
  type IntakeRule,
  mergeIntakePage,
  sameIntakeDraft,
} from "@/lib/utils/intake-draft";
import type { ExecutionRun } from "@/lib/utils/intake-execution-run";
import { INTAKE_REFUSAL_KEYS } from "@/lib/utils/intake-refusal-keys";

import {
  DriveFolderPickerDialog,
  type DrivePlace,
} from "./drive-folder-picker-dialog";
import { IntakeIdentificationPanel } from "./intake-identification-panel";
import {
  MUTED_TEXT_CLASS,
  PANEL_CLASS,
  PANEL_HEADER_CLASS,
  PANEL_TITLE_CLASS,
} from "./panel-classes";

type Counts = {
  ruleMatches: number[];
  defaultMatches: number;
  prunedDirectories: number;
  admittedBytes: number;
};
type Preview = Counts & {
  items: { id: string; name: string }[];
  nextCursor: string | null;
};
type Batch = Counts & {
  id: string;
  state: "SCANNING" | "PAUSED" | "READY" | "FAILED" | "CANCELLED";
  revision: number;
  observed: number;
  unusable: number;
  reason: string | null;
};
type SavedDraft = IntakeDraft & {
  folderName: string | null;
  folderPath: string | null;
};
type IntakeFolder = DrivePlace & { path: string | null };

// The server refuses a longer name or one with control characters. The name is
// only shown, so the scan goes on without it and the folder ID takes its place.
function displayFolderName(name: string): string | null {
  return /\p{Cc}/u.test(name) || new TextEncoder().encode(name).length > 255
    ? null
    : name;
}
type Profile = SavedDraft & { id: string; name: string };
type ProfilePage = { items: Profile[]; nextCursor: string | null };
type Tracked = { id: string; draft: IntakeDraft; folder: IntakeFolder };
type Current = SavedDraft & { batch: Batch };
type Decision = "INCLUDED" | "EXCLUDED" | "UNUSABLE";
type Item = {
  driveFileId: string;
  name: string | null;
  parentPath: string | null;
  reason: string | null;
};
type ItemPage = { items: Item[]; nextCursor: string | null };
type RuleRow = { key: string; rule: IntakeRule };

const DECISION_LABELS = {
  INCLUDED: "intake.included",
  EXCLUDED: "intake.excluded",
  UNUSABLE: "intake.unusable",
} as const;
const DELAYS_MS = [1_000, 2_000, 4_000, 8_000];
const STATUS_LABEL = {
  SCANNING: "intake.scanning",
  PAUSED: "jobs.status.paused",
  READY: "label.ready",
  FAILED: "jobs.status.failed",
  CANCELLED: "jobs.status.cancelled",
} as const;
const STATE_COMMANDS = {
  pause: [pauseIntakeBatchMutation, "pauseIntakeBatch"],
  resume: [resumeIntakeBatchMutation, "resumeIntakeBatch"],
  cancel: [cancelIntakeBatchMutation, "cancelIntakeBatch"],
} as const;

function newKey(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

function makeRows(rules: IntakeRule[]): RuleRow[] {
  return rules.map((rule) => ({ key: newKey(), rule }));
}

function Summary({ counts }: { counts: Counts }) {
  const t = useTranslate();
  return (
    <dl className="flex flex-wrap gap-x-5 gap-y-2 tabular-nums">
      {[
        [t("intake.defaultFiles"), counts.defaultMatches.toLocaleString()],
        [t("intake.prunedFolders"), counts.prunedDirectories.toLocaleString()],
        [t("intake.admittedSize"), formatBytes(counts.admittedBytes)],
      ].map(([label, value]) => (
        <div key={label}>
          <dt className={MUTED_TEXT_CLASS}>{label}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

function InventoryItems({ batchId }: { batchId: string }) {
  const client = useClient();
  const t = useTranslate();
  const decisionId = React.useId();
  const [decision, setDecision] = React.useState<Decision>("INCLUDED");
  const [page, setPage] = React.useState<ItemPage | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);

  const readItems = async (selection: Decision, after?: string) => {
    setLoading(true);
    setError(null);
    if (!after) setPage(null);
    try {
      const result = await client
        .query<{ intakeItems: ItemPage }>(
          intakeItemsQuery,
          { batchId, after, decision: selection },
          { requestPolicy: "network-only" },
        )
        .toPromise();
      if (!result.data) throw result.error;
      const next = result.data.intakeItems;
      setPage((previous) =>
        after && previous
          ? {
              items: [...previous.items, ...next.items],
              nextCursor: next.nextCursor,
            }
          : next,
      );
    } catch (error) {
      setError(
        userFacingGraphQlErrorMessage(error, t("drive.actionFailed"), t),
      );
    } finally {
      setLoading(false);
    }
  };

  return (
    <details
      className="space-y-2"
      onToggle={(event) => {
        if (event.currentTarget.open && !loading) void readItems(decision);
      }}
    >
      <summary className="cursor-pointer font-medium">
        {t("intake.items")}
      </summary>
      <SingleSelectField
        id={decisionId}
        label={t("label.filter")}
        size="sm"
        value={decision}
        disabled={loading}
        options={[
          { value: "INCLUDED", label: t(DECISION_LABELS.INCLUDED) },
          { value: "EXCLUDED", label: t(DECISION_LABELS.EXCLUDED) },
          { value: "UNUSABLE", label: t(DECISION_LABELS.UNUSABLE) },
        ]}
        onValueChange={(value) => {
          const selection = value as Decision;
          setDecision(selection);
          void readItems(selection);
        }}
      />
      {loading ? <p role="status">{t("label.loading")}</p> : null}
      {error ? (
        <div>
          <p role="alert">{error}</p>
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={loading}
            onClick={() =>
              void readItems(decision, page?.nextCursor ?? undefined)
            }
          >
            {t("label.retry")}
          </Button>
        </div>
      ) : null}
      {page?.items.length === 0 ? <p>{t("label.none")}</p> : null}
      {page?.items.length ? (
        <ul className="max-h-56 overflow-auto break-all">
          {page.items.map((item) => (
            <li key={item.driveFileId} className="py-1">
              <div>
                {item.parentPath ? (
                  <span className={MUTED_TEXT_CLASS}>
                    {item.parentPath.replace(/\/$/, "")}/
                  </span>
                ) : null}
                {item.name ?? item.driveFileId}
              </div>
              {item.reason ? (
                <p className={MUTED_TEXT_CLASS}>
                  {t(
                    INTAKE_REFUSAL_KEYS[item.reason] ??
                      DRIVE_REFUSAL_KEYS[item.reason] ??
                      "drive.actionFailed",
                  )}
                </p>
              ) : null}
            </li>
          ))}
        </ul>
      ) : null}
      {page?.nextCursor && !error ? (
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={loading}
          onClick={() => void readItems(decision, page.nextCursor ?? undefined)}
        >
          {t("label.loadMore")}
        </Button>
      ) : null}
    </details>
  );
}

export function IntakeInventoryPanel({
  roots,
  writeEnabled,
  onApproved,
}: {
  roots: DriveRoot[];
  writeEnabled: boolean;
  onApproved: (run: ExecutionRun) => void;
}) {
  const client = useClient();
  const t = useTranslate();
  const [restoring, setRestoring] = React.useState(true);
  const [restoreError, setRestoreError] = React.useState<string | null>(null);
  const [tracked, setTracked] = React.useState<Tracked | null>(null);
  const [rootId, setRootId] = React.useState("");
  const [folder, setFolder] = React.useState<IntakeFolder | null>(null);
  const [rows, setRows] = React.useState<RuleRow[]>([]);
  const [picker, setPicker] = React.useState(false);
  const [preview, setPreview] = React.useState<Preview | null>(null);
  const [batch, setBatch] = React.useState<Batch | null>(null);
  const [profileName, setProfileName] = React.useState("");
  const [profiles, setProfiles] = React.useState<ProfilePage | null>(null);
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [notice, setNotice] = React.useState<string | null>(null);
  const attempt = React.useRef<{
    draft: IntakeDraft;
    folder: IntakeFolder;
    key: string;
  } | null>(null);

  const root = roots.find((candidate) => candidate.folderId === rootId);
  const draft =
    root && folder
      ? { rootId, folderId: folder.id, rules: rows.map((row) => row.rule) }
      : null;
  const currentBatch =
    batch && draft && tracked && sameIntakeDraft(draft, tracked.draft)
      ? batch
      : null;
  const active =
    tracked !== null &&
    (!batch || batch.state === "SCANNING" || batch.state === "PAUSED");
  const blocked = restoring || busy || active;
  const showError = React.useCallback(
    (error: unknown) => {
      setError(
        userFacingGraphQlErrorMessage(error, t("drive.actionFailed"), t),
      );
    },
    [t],
  );

  const poll = useBackoffPoller(DELAYS_MS, async () => {
    if (!tracked) return false;
    const result = await client
      .query<{ intakeBatch: Batch }>(
        intakeBatchQuery,
        { id: tracked.id },
        { requestPolicy: "network-only" },
      )
      .toPromise();
    if (!result.data) {
      if (
        hasGraphQlErrorReason(
          result.error,
          "INTAKE_BATCH_NOT_FOUND",
          "VALIDATION_ERROR",
        )
      ) {
        setTracked((current) => (current?.id === tracked.id ? null : current));
        setBatch((current) => (current?.id === tracked.id ? null : current));
        showError(result.error);
        return false;
      }
      if (!batch) showError(result.error);
      return true;
    }
    const next = result.data.intakeBatch;
    setBatch((current) => {
      if (
        current &&
        (current.id !== next.id || current.revision > next.revision)
      )
        return current;
      return next;
    });
    return next.state === "SCANNING";
  });
  const watching =
    tracked !== null && (batch === null || batch.state === "SCANNING");
  React.useEffect(() => {
    if (watching) poll.restart();
    return () => poll.stop();
  }, [watching, poll]);

  React.useEffect(() => {
    if (!restoring) return;
    let cancelled = false;
    void (async () => {
      try {
        const result = await client
          .query<{ currentIntakeBatch: Current | null }>(
            currentIntakeBatchQuery,
            {},
            { requestPolicy: "network-only" },
          )
          .toPromise();
        if (cancelled) return;
        if (result.error || !result.data) throw result.error;
        const current = result.data.currentIntakeBatch;
        if (current) {
          const { batch, rootId, folderId, folderName, folderPath, rules } =
            current;
          const folder = {
            id: folderId,
            name: folderName ?? folderId,
            path: folderPath,
          };
          setTracked({
            id: batch.id,
            draft: { rootId, folderId, rules },
            folder,
          });
          setRootId(rootId);
          setFolder(folder);
          setRows(makeRows(rules));
          setBatch(batch);
        }
      } catch (error) {
        if (!cancelled) {
          setRestoreError(
            userFacingGraphQlErrorMessage(error, t("drive.actionFailed"), t),
          );
        }
      } finally {
        if (!cancelled) setRestoring(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [client, restoring, t]);

  const action = async (run: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await run();
    } catch (error) {
      showError(error);
    } finally {
      setBusy(false);
    }
  };

  const readPreview = (after?: string) => {
    if (!draft) return;
    void action(async () => {
      const result = await client
        .query<{ previewIntakeFilterPage: Preview }>(
          previewIntakeFilterPageQuery,
          { input: { ...draft, after } },
          { requestPolicy: "network-only" },
        )
        .toPromise();
      if (!result.data) throw result.error;
      setPreview(result.data.previewIntakeFilterPage);
    });
  };

  const start = () => {
    if (!draft || !folder || !root) return;
    void action(async () => {
      if (!attempt.current || !sameIntakeDraft(draft, attempt.current.draft)) {
        attempt.current = {
          key: newKey(),
          draft,
          folder: folder.id === root.driveId ? { ...folder, path: "" } : folder,
        };
      }
      const { key, folder: requestedFolder } = attempt.current;
      const result = await client
        .mutation<{ startIntakePreview: Batch }>(startIntakePreviewMutation, {
          input: {
            ...draft,
            folderName: displayFolderName(requestedFolder.name),
            folderPath: requestedFolder.path,
            requestId: key,
          },
        })
        .toPromise();
      if (!result.data) throw result.error;
      const started = result.data.startIntakePreview;
      attempt.current = null;
      setRestoreError(null);
      setBatch(started);
      setTracked({ id: started.id, draft, folder: requestedFolder });
    });
  };

  const change = (command: keyof typeof STATE_COMMANDS) => {
    if (!batch) return;
    void action(async () => {
      const [document, field] = STATE_COMMANDS[command];
      const result = await client
        .mutation<Record<typeof field, Batch>>(document, { batchId: batch.id })
        .toPromise();
      if (!result.data) throw result.error;
      setBatch(result.data[field]);
    });
  };

  const readProfiles = async (after?: string) => {
    const result = await client
      .query<{ intakeProfiles: ProfilePage }>(
        intakeProfilesQuery,
        { after },
        { requestPolicy: "network-only" },
      )
      .toPromise();
    if (!result.data) throw result.error;
    const next = result.data.intakeProfiles;
    setProfiles((previous) => mergeIntakePage(after ? previous : null, next));
  };

  const saveProfile = () => {
    if (!currentBatch || currentBatch.state !== "READY") return;
    void action(async () => {
      const result = await client
        .mutation<{ saveIntakeProfile: { id: string } }>(
          saveIntakeProfileMutation,
          {
            batchId: currentBatch.id,
            expectedRevision: currentBatch.revision,
            name: profileName,
          },
        )
        .toPromise();
      if (!result.data) throw result.error;
      setNotice(t("intake.profileSaved"));
      if (profiles) await readProfiles();
    });
  };

  const removeProfile = (id: string) =>
    void action(async () => {
      const result = await client
        .mutation<{ deleteIntakeProfile: boolean }>(
          deleteIntakeProfileMutation,
          { id },
        )
        .toPromise();
      if (!result.data) throw result.error;
      await readProfiles();
    });

  const editRows = (updated: RuleRow[]) => {
    setRows(updated);
    setPreview(null);
  };
  const move = (index: number, offset: number) => {
    const next = [...rows];
    [next[index], next[index + offset]] = [next[index + offset], next[index]];
    editRows(next);
  };
  const patch = (key: string, change: Partial<IntakeRule>) =>
    editRows(
      rows.map((row) =>
        row.key === key ? { ...row, rule: { ...row.rule, ...change } } : row,
      ),
    );
  const canRun =
    draft !== null && rows.every(({ rule }) => rule.pattern.trim().length > 0);

  return (
    <section
      className={`${PANEL_CLASS} min-w-0`}
      aria-labelledby="intake-title"
    >
      <div className={PANEL_HEADER_CLASS}>
        <h2 id="intake-title" className={PANEL_TITLE_CLASS}>
          {t("intake.title")}
        </h2>
      </div>
      <div className="space-y-4 p-4">
        <div className="grid items-end gap-2 sm:grid-cols-2">
          <SingleSelectField
            id="intake-drive"
            label={t("drive.picker.sharedDrives")}
            value={rootId}
            disabled={blocked}
            placeholder={t("intake.chooseDrive")}
            options={roots.map((entry) => ({
              value: entry.folderId,
              label: entry.driveName,
            }))}
            onValueChange={(id) => {
              setRootId(id);
              const selected = roots.find((entry) => entry.folderId === id);
              setFolder(
                selected && selected.driveId === id
                  ? { id, name: selected.folderName, path: "" }
                  : null,
              );
              setPreview(null);
            }}
          />
          <Button
            type="button"
            variant="outline"
            disabled={!root || blocked}
            className="h-auto min-h-9 min-w-0 justify-start whitespace-normal break-all text-left"
            onClick={() => setPicker(true)}
          >
            <FolderOpen aria-hidden="true" />{" "}
            {folder ? folder.path || folder.name : t("intake.chooseFolder")}
          </Button>
        </div>
        {picker && root ? (
          <DriveFolderPickerDialog
            initialPath={[{ id: root.driveId, name: root.driveName }]}
            scope={{
              driveId: root.driveId,
              within: { id: root.folderId, name: root.folderName },
              title:
                root.folderId === root.driveId
                  ? t("intake.chooseFolder")
                  : `${t("intake.chooseFolder")} · ${root.folderName}`,
              description: t("intake.folderHelp"),
            }}
            saving={false}
            error={null}
            onChoose={(_, id, name, path) => {
              setFolder({ id, name, path });
              setPreview(null);
              setPicker(false);
            }}
            onRevoked={() => setPicker(false)}
            onClose={() => setPicker(false)}
          />
        ) : null}

        <fieldset disabled={blocked} className="space-y-2">
          <legend className="mb-2 font-medium">{t("intake.filters")}</legend>
          <p className={MUTED_TEXT_CLASS}>{t("intake.firstRule")}</p>
          <ol className="space-y-2">
            {rows.map(({ key, rule }, index) => (
              <li key={key} className="min-w-0 space-y-2 rounded-md border p-2">
                <div className="grid gap-2 sm:grid-cols-3">
                  <SingleSelectField
                    id={`intake-${key}-action`}
                    label={t("intake.action")}
                    size="sm"
                    value={rule.action}
                    onValueChange={(value) =>
                      patch(key, { action: value as IntakeRule["action"] })
                    }
                    options={[
                      { value: "INCLUDE", label: t("intake.include") },
                      { value: "EXCLUDE", label: t("filterBuilder.exclude") },
                    ]}
                  />
                  <SingleSelectField
                    id={`intake-${key}-target`}
                    label={t("label.type")}
                    size="sm"
                    value={rule.target}
                    onValueChange={(value) =>
                      patch(key, { target: value as IntakeRule["target"] })
                    }
                    options={[
                      { value: "FILE", label: t("transcoding.compare.file") },
                      { value: "DIRECTORY", label: t("intake.folder") },
                    ]}
                  />
                  <SingleSelectField
                    id={`intake-${key}-syntax`}
                    label={t("intake.syntax")}
                    size="sm"
                    value={rule.syntax}
                    onValueChange={(value) =>
                      patch(key, { syntax: value as IntakeRule["syntax"] })
                    }
                    options={[
                      { value: "GLOB", label: "Glob" },
                      { value: "REGEX", label: "Regex" },
                    ]}
                  />
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <Input
                    aria-label={t("intake.pattern")}
                    placeholder={t("intake.pattern")}
                    value={rule.pattern}
                    className="min-w-32 flex-1 font-mono"
                    maxLength={512}
                    onChange={(event) =>
                      patch(key, { pattern: event.target.value })
                    }
                  />
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    disabled={index === 0}
                    aria-label={t("label.moveUp")}
                    onClick={() => move(index, -1)}
                  >
                    <ArrowUp aria-hidden="true" />
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    disabled={index + 1 === rows.length}
                    aria-label={t("label.moveDown")}
                    onClick={() => move(index, 1)}
                  >
                    <ArrowDown aria-hidden="true" />
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    aria-label={t("label.remove")}
                    onClick={() =>
                      editRows(rows.filter((row) => row.key !== key))
                    }
                  >
                    <Trash2 aria-hidden="true" />
                  </Button>
                </div>
                {preview || currentBatch ? (
                  <p className={`flex flex-wrap gap-x-4 ${MUTED_TEXT_CLASS}`}>
                    {preview ? (
                      <span>
                        {t("intake.pageMatches", {
                          count: (
                            preview.ruleMatches[index] ?? 0
                          ).toLocaleString(),
                        })}
                      </span>
                    ) : null}
                    {currentBatch ? (
                      <span>
                        {t("intake.scanMatches", {
                          count: (
                            currentBatch.ruleMatches[index] ?? 0
                          ).toLocaleString(),
                        })}
                      </span>
                    ) : null}
                  </p>
                ) : null}
              </li>
            ))}
          </ol>
          <div className="flex flex-wrap gap-2">
            <Button
              type="button"
              size="sm"
              variant="secondary"
              disabled={rows.length >= 32}
              onClick={() =>
                editRows([
                  ...rows,
                  ...makeRows([{ ...EXAMPLE_INTAKE_RULE, pattern: "" }]),
                ])
              }
            >
              {t("intake.addRule")}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={rows.length >= 32}
              onClick={() =>
                editRows([...rows, ...makeRows([EXAMPLE_INTAKE_RULE])])
              }
            >
              {t("intake.example")}
            </Button>
          </div>
        </fieldset>

        <div className="flex flex-wrap gap-2">
          <Button
            type="button"
            variant="secondary"
            disabled={!canRun || blocked}
            onClick={() => readPreview()}
          >
            {t("intake.testPage")}
          </Button>
          <Button type="button" disabled={!canRun || blocked} onClick={start}>
            {t("intake.start")}
          </Button>
          {batch?.state === "SCANNING" ? (
            <Button
              type="button"
              variant="secondary"
              disabled={busy}
              onClick={() => change("pause")}
            >
              {t("activity.jobs.pause")}
            </Button>
          ) : null}
          {batch?.state === "PAUSED" ? (
            <Button
              type="button"
              variant="secondary"
              disabled={busy}
              onClick={() => change("resume")}
            >
              {t("activity.jobs.resume")}
            </Button>
          ) : null}
          {batch && active ? (
            <Button
              type="button"
              variant="outline"
              disabled={busy}
              onClick={() => change("cancel")}
            >
              {t("label.cancel")}
            </Button>
          ) : null}
        </div>

        {(restoring || busy || (active && batch === null)) && !error ? (
          <p role="status" className={MUTED_TEXT_CLASS}>
            {t("label.loading")}
          </p>
        ) : null}
        {error ? (
          <p role="alert" className="text-[var(--scry-danger-text)]">
            {error}
          </p>
        ) : null}
        {restoreError ? (
          <div className="flex flex-wrap items-center gap-2">
            <p role="alert" className="text-[var(--scry-danger-text)]">
              {restoreError}
            </p>
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={busy || active}
              onClick={() => {
                setRestoreError(null);
                setRestoring(true);
              }}
            >
              {t("label.retry")}
            </Button>
          </div>
        ) : null}
        {notice ? <p role="status">{notice}</p> : null}
        {preview ? (
          <div className="space-y-2 rounded-md border p-3">
            <h4 className="font-medium">{t("intake.pageTest")}</h4>
            <Summary counts={preview} />
            <ul
              className={`max-h-36 overflow-auto break-all ${MUTED_TEXT_CLASS}`}
            >
              {preview.items.map((item) => (
                <li key={item.id}>{item.name}</li>
              ))}
            </ul>
            {preview.nextCursor ? (
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={busy}
                onClick={() => readPreview(preview.nextCursor ?? undefined)}
              >
                {t("label.loadMore")}
              </Button>
            ) : null}
          </div>
        ) : null}
        {batch ? (
          <div className="space-y-2 rounded-md border p-3">
            <h4 className="font-medium">{t(STATUS_LABEL[batch.state])}</h4>
            <p className={MUTED_TEXT_CLASS}>
              {t("intake.observed", { count: batch.observed.toLocaleString() })}
            </p>
            {batch.reason ? (
              <p role="status">
                {t(
                  INTAKE_REFUSAL_KEYS[batch.reason] ??
                    DRIVE_REFUSAL_KEYS[batch.reason] ??
                    "drive.actionFailed",
                )}
              </p>
            ) : null}
            <Summary counts={batch} />
            {batch.unusable > 0 ? (
              <p role="status" className="text-[var(--scry-warning-text)]">
                {t("intake.unusableNotice", {
                  count: batch.unusable.toLocaleString(),
                })}
              </p>
            ) : null}
            <InventoryItems key={batch.id} batchId={batch.id} />
            {currentBatch?.state === "READY" && tracked && root ? (
              <IntakeIdentificationPanel
                key={currentBatch.id}
                batchId={currentBatch.id}
                revision={currentBatch.revision}
                sourceFolder={tracked.folder.name}
                sourceFolderPath={
                  tracked.folder.id === root.driveId ? "" : tracked.folder.path
                }
                drive={root}
                writeEnabled={writeEnabled}
                onApproved={onApproved}
                roots={roots}
              />
            ) : null}
            {currentBatch?.state === "READY" ? (
              <form
                className="flex flex-wrap gap-2"
                onSubmit={(event) => {
                  event.preventDefault();
                  saveProfile();
                }}
              >
                <Input
                  aria-label={t("intake.profileName")}
                  placeholder={t("intake.profileName")}
                  className="min-w-36 flex-1"
                  value={profileName}
                  maxLength={128}
                  onChange={(event) => setProfileName(event.target.value)}
                />
                <Button type="submit" disabled={busy || !profileName.trim()}>
                  {t("intake.saveFilters")}
                </Button>
              </form>
            ) : null}
          </div>
        ) : null}
        <div className="space-y-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={busy}
            onClick={() => void action(() => readProfiles())}
          >
            {t("intake.profiles")}
          </Button>
          {profiles ? (
            <ul className="space-y-1">
              {profiles.items.map((profile) => (
                <li
                  key={profile.id}
                  className="flex min-w-0 items-center gap-2"
                >
                  <Button
                    type="button"
                    variant="ghost"
                    className="h-auto min-w-0 whitespace-normal break-all text-left"
                    disabled={
                      blocked ||
                      !roots.some((entry) => entry.folderId === profile.rootId)
                    }
                    onClick={() => {
                      setRootId(profile.rootId);
                      setFolder({
                        id: profile.folderId,
                        name: profile.folderName ?? profile.folderId,
                        path: profile.folderPath,
                      });
                      setProfileName(profile.name);
                      editRows(makeRows(profile.rules));
                    }}
                  >
                    {profile.name}
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    disabled={busy}
                    aria-label={t("label.delete")}
                    onClick={() => removeProfile(profile.id)}
                  >
                    <Trash2 aria-hidden="true" />
                  </Button>
                </li>
              ))}
            </ul>
          ) : null}
          {profiles?.nextCursor ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={() =>
                void action(() =>
                  readProfiles(profiles.nextCursor ?? undefined),
                )
              }
            >
              {t("label.loadMore")}
            </Button>
          ) : null}
        </div>
      </div>
    </section>
  );
}
