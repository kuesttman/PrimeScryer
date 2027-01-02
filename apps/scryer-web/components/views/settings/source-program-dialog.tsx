import { useState } from "react";
import { Trash2 } from "lucide-react";
import { useQuery } from "urql";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  SELECT_CLASS,
  SourceDialog,
  type DialogProps,
} from "@/components/views/settings/acquisition-source-dialogs";
import { useTranslate } from "@/lib/context/translate-context";
import {
  sourceProgramServersQuery,
  type ListedSource,
  type SourceProgramInput,
} from "@/lib/graphql/source-list";
import {
  sourceListErrorMessage,
  sourceProgramDraft,
  sourceProgramInput,
} from "@/lib/utils/source-list";

/** Name, validity and server of an external program. Never a credential. */
export function SourceProgramDialog({
  source,
  onSave,
  onRemove,
  ...dialog
}: DialogProps & {
  source: ListedSource | null;
  onSave: (input: SourceProgramInput) => void;
  onRemove: () => void;
}) {
  const t = useTranslate();
  const [draft, setDraft] = useState(() => sourceProgramDraft(source));
  const [invalidDate, setInvalidDate] = useState(false);
  const [{ data, error, fetching }] = useQuery<{
    externalServers: { id: string; name: string }[];
  }>({ query: sourceProgramServersQuery, requestPolicy: "network-only" });
  const servers = data?.externalServers ?? [];
  const missingServer =
    !!draft.serverId && !servers.some(({ id }) => id === draft.serverId);

  return (
    <SourceDialog
      {...dialog}
      title={t(source ? "sourceList.editProgram" : "sourceList.addProgram")}
      submitLabel={t("label.save")}
      error={
        invalidDate
          ? t("catalogSources.accounts.invalidExpiration")
          : dialog.error
      }
      onSubmit={() => {
        const input = sourceProgramInput(draft, source);
        setInvalidDate(!input);
        if (input) onSave(input);
      }}
    >
      <p className="text-sm text-muted-foreground">
        {t("sourceList.programNote")}
      </p>
      <label className="grid gap-1 text-sm">
        {t("label.name")}
        <Input
          value={draft.name}
          onChange={(event) => setDraft({ ...draft, name: event.target.value })}
          maxLength={120}
          required
          disabled={dialog.busy}
        />
      </label>
      <label className="grid gap-1 text-sm">
        {t("catalogSources.accounts.expiration")}
        <Input
          type="date"
          value={draft.validDate}
          onChange={(event) =>
            setDraft({ ...draft, validDate: event.target.value })
          }
          disabled={dialog.busy}
        />
      </label>
      <label className="grid gap-1 text-sm">
        {t("sourceList.server")}
        <select
          className={SELECT_CLASS}
          value={draft.serverId}
          onChange={(event) =>
            setDraft({ ...draft, serverId: event.target.value })
          }
          disabled={dialog.busy}
          aria-busy={fetching || undefined}
        >
          <option value="">{t("label.none")}</option>
          {missingServer && (
            <option value={draft.serverId}>{draft.serverId}</option>
          )}
          {servers.map(({ id, name }) => (
            <option key={id} value={id}>
              {name}
            </option>
          ))}
        </select>
        {error && (
          <span role="alert" className="text-xs text-destructive">
            {sourceListErrorMessage(error, t("status.failedToLoad"), t)}
          </span>
        )}
      </label>
      <label className="flex items-center gap-2 text-sm max-sm:min-h-11">
        <input
          type="checkbox"
          checked={draft.enabled}
          onChange={(event) =>
            setDraft({ ...draft, enabled: event.target.checked })
          }
          disabled={dialog.busy}
        />
        {t("label.enabled")}
      </label>
      {source && (
        <Button
          type="button"
          variant="outline"
          className="justify-self-start"
          disabled={dialog.busy}
          onClick={onRemove}
        >
          <Trash2 aria-hidden="true" />
          {t("sourceList.removeProgram")}
        </Button>
      )}
    </SourceDialog>
  );
}
