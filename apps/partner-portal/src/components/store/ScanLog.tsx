"use client";
/** The answer to the latest scan, announced, and this session's scans newest first. */

import { useState } from "react";
import { useLocale, useTranslations } from "next-intl";
import { AlertTriangle, CheckCircle2, Clock, XCircle } from "lucide-react";
import { isolate } from "@/lib/store/isolate";
import type { ScanEntry } from "@/lib/store/scan-session";
import { cn } from "@/lib/design-system/cn";
import { Button, Code, Panel } from "./ui";

const STYLE = {
  sending:     { icon: Clock,         tone: "border-glass-border-bright text-white/70" },
  done:        { icon: CheckCircle2,  tone: "border-green-signal/40 text-green-signal" },
  refused:     { icon: XCircle,       tone: "border-red-signal/40 text-red-signal" },
  unconfirmed: { icon: AlertTriangle, tone: "border-amber-signal/40 text-amber-signal" },
} as const;

interface Props {
  entries: ScanEntry[];
  onRetry: (ref: string) => void;
  /** A better sentence than the code's own, when the screen knows more. */
  explain?: (entry: ScanEntry) => string | undefined;
}

function useSentence(explain: Props["explain"]) {
  const t = useTranslations("store");
  return (entry: ScanEntry) => {
    if (entry.state === "sending") return t("log.sending");
    if (entry.state === "done") {
      if (entry.action === "release") return t("log.done.release", { rider: isolate(entry.riderName ?? t("handover.thisRider")) });
      return t(`log.done.${entry.action === "report" ? entry.kind! : "receive"}`);
    }
    return explain?.(entry) ?? t(`refusal.${entry.refusal}`);
  };
}

function Result({ entry, sentence, onRetry }: { entry: ScanEntry; sentence: string; onRetry: Props["onRetry"] }) {
  const t = useTranslations("store.log");
  const { icon: Icon, tone } = STYLE[entry.state];
  return (
    <div className={cn("flex items-start gap-3 rounded-lg border bg-glass-100 p-3", tone)}>
      <Icon className="mt-0.5 h-5 w-5 flex-shrink-0" aria-hidden="true" />
      <div className="min-w-0 flex-1">
        <p className="flex flex-wrap items-baseline gap-x-2">
          <Code>{entry.awb}</Code>
          <span className="text-xs font-semibold">{t(`state.${entry.state}`)}</span>
        </p>
        <p className="text-sm text-white/80">{sentence}</p>
        {entry.state === "unconfirmed" && (
          <Button className="mt-2" onClick={() => onRetry(entry.ref)}>{t("retry")}</Button>
        )}
      </div>
    </div>
  );
}

export function ScanLog({ entries, onRetry, explain }: Props) {
  const t = useTranslations("store.log");
  const locale = useLocale();
  const sentence = useSentence(explain);
  const [all, setAll] = useState(false);
  const latest = entries[0];
  const bad = latest && (latest.state === "refused" || latest.state === "unconfirmed");
  const time = new Intl.DateTimeFormat(locale, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
  const shown = all ? entries : entries.slice(0, 5);

  return (
    <div className="space-y-3">
      {/* Both regions stay mounted, so a change inside them is read out. */}
      <div role="status">{latest && !bad && <Result entry={latest} sentence={sentence(latest)} onRetry={onRetry} />}</div>
      <div role="alert">{bad && <Result entry={latest} sentence={sentence(latest)} onRetry={onRetry} />}</div>

      <Panel title={t("title")}>
        {entries.length === 0 ? (
          <p className="text-sm text-white/60">{t("empty")}</p>
        ) : (
          <ol className="divide-y divide-glass-border">
            {shown.map((entry) => {
              const { icon: Icon, tone } = STYLE[entry.state];
              return (
                <li key={entry.ref} className="flex items-start gap-3 py-2">
                  <Icon className={cn("mt-1 h-4 w-4 flex-shrink-0", tone.split(" ")[1])} aria-hidden="true" />
                  <div className="min-w-0 flex-1">
                    <Code>{entry.awb}</Code>
                    <p className="text-xs text-white/60">
                      {time.format(new Date(entry.deviceTimestamp))} · {t(`action.${entry.action}`)} · {t(`state.${entry.state}`)}
                    </p>
                    {(entry.state === "refused" || entry.state === "unconfirmed") && (
                      <p className="text-sm text-white/80">{sentence(entry)}</p>
                    )}
                  </div>
                  {entry.state === "unconfirmed" && <Button onClick={() => onRetry(entry.ref)}>{t("retry")}</Button>}
                </li>
              );
            })}
          </ol>
        )}
        {entries.length > 5 && (
          <Button className="mt-2 w-full" onClick={() => setAll((v) => !v)} aria-expanded={all}>
            {all ? t("showLess") : t("showAll", { count: entries.length })}
          </Button>
        )}
      </Panel>
    </div>
  );
}
