"use client";

import { useLocale, useTranslations } from "next-intl";
import type { LedgerEntry } from "@/lib/api/store-ledger";
import { formatMoney } from "@/lib/store/money";
import { Code } from "./ui";

const KNOWN = ["delivery_fee", "failed_attempt_fee", "adjustment", "payout"];

export function useDate() {
  const format = new Intl.DateTimeFormat(useLocale(), { dateStyle: "medium" });
  return (value: string) => format.format(new Date(value));
}

export function EntryList({ entries }: { entries: LedgerEntry[] }) {
  const t = useTranslations("store.earnings");
  const locale = useLocale();
  const date = useDate();
  return (
    <ul className="divide-y divide-glass-border">
      {entries.map((entry) => (
        <li key={entry.id} className="flex items-start justify-between gap-3 py-2">
          <div className="min-w-0">
            <p className="text-sm text-white">{KNOWN.includes(entry.entry_type) ? t(`type.${entry.entry_type}`) : entry.entry_type}</p>
            {entry.awb && <Code>{entry.awb}</Code>}
            {entry.reason && <p className="break-words text-xs text-white/60">{entry.reason}</p>}
            <p className="text-xs text-white/60">{date(entry.occurred_at)}</p>
          </div>
          <bdi className="flex-shrink-0 font-mono text-sm font-semibold text-white">
            {formatMoney(entry.amount_cents, entry.currency, locale)}
          </bdi>
        </li>
      ))}
    </ul>
  );
}
