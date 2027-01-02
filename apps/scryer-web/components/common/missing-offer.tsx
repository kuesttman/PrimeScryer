import { useState } from "react";

import { DecisionTag } from "@/components/common/decision-tag";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { formatBytes } from "@/lib/utils/activity-utils";
import { formatUiDateTime } from "@/lib/utils/date-format";
import { formatBitrateBps } from "@/lib/utils/media-info-format";

const STALE_AFTER_MS = 48 * 60 * 60 * 1000;

const DOUBTS = {
  NUMBERING: "missingOffer.numbering",
  IDENTITY: "missingOffer.identity",
  DURATION: "missingOffer.duration",
  OTHER: "missingOffer.other",
} as const;

const LANGUAGES = {
  DUAL: "missingOffer.dual",
  DUBBED: "missingOffer.dubbed",
  SUBTITLED: "missingOffer.subtitled",
  ORIGINAL: "missingOffer.original",
} as const;

export type MissingOffer = {
  sourceName: string;
  doubt: keyof typeof DOUBTS | null;
  state: "NONE" | "QUEUED" | "DELIVERED";
  height: number | null;
  bitrateKbps: number | null;
  videoCodec: string | null;
  container: string | null;
  language: keyof typeof LANGUAGES | null;
  sizeBytes: number | null;
  fileName: string;
};

export type MissingOfferIndex = {
  builtAt: string;
  offers: number;
  unmatched: number;
};

/** Where one missing item could come from, or that nothing has it. */
export function MissingOfferLine({ offer }: { offer: MissingOffer | null }) {
  const t = useTranslate();
  if (!offer) {
    return (
      <div className="mt-1">
        <DecisionTag label={t("missingOffer.noSource")} symbol="dash" />
      </div>
    );
  }
  const details = [
    offer.height && `${offer.height}p`,
    offer.language && t(LANGUAGES[offer.language]),
    offer.videoCodec?.toUpperCase(),
    offer.container?.toUpperCase(),
    offer.bitrateKbps && formatBitrateBps(offer.bitrateKbps * 1000),
    offer.sizeBytes && formatBytes(offer.sizeBytes),
  ].filter(Boolean);
  return (
    <div className="mt-1 min-w-0 space-y-1 text-sm">
      <div className="flex flex-wrap items-center gap-2">
        {offer.doubt ? (
          <DecisionTag
            label={t("missingOffer.check")}
            symbol="question"
            tone="warning"
          />
        ) : (
          <DecisionTag
            label={t("missingOffer.certain")}
            symbol="link"
            tone="positive"
          />
        )}
        {offer.state !== "NONE" && (
          <DecisionTag
            label={t(
              offer.state === "QUEUED"
                ? "missingOffer.queued"
                : "missingOffer.delivered",
            )}
            symbol={offer.state === "QUEUED" ? "move" : "folder"}
            tone="info"
          />
        )}
        <span>{offer.sourceName}</span>
        {details.length > 0 && (
          <span className="text-muted-foreground">{details.join(" · ")}</span>
        )}
      </div>
      <p className="break-all text-muted-foreground">
        {offer.doubt && `${t(DOUBTS[offer.doubt])} · `}
        {offer.fileName}
      </p>
    </div>
  );
}

/** When the sources were last listed, and whether that is too long ago. */
export function MissingOfferIndexLine({
  index,
}: {
  index: MissingOfferIndex | null;
}) {
  const t = useTranslate();
  const dateFormat = useUiDateTimeFormat();
  const [now] = useState(() => Date.now());
  if (!index) {
    return (
      <p className="text-sm text-muted-foreground">{t("missingOffer.never")}</p>
    );
  }
  return (
    <div className="space-y-1 text-sm text-muted-foreground">
      <p>
        {t("missingOffer.index", {
          date: formatUiDateTime(index.builtAt, dateFormat, {
            fallback: index.builtAt,
          }),
          count: index.offers.toLocaleString(),
        })}
        {index.unmatched > 0 &&
          ` · ${t("missingOffer.unmatched", {
            count: index.unmatched.toLocaleString(),
          })}`}
      </p>
      {now - Date.parse(index.builtAt) > STALE_AFTER_MS && (
        <p className="text-amber-600 dark:text-amber-300">
          {t("missingOffer.stale")}
        </p>
      )}
    </div>
  );
}
