"use client";
/** The applications waiting for approval, oldest first, each leading to its partner. */
import Link from "next/link";
import { useTranslations } from "next-intl";
import type { Application } from "@/lib/api/partner-services";
import { usePermissions } from "@/hooks/usePermissions";
import { useApplications } from "./useApplications";
import { useDay } from "./shared";

export function WaitingLines({ applications, total }: { applications: Application[]; total: number }) {
  const t = useTranslations("partnerServices");
  const day = useDay();
  if (applications.length === 0) return null;

  return (
    <section aria-labelledby="waiting-applications" className="glass rounded-xl border border-glass-border">
      <div className="flex flex-wrap items-baseline justify-between gap-2 px-4 py-3">
        <h2 id="waiting-applications" className="font-heading text-sm font-semibold text-white">{t("waiting.title")}</h2>
        {applications.length < total && (
          <span className="text-xs text-white/60">{t("waiting.cut", { shown: applications.length, total })}</span>
        )}
      </div>
      <ul className="max-h-72 divide-y divide-glass-border overflow-y-auto border-t border-glass-border">
        {applications.map((a) => (
          <li key={`${a.carrier_id}-${a.service}`}>
            <Link
              href={`/carriers/${a.carrier_id}`}
              className="flex min-h-11 flex-wrap items-center gap-x-3 gap-y-1 px-4 py-2 text-sm hover:bg-glass-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-cyan-neon"
            >
              <span className="min-w-0 break-words font-medium text-white"><bdi>{a.carrier_name}</bdi></span>
              <span className="text-cyan-neon">{t(`name.${a.service}`)}</span>
              {a.is_change && <span className="text-xs text-white/60">{t("waiting.change")}</span>}
              {a.submitted_at && <span className="ms-auto text-xs text-white/60">{day(a.submitted_at)}</span>}
            </Link>
          </li>
        ))}
      </ul>
    </section>
  );
}

/** A renewal is a document to check, not an application, so the list above does not hold it. */
export function RenewalsNote() {
  const t = useTranslations("partnerServices.waiting");
  return (
    <Link href="/compliance" className="inline-flex min-h-11 items-center text-sm text-white/60 underline hover:text-white">
      {t("renewals")}
    </Link>
  );
}

export function WaitingList() {
  const t = useTranslations("partnerServices.waiting");
  const { hasPermission } = usePermissions();
  const manages = hasPermission("carriers:manage");
  const { data, total, failed } = useApplications(manages);

  return (
    <>
      {failed && <p role="alert" className="text-sm text-red-signal">{t("failed")}</p>}
      <WaitingLines applications={data} total={total} />
      {manages && <RenewalsNote />}
    </>
  );
}
