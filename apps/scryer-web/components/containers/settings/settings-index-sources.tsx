import { useEffect, useState } from "react";
import { Plus } from "lucide-react";
import { useClient } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Panel } from "@/components/common/panel";
import { Button } from "@/components/ui/button";
import {
  IndexSourceDialog,
  IndexSourceList,
} from "@/components/views/settings/index-sources";
import { useGlobalStatus } from "@/lib/context/global-status-context";
import { useTranslate } from "@/lib/context/translate-context";
import * as api from "@/lib/graphql/index-sources";
import type {
  IndexSource,
  IndexSourceInput,
} from "@/lib/graphql/index-sources";
import {
  indexSourceErrorMessage,
  withIndexSource,
} from "@/lib/utils/index-sources";

export default function SettingsIndexSources({
  canEdit,
}: {
  canEdit: boolean;
}) {
  const t = useTranslate();
  const client = useClient();
  const setGlobalStatus = useGlobalStatus();
  const [sources, setSources] = useState<IndexSource[] | null>(null);
  const [loadError, setLoadError] = useState<unknown>(null);
  const [revision, setRevision] = useState(0);
  const [editing, setEditing] = useState<IndexSource | "new" | null>(null);
  const [removing, setRemoving] = useState<IndexSource | null>(null);
  const [saveError, setSaveError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState<ReadonlySet<string>>(new Set());

  useEffect(() => {
    let current = true;
    void client
      .query<{ indexSources: IndexSource[] }>(
        api.indexSourcesQuery,
        {},
        { requestPolicy: "network-only" },
      )
      .toPromise()
      .then(({ data, error }) => {
        if (!current) return;
        setLoadError(data ? null : (error ?? true));
        if (data) setSources(data.indexSources);
      });
    return () => {
      current = false;
    };
  }, [client, revision]);

  const fail = (error: unknown) =>
    setGlobalStatus(indexSourceErrorMessage(error, t), { level: "ERROR" });
  const keep = (saved: IndexSource) =>
    setSources((list) => withIndexSource(list ?? [], saved));

  async function save(input: IndexSourceInput) {
    if (!editing) return;
    setBusy(true);
    setSaveError(null);
    const { data, error } = await client
      .mutation<{ saved: IndexSource }>(
        editing === "new"
          ? api.createIndexSourceMutation
          : api.updateIndexSourceMutation,
        editing === "new" ? { input } : { id: editing.id, input },
      )
      .toPromise();
    setBusy(false);
    if (!data) {
      setSaveError(error ?? true);
      return;
    }
    keep(data.saved);
    setEditing(null);
    setGlobalStatus(t("setup.saved"), { level: "SUCCESS" });
  }

  async function test({ id }: IndexSource) {
    setTesting((ids) => new Set(ids).add(id));
    const { data, error } = await client
      .mutation<{ saved: IndexSource }>(api.testIndexSourceMutation, { id })
      .toPromise();
    setTesting((ids) => new Set([...ids].filter((other) => other !== id)));
    if (data) keep(data.saved);
    else fail(error);
  }

  async function remove({ id }: IndexSource) {
    setBusy(true);
    const { data, error } = await client
      .mutation<{ removeIndexSource: boolean }>(api.removeIndexSourceMutation, {
        id,
      })
      .toPromise();
    setBusy(false);
    setRemoving(null);
    if (data) setSources((list) => (list ?? []).filter((s) => s.id !== id));
    else fail(error);
  }

  return (
    <>
      <Panel
        title={t("indexSources.title")}
        description={t("indexSources.description")}
        flush={!!sources?.length}
        actions={
          canEdit ? (
            <Button
              size="sm"
              disabled={busy || sources === null}
              onClick={() => {
                setSaveError(null);
                setEditing("new");
              }}
            >
              <Plus aria-hidden />
              {t("indexSources.add")}
            </Button>
          ) : null
        }
      >
        {loadError ? (
          <div role="alert" className="flex flex-wrap items-center gap-3 p-4">
            <p className="text-sm">{indexSourceErrorMessage(loadError, t)}</p>
            <Button
              size="sm"
              variant="outline"
              onClick={() => setRevision((n) => n + 1)}
            >
              {t("label.retry")}
            </Button>
          </div>
        ) : sources === null ? (
          <p role="status" className="text-sm">
            {t("label.loading")}
          </p>
        ) : sources.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t("indexSources.empty")}
          </p>
        ) : (
          <IndexSourceList
            sources={sources}
            canEdit={canEdit}
            busy={busy}
            testing={testing}
            onTest={(source) => void test(source)}
            onEdit={(source) => {
              setSaveError(null);
              setEditing(source);
            }}
            onRemove={setRemoving}
          />
        )}
      </Panel>
      {editing ? (
        <IndexSourceDialog
          source={editing === "new" ? null : editing}
          busy={busy}
          error={saveError ? indexSourceErrorMessage(saveError, t) : null}
          onCancel={() => setEditing(null)}
          onSave={(input) => void save(input)}
        />
      ) : null}
      <ConfirmDialog
        open={removing !== null}
        title={t("indexSources.remove")}
        description={`${removing?.name ?? ""}. ${t("indexSources.removeHelp")}`}
        confirmLabel={t("label.remove")}
        cancelLabel={t("label.cancel")}
        isBusy={busy}
        onCancel={() => setRemoving(null)}
        onConfirm={() => (removing ? remove(removing) : undefined)}
      />
    </>
  );
}
