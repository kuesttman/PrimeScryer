import {
  AudioLines,
  Ban,
  CircleHelp,
  File,
  Film,
  FolderInput,
  Link,
  Minus,
  Monitor,
  MoveRight,
  Pencil,
  Sun,
  Subtitles,
  TriangleAlert,
  Zap,
} from "lucide-react";

import { IconBadge } from "@/components/common/icon-badge";
import { useTranslate } from "@/lib/context/translate-context";
import {
  decisionTagForCode,
  type DecisionTagSymbol,
  type DecisionTagTone,
} from "@/lib/utils/decision-tags";

const SYMBOLS = {
  alert: TriangleAlert,
  audio: AudioLines,
  block: Ban,
  bolt: Zap,
  dash: Minus,
  file: File,
  film: Film,
  folder: FolderInput,
  link: Link,
  move: MoveRight,
  pencil: Pencil,
  question: CircleHelp,
  screen: Monitor,
  subtitles: Subtitles,
  sun: Sun,
};

export function DecisionTag({
  label,
  symbol,
  tone = "outline",
  count,
}: {
  label: string;
  symbol: DecisionTagSymbol;
  tone?: DecisionTagTone;
  count?: number;
}) {
  return (
    <IconBadge
      icon={SYMBOLS[symbol]}
      label={label}
      tone={tone}
      trailing={
        count === undefined ? null : (
          <span className="border-s border-current/30 ps-1 tabular-nums">
            {count.toLocaleString()}
          </span>
        )
      }
    />
  );
}

export function DecisionCodeTag({
  code,
  count,
}: {
  code: string;
  count?: number;
}) {
  const t = useTranslate();
  const { key, symbol, tone } = decisionTagForCode(code);
  return (
    <DecisionTag
      label={key ? t(key) : code}
      symbol={symbol}
      tone={tone}
      count={count}
    />
  );
}
