"use client";
import { useTranslations } from "next-intl";
import type { ScanEntry } from "@/lib/stores/scans";
import { Empty, StateTag, btn, useDates } from "./ui";

export function ScanList({ entries, onRetry }: { entries: ScanEntry[]; onRetry: (id: string) => void }) {
  const t = useTranslations("stores");
  const date = useDates();
  if (entries.length === 0) return <Empty>{t("noScans")}</Empty>;

  return (
    <ul className="divide-y divide-glass-border" aria-live="polite">
      {entries.map((e) => (
        <li key={e.id} className="space-y-1 py-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <bdi className="min-w-0 break-all font-mono text-sm text-white">{e.body.awb}</bdi>
            <StateTag tone={e.state === "done" ? "good" : e.state === "failed" ? "bad" : "waiting"}>
              {t(`scanState.${e.state === "failed" && e.unanswered ? "unknown" : e.state}`)}
            </StateTag>
          </div>
          <p className="text-xs text-white/40">
            {t(`action.${e.action}`)}
            {e.storeName && <> · <bdi>{e.storeName}</bdi></>} · <bdi>{date(e.body.device_timestamp)}</bdi>
          </p>
          {e.state === "failed" && e.errorKey && (
            <div className="space-y-2">
              <p className="text-sm text-red-signal">{t(e.errorKey)}</p>
              <button type="button" className={btn.secondary} onClick={() => onRetry(e.id)}>
                {t("retryScan", { awb: e.body.awb })}
              </button>
            </div>
          )}
        </li>
      ))}
    </ul>
  );
}
