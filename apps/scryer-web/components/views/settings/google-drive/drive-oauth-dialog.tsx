import * as React from "react";
import { useClient } from "urql";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { useTranslate } from "@/lib/context/translate-context";
import {
  beginDriveOAuthMutation,
  finishDriveOAuthMutation,
} from "@/lib/graphql/drive";
import {
  isMfaStepUpRequiredError,
  userFacingGraphQlErrorMessage,
} from "@/lib/graphql/error-message";
import {
  DRIVE_MAX_KEY_FILE_BYTES,
  driveAccountStatus,
  driveOAuthClientInput,
  settleDriveAction,
  type DriveAccount,
  type DriveOAuthStart,
} from "@/lib/utils/drive";

export function DriveOAuthDialog({
  account,
  writeConsent,
  onCloseAutoFocus,
  onClose,
  onConnected,
}: {
  account?: DriveAccount;
  writeConsent?: DriveOAuthStart;
  onCloseAutoFocus?: (event: Event) => void;
  onClose: () => void;
  onConnected: () => void;
}) {
  const t = useTranslate();
  const client = useClient();
  const [manual, setManual] = React.useState(false);
  const [pending, setPending] = React.useState<DriveOAuthStart | null>(
    writeConsent ?? null,
  );
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const revoked = account && driveAccountStatus(account) === "revoked";
  const message = (failure: unknown) =>
    userFacingGraphQlErrorMessage(failure, t("drive.actionFailed"), t);

  const begin = async (data: FormData | null) => {
    setBusy(true);
    setError(null);
    let credentials: string | null = null;
    if (data) {
      const file = data.get("json");
      let json = "";
      if (file instanceof File) {
        if (file.size > DRIVE_MAX_KEY_FILE_BYTES) {
          setError(t("error.reason.DRIVE_KEY_FILE_TOO_LARGE"));
          setBusy(false);
          return;
        }
        try {
          json = await file.text();
        } catch {
          setError(t("drive.upload.unreadable", { file: file.name }));
          setBusy(false);
          return;
        }
      }
      credentials = driveOAuthClientInput(
        json,
        String(data.get("clientId") ?? ""),
        String(data.get("clientSecret") ?? ""),
      );
      if (!credentials) {
        setError(t("error.reason.DRIVE_OAUTH_CLIENT_INVALID"));
        setBusy(false);
        return;
      }
    }
    const result = await settleDriveAction<DriveOAuthStart>(
      () =>
        client
          .mutation<{ beginDriveOAuth?: DriveOAuthStart }>(
            beginDriveOAuthMutation,
            {
              accountId: account?.id ?? null,
              client: credentials,
              allowAccountChange: Boolean(account && !revoked),
            },
          )
          .toPromise(),
      "beginDriveOAuth",
    );
    setBusy(false);
    if (result.ok) setPending(result.value);
    else setError(message(result.error));
  };

  const finish = async (flowId: string, response: string) => {
    setBusy(true);
    setError(null);
    const result = await settleDriveAction<boolean>(
      () =>
        client
          .mutation<{ finishDriveOAuth?: boolean }>(finishDriveOAuthMutation, {
            flowId,
            response,
          })
          .toPromise(),
      "finishDriveOAuth",
    );
    setBusy(false);
    if (result.ok) {
      onConnected();
      return;
    }
    // Step-up refusals occur before the server consumes the authorization.
    if (!isMfaStepUpRequiredError(result.error)) setPending(null);
    setError(message(result.error));
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <DialogContent
        className="max-h-[calc(100dvh-2rem)] overflow-y-auto"
        onCloseAutoFocus={onCloseAutoFocus}
      >
        <DialogHeader>
          <DialogTitle>
            {t(
              writeConsent
                ? "drive.write.enable"
                : revoked
                  ? "drive.oauth.reconnect"
                  : account
                    ? "drive.oauth.replace"
                    : "drive.oauth.connect",
            )}
          </DialogTitle>
          <DialogDescription>
            {pending
              ? t("drive.oauth.returnHelp")
              : writeConsent && account
                ? t("drive.write.confirm", { email: account.email })
                : t("drive.oauth.clientHelp")}
          </DialogDescription>
        </DialogHeader>
        {error ? (
          <p role="alert" className="text-sm text-[var(--scry-danger-text)]">
            {error}
          </p>
        ) : null}
        {pending ? (
          <form
            key="return"
            className="grid gap-4"
            onSubmit={(event) => {
              event.preventDefault();
              if (busy) return;
              const form = event.currentTarget;
              const response = String(
                new FormData(form).get("response") ?? "",
              ).trim();
              if (!response) return;
              form.reset();
              void finish(pending.flowId, response);
            }}
          >
            <Button asChild variant="outline" className="justify-self-start">
              <a
                href={pending.authorizationUrl}
                target="_blank"
                rel="noreferrer"
              >
                {t("oauth.authorize")}
              </a>
            </Button>
            <label className="grid gap-1 text-sm">
              {t("drive.oauth.callback")}
              <Input
                name="response"
                type="password"
                autoComplete="off"
                required
                disabled={busy}
              />
            </label>
            <DialogFooter>
              <Button
                type="button"
                variant="secondary"
                onClick={onClose}
                disabled={busy}
              >
                {t("label.cancel")}
              </Button>
              <Button type="submit" disabled={busy}>
                {t(busy ? "label.loading" : "label.save")}
              </Button>
            </DialogFooter>
          </form>
        ) : writeConsent ? (
          <DialogFooter>
            <Button type="button" variant="secondary" onClick={onClose}>
              {t("label.close")}
            </Button>
          </DialogFooter>
        ) : (
          <form
            key="client"
            className="grid gap-4"
            onSubmit={(event) => {
              event.preventDefault();
              if (busy) return;
              const form = event.currentTarget;
              const data = new FormData(form);
              form.reset();
              void begin(data);
            }}
          >
            <div className="flex flex-wrap gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={busy}
                aria-pressed={!manual}
                onClick={() => setManual(false)}
              >
                {t("drive.oauth.clientJson")}
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={busy}
                aria-pressed={manual}
                onClick={() => setManual(true)}
              >
                {t("lists.providerApps.clientId")}
              </Button>
            </div>
            {manual ? (
              <>
                <label className="grid gap-1 text-sm">
                  {t("lists.providerApps.clientId")}
                  <Input
                    name="clientId"
                    autoComplete="off"
                    required
                    disabled={busy}
                  />
                </label>
                <label className="grid gap-1 text-sm">
                  {t("lists.providerApps.clientSecret")}
                  <Input
                    name="clientSecret"
                    type="password"
                    autoComplete="off"
                    required
                    disabled={busy}
                  />
                </label>
              </>
            ) : (
              <label className="grid gap-1 text-sm">
                {t("drive.oauth.clientJson")}
                <Input
                  name="json"
                  type="file"
                  accept=".json,application/json"
                  required
                  disabled={busy}
                />
              </label>
            )}
            <DialogFooter>
              <Button
                type="button"
                variant="secondary"
                onClick={onClose}
                disabled={busy}
              >
                {t("label.cancel")}
              </Button>
              {account ? (
                <Button
                  type="button"
                  variant="outline"
                  disabled={busy}
                  onClick={() => void begin(null)}
                >
                  {t("drive.oauth.useSaved")}
                </Button>
              ) : null}
              <Button type="submit" disabled={busy}>
                {t(busy ? "label.loading" : "auth.continue")}
              </Button>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}
