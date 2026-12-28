"use client";
/** One company: its facts, what can be done with it, and what was done. */
import { useCallback, useEffect, useState } from "react";
import Link from "next/link";
import { useParams } from "next/navigation";
import { useLocale, useTranslations } from "next-intl";
import { button } from "@/components/dialog";
import { CompanyActions } from "@/components/platform/company-actions";
import { FirstAdmin } from "@/components/platform/first-admin";
import { History } from "@/components/platform/history";
import { useRefusalText } from "@/components/platform/session";
import { StateBadge } from "@/components/platform/state-badge";
import { GlassCard } from "@/components/ui/glass-card";
import { NeonBadge } from "@/components/ui/neon-badge";
import { platformApi, type CompanyDetail } from "@/lib/api/platform";
import { utcDay } from "@/lib/platform/view";

export default function CompanyPage() {
  const t = useTranslations("platform");
  const locale = useLocale() === "ar" ? "ar" : "en-GB";
  const refusal = useRefusalText();
  const { id } = useParams<{ id: string }>();
  const [company, setCompany] = useState<CompanyDetail | null>(null);
  const [error, setError] = useState<string | null>(null);

  const reload = useCallback(async () => {
    const fresh = await platformApi.company(id);
    setCompany(fresh);
    return fresh;
  }, [id]);

  const load = useCallback(() => {
    setError(null);
    reload().catch((e) => setError(refusal(e)));
  }, [reload, refusal]);

  useEffect(load, [load]);

  const day = (iso: string | null) => (iso ? utcDay(iso, locale) : t("company.none"));
  const facts: [string, React.ReactNode][] = company
    ? [
        [t("company.address"), company.slug],
        [t("company.region"), company.region ?? t("company.none")],
        [t("company.owner"), <bdi key="owner">{company.owner_email}</bdi>],
        [t("company.plan"), t(`plans.${company.plan}`)],
        [
          t("company.trial"),
          <span key="trial" className="inline-flex flex-wrap items-center gap-2">
            {day(company.trial_ends_at)}
            {company.trial_ended && <NeonBadge variant="amber">{t("list.trialEnded")}</NeonBadge>}
          </span>,
        ],
        [t("company.currency"), company.currency ?? t("company.none")],
        [t("company.staff"), company.staff_count],
        [t("company.created"), day(company.created_at)],
        [t("company.submitted"), day(company.submitted_at)],
        ...(company.review_note ? [[t("company.reviewNote"), <bdi key="review">{company.review_note}</bdi>] as [string, React.ReactNode]] : []),
        ...(company.restriction_note ? [[t("company.restrictionNote"), <bdi key="restriction">{company.restriction_note}</bdi>] as [string, React.ReactNode]] : []),
      ]
    : [];

  return (
    <div className="space-y-4">
      <Link
        href="/platform"
        className="inline-flex min-h-11 items-center rounded text-sm text-cyan-neon hover:underline focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon"
      >
        {t("company.back")}
      </Link>

      {error && (
        <div className="space-y-2">
          <p role="alert" className="text-sm text-red-signal">{error}</p>
          <button type="button" className={button.primary} onClick={load}>{t("retry")}</button>
        </div>
      )}
      {!error && !company && <p role="status" className="text-sm text-white/40">{t("loading")}</p>}

      {company && (
        <>
          <h1 className="flex flex-wrap items-center gap-3 font-heading text-xl font-semibold text-white">
            <span className="min-w-0 break-words">{company.name}</span>
            <StateBadge state={company.state} />
          </h1>
          <FirstAdmin company={company} onReload={reload} />
          <GlassCard>
            <h2 className="mb-3 font-heading text-base font-semibold text-white">{t("company.facts")}</h2>
            <dl className="grid gap-3 text-sm sm:grid-cols-2">
              {facts.map(([name, value]) => (
                <div key={name} className="min-w-0">
                  <dt className="text-xs text-white/60">{name}</dt>
                  <dd className="break-words text-white/80">{value}</dd>
                </div>
              ))}
            </dl>
          </GlassCard>
          <CompanyActions company={company} onReload={reload} />
          <History entries={company.history} />
        </>
      )}
    </div>
  );
}
