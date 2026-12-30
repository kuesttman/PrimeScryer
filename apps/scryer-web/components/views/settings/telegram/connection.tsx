import { useEffect, useMemo, useRef, useState } from "react";
import { QrCode, Smartphone } from "lucide-react";
import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Panel } from "@/components/common/panel";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useTranslate } from "@/lib/context/translate-context";
import * as api from "@/lib/graphql/telegram";
import type { RunAction } from "@/lib/hooks/use-telegram";
import {
  clock,
  loginStep,
  qrPath,
  remaining,
  restoreTelegramFocus,
  type TelegramStatus,
} from "@/lib/utils/telegram";

type Props = {
  status: TelegramStatus;
  run: RunAction;
  busy: boolean;
  waiting: boolean;
  now: number;
};

function Credentials({ run, busy }: { run: RunAction; busy: boolean }) {
  const t = useTranslate();
  const id = useRef<HTMLInputElement>(null);
  const hash = useRef<HTMLInputElement>(null);
  return (
    <form
      autoComplete="off"
      className="flex flex-wrap items-end gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        const apiId = Number(id.current?.value);
        const apiHash = hash.current?.value;
        event.currentTarget.reset();
        void run(api.credentialsMutation, { apiId, apiHash });
      }}
    >
      <div className="min-w-0 flex-1 basis-40 space-y-1.5">
        <Label htmlFor="tg-api-id">{t("telegram.apiId")}</Label>
        <Input
          ref={id}
          id="tg-api-id"
          type="password"
          inputMode="numeric"
          pattern="[1-9][0-9]{0,9}"
          maxLength={10}
          required
          ignorePasswordManagers
          disabled={busy}
        />
      </div>
      <div className="min-w-0 flex-1 basis-64 space-y-1.5">
        <Label htmlFor="tg-api-hash">{t("telegram.apiHash")}</Label>
        <Input
          ref={hash}
          id="tg-api-hash"
          type="password"
          pattern="[a-fA-F0-9]{32}"
          maxLength={32}
          required
          ignorePasswordManagers
          disabled={busy}
        />
      </div>
      <Button type="submit" disabled={busy}>
        {t("label.save")}
      </Button>
    </form>
  );
}

function LoginInput({
  step,
  run,
  disabled,
}: {
  step: "IDLE" | "CODE" | "PASSWORD";
  run: RunAction;
  disabled: boolean;
}) {
  const t = useTranslate();
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (
      step !== "IDLE" &&
      !disabled &&
      document.activeElement === document.body
    )
      input.current?.focus();
  }, [step, disabled]);
  const fields = {
    IDLE: ["telegram.number", "telegram.send", api.loginMutation, "phone"],
    CODE: ["telegram.code", "telegram.verify", api.codeMutation, "code"],
    PASSWORD: [
      "telegram.password",
      "auth.signIn",
      api.passwordMutation,
      "password",
    ],
  } as const;
  const [label, action, mutation, key] = fields[step];
  return (
    <form
      autoComplete="off"
      className="max-w-sm space-y-3"
      onSubmit={(event) => {
        event.preventDefault();
        const value = input.current?.value;
        event.currentTarget.reset();
        void run(mutation, { [key]: value });
      }}
    >
      <Label htmlFor="tg-challenge">{t(label)}</Label>
      <Input
        id="tg-challenge"
        ref={input}
        type={step === "IDLE" ? "tel" : "password"}
        inputMode={step === "CODE" ? "numeric" : undefined}
        required
        ignorePasswordManagers
        disabled={disabled}
        maxLength={step === "PASSWORD" ? 256 : 32}
      />
      <Button type="submit" disabled={disabled}>
        {t(action)}
      </Button>
    </form>
  );
}

function QrChallenge({ uri }: { uri: string | null }) {
  const t = useTranslate();
  const qr = useMemo(() => qrPath(uri), [uri]);
  return (
    <div className="flex flex-wrap items-center gap-5">
      {qr ? (
        <svg
          viewBox={"0 0 " + qr.size + " " + qr.size}
          role="img"
          aria-label={t("telegram.qr")}
          shapeRendering="crispEdges"
          className="size-44 max-w-full rounded-lg bg-white"
        >
          <path d={qr.path} fill="black" />
        </svg>
      ) : (
        <p role="status">
          {t(
            uri
              ? "telegram.refusal.invalidResponse"
              : "telegram.refusal.qrExpired",
          )}
        </p>
      )}
      <ol className="min-w-0 flex-1 basis-64 list-decimal space-y-2 ps-5 text-sm">
        <li>{t("telegram.open")}</li>
        <li>{t("telegram.devices")}</li>
        <li>{t("telegram.scan")}</li>
        <li className="text-muted-foreground">{t("telegram.twoStep")}</li>
      </ol>
    </div>
  );
}

