"use client";
import { useTranslations } from "next-intl";
import { AlertTriangle, CheckCircle2 } from "lucide-react";
import type { Member, Rate, Store } from "@/lib/api/stores";
import type { TenantUser } from "@/lib/api/identity";
import { activationBlockers } from "@/lib/stores/checklist";
import { Panel, useDates } from "./ui";

export function Checklist({
  store, members, accounts, rates, hubDropFeeMissing,
}: {
  store: Store;
  members: Member[];
  accounts?: TenantUser[];
  rates: Rate[];
  /** True only when the fee was read and none is in force. The server does not require it to activate. */
  hubDropFeeMissing?: boolean;
}) {
  const t = useTranslations("stores");
  const date = useDates();
  const blockers = activationBlockers(store, members, accounts);
  // The newest first, so the last future one starts soonest.
  const upcoming = rates.filter((r) => new Date(r.effective_from).getTime() > Date.now()).at(-1);

  return (
    <Panel title={t("checklistTitle")}>
      {blockers.length === 0 && !hubDropFeeMissing ? (
        <p className="flex items-start gap-2 text-sm text-green-signal">
          <CheckCircle2 size={16} className="mt-0.5 shrink-0" aria-hidden />
          {t("checklistReady")}
        </p>
      ) : (
        <ul className="space-y-2">
          {blockers.map((b) => (
            <li key={b} className="flex items-start gap-2 text-sm text-amber-signal">
              <AlertTriangle size={16} className="mt-0.5 shrink-0" aria-hidden />
              <span>
                {t(`blocker.${b}`)}
                {b === "rate" && upcoming && <> {t("upcomingRate", { date: date(upcoming.effective_from) })}</>}
              </span>
            </li>
          ))}
          {hubDropFeeMissing && store.status !== "offboarded" && (
            <li className="flex items-start gap-2 text-sm text-amber-signal">
              <AlertTriangle size={16} className="mt-0.5 shrink-0" aria-hidden />
              <span>{t("blocker.hubDropFee")}</span>
            </li>
          )}
        </ul>
      )}
      {!accounts && store.status !== "offboarded" && <p className="mt-3 text-xs text-white/40">{t("checklistAccountNote")}</p>}
    </Panel>
  );
}
