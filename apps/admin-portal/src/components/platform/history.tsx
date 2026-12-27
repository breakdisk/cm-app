"use client";
/** Who changed what about a company, when, and why. */
import { useLocale, useTranslations } from "next-intl";
import { GlassCard } from "@/components/ui/glass-card";
import type { HistoryEntry } from "@/lib/api/platform";
import { PLANS, STATES, historyChanges, utcDay, utcTime, type Change } from "@/lib/platform/view";

const ACTIONS = [
  "approved", "rejected", "restricted", "closed", "reopened", "plan_set",
  "admin_invited", "admin_invitation_renewed", "admin_invitation_cancelled",
] as const;

export function History({ entries }: { entries: HistoryEntry[] }) {
  const t = useTranslations("platform");
  const locale = useLocale();
  const dates = locale === "ar" ? "ar" : "en-GB";
  // Kept in their own direction inside a right-to-left line.
  const v = (chunks: React.ReactNode) => <bdi>{chunks}</bdi>;

  function value(field: Change["field"], raw: string | null): string {
    if (raw === null) return t("company.none");
    if (field === "trial_ends_at") return utcDay(raw, dates);
    const state = STATES.find((s) => s === raw);
    if (field === "state" && state) return t(`state.${state}`);
    const plan = PLANS.find((p) => p === raw);
    if (field === "plan" && plan) return t(`plans.${plan}`);
    return raw;
  }

  return (
    <GlassCard>
      <h2 className="mb-3 font-heading text-base font-semibold text-white">{t("history.title")}</h2>
      {entries.length === 0 && <p className="text-sm text-white/60">{t("history.empty")}</p>}
      <ol className="divide-y divide-white/[0.06]">
        {entries.map((entry) => {
          const action = ACTIONS.find((a) => entry.action === `company.${a}`) ?? "other";
          return (
            <li key={entry.id} className="space-y-1 py-3 text-sm first:pt-0 last:pb-0">
              <p className="font-medium text-white">{t(`history.${action}`)}</p>
              <p className="break-words text-xs text-white/50">
                {t.rich("history.by", { email: entry.actor_email, v })} · <bdi>{utcTime(entry.created_at, dates)}</bdi>
              </p>
              {historyChanges(entry).map((c) => (
                <p key={c.field} className="break-words text-white/70">
                  {t.rich(c.from === c.to ? "history.unchanged" : "history.change", { field: t(`history.fields.${c.field}`), from: value(c.field, c.from), to: value(c.field, c.to), v })}
                </p>
              ))}
              {entry.reason && <p className="break-words text-white/70">{t.rich("history.reason", { reason: entry.reason, v })}</p>}
            </li>
          );
        })}
      </ol>
    </GlassCard>
  );
}