export function TelegramConnection({ status, busy, waiting, run, now }: Props) {
  const t = useTranslate();
  const [confirm, setConfirm] = useState<"disconnect" | "forget" | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const confirmedTarget = useRef<HTMLElement | null>(null);
  const [phone, setPhone] = useState(false);
  const { telegramConnection: account, telegramLogin: login } = status;
  if (!login) return null;
  const pending = account.revocationPending;
  const disabled = busy || status.telegramDiscovery.running;
  const action = t(pending ? "telegram.forget" : "telegram.disconnect");
  const choice = pending ? "forget" : "disconnect";
  const disconnect = (
    <>
      <Button
        size="sm"
        variant="outline"
        disabled={disabled}
        ref={trigger}
        onClick={() => setConfirm(choice)}
      >
        {action}
      </Button>
      <ConfirmDialog
        open={confirm === choice}
        title={action}
        description={t(pending ? "telegram.confirmForget" : "telegram.confirm")}
        confirmLabel={action}
        cancelLabel={t("label.cancel")}
        confirmDisabled={disabled}
        onCancel={() => setConfirm(null)}
        onCloseAutoFocus={(event) => {
          const target = confirmedTarget.current;
          if (!target) return;
          confirmedTarget.current = null;
          event.preventDefault();
          if (document.activeElement === document.body)
            target.focus({ preventScroll: true });
        }}
        onConfirm={() => {
          // The trigger may be disabled or gone by the time Radix closes.
          confirmedTarget.current =
            trigger.current?.closest<HTMLElement>("[data-telegram-focus]") ??
            null;
          setConfirm(null);
          return run(api.logoutMutation, { forget: confirm === "forget" });
        }}
      />
    </>
  );
  if (pending)
    return (
      <div className="space-y-3 rounded-xl border bg-muted/40 p-4">
        <p role="alert" className="text-sm text-[var(--scry-warning-text)]">
          {t("telegram.refusal.logoutUnconfirmed")}
        </p>
        <div className="flex flex-wrap gap-2">
          <Button
            size="sm"
            ref={disabled ? undefined : restoreTelegramFocus}
            disabled={disabled}
            onClick={() => void run(api.logoutMutation, { forget: false })}
          >
            {t("telegram.retryLogout")}
          </Button>
          {disconnect}
        </div>
      </div>
    );
  if (account.connected)
    return (
      <Panel
        title={t("telegram.connected")}
        description={t("telegram.secure")}
        actions={disconnect}
      >
        <div className="flex flex-wrap items-center gap-3">
          <Badge tone="positive">{t("lists.accounts.connected")}</Badge>
          {account.publicName && <bdi>@{account.publicName}</bdi>}
          {account.configured && (
            <span className="text-sm text-muted-foreground">
              {t("telegram.stored")}
            </span>
          )}
        </div>
      </Panel>
    );

  const step = loginStep(login, now);
  const total = remaining(login.expiresAt, now);
  const seconds =
    step === "QR" ? Math.min(total, remaining(login.qrExpiresAt, now)) : total;
  return (
    <div className="space-y-4">
      {step === "IDLE" && (
        <Panel title={t("telegram.credentials")}>
          {account.configured ? (
            <details>
              <summary className="cursor-pointer text-sm">
                {t("telegram.stored")} · {t("label.edit")}
              </summary>
              <div className="mt-3">
                <Credentials busy={busy} run={run} />
              </div>
            </details>
          ) : (
            <Credentials busy={busy} run={run} />
          )}
        </Panel>
      )}
      {account.configured && (
        <Panel title={t("telegram.signIn")} bodyClassName="space-y-4">
          {step === "IDLE" && (
            <div className="flex flex-wrap gap-2">
              <Button
                disabled={busy}
                variant={!phone ? "default" : "outline"}
                aria-pressed={!phone}
                onClick={() => setPhone(false)}
              >
                <QrCode aria-hidden />
                {t("telegram.qr")}
              </Button>
              <Button
                disabled={busy}
                variant={phone ? "default" : "outline"}
                aria-pressed={phone}
                onClick={() => setPhone(true)}
              >
                <Smartphone aria-hidden />
                {t("telegram.phone")}
              </Button>
            </div>
          )}
          {step === "IDLE" && !phone && (
            <Button
              disabled={busy || waiting}
              onClick={() => void run(api.loginMutation)}
            >
              {t("telegram.showQr")}
            </Button>
          )}
          {(step === "QR" || step === "QR_EXPIRED") && (
            <QrChallenge uri={step === "QR" ? login.qrUrl : null} />
          )}
          {(step === "CODE" ||
            step === "PASSWORD" ||
            (step === "IDLE" && phone)) && (
            <LoginInput
              key={step}
              step={step}
              run={run}
              disabled={busy || waiting}
            />
          )}
          {step === "EXPIRED" && (
            <p role="status">{t("telegram.refusal.loginExpired")}</p>
          )}
          {step !== "IDLE" && (
            <div className="flex flex-wrap items-center gap-4">
              {seconds > 0 && step !== "QR_EXPIRED" && (
                <span role="timer" className="text-sm tabular-nums">
                  {t("telegram.expires", { time: clock(seconds) })}
                </span>
              )}
              <Button
                variant="outline"
                ref={busy ? undefined : restoreTelegramFocus}
                disabled={busy}
                onClick={() => void run(api.cancelMutation)}
              >
                {t("label.cancel")}
              </Button>
            </div>
          )}
        </Panel>
      )}
    </div>
  );
}
