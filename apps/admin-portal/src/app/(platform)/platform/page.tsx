"use client";
/** Every company on the platform; those waiting for approval first. */
import { useCallback, useEffect, useState } from "react";
import Link from "next/link";
import { useLocale, useTranslations } from "next-intl";
import { button, field } from "@/components/dialog";
import { usePlatform, useRefusalText } from "@/components/platform/session";
import { StateBadge } from "@/components/platform/state-badge";
import { GlassCard } from "@/components/ui/glass-card";
import { NeonBadge } from "@/components/ui/neon-badge";
import { platformApi, type CompanyRow } from "@/lib/api/platform";
import { cn } from "@/lib/design-system/cn";
import { adminHelp, utcDay, type CompanyState } from "@/lib/platform/view";

const TABS = [
  { key: "waiting", state: "under_review" },
  { key: "active", state: "active" },
  { key: "restricted", state: "restricted" },
  { key: "closed", state: "closed" },
  { key: "all", state: undefined },
] as const satisfies ReadonlyArray<{ key: string; state: CompanyState | undefined }>;

type Tab = (typeof TABS)[number]["key"];

/** The most the server gives in one answer. */
const PAGE = 100;

const link = "rounded text-cyan-neon hover:underline focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon";

export default function CompaniesPage() {
  const t = useTranslations("platform");
  const locale = useLocale() === "ar" ? "ar" : "en-GB";
  const refusal = useRefusalText();
  const { me } = usePlatform();
  const [tab, setTab] = useState<Tab>("waiting");
  const [q, setQ] = useState("");
  const [rows, setRows] = useState<CompanyRow[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [waiting, setWaiting] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let stale = false;
    setRows(null);
    setError(null);
    // Waits for a pause in typing.
    const timer = setTimeout(() => {
      platformApi
        .companies({ state: TABS.find((x) => x.key === tab)!.state, q: q.trim() })
        .then((found) => { if (!stale) setRows(found); })
        .catch((e) => { if (!stale) setError(refusal(e)); });
    }, q ? 300 : 0);
    return () => { stale = true; clearTimeout(timer); };
  }, [tab, q, attempt, refusal]);

  useEffect(() => {
    platformApi
      .companies({ state: "under_review" })
      .then((found) => setWaiting(found.length >= PAGE ? `${PAGE}+` : String(found.length)))
      .catch(() => setWaiting(null));
  }, [attempt]);

  const trial = (c: CompanyRow) => (
    <span className="inline-flex flex-wrap items-center gap-2">
      <span className="whitespace-nowrap">{c.trial_ends_at ? utcDay(c.trial_ends_at, locale) : t("company.none")}</span>
      {c.trial_ended && <NeonBadge variant="amber">{t("list.trialEnded")}</NeonBadge>}
    </span>
  );
  const noAdmin = (c: CompanyRow) =>
    adminHelp(c, me.level) !== "none" && <NeonBadge variant="amber">{t("admin.badge")}</NeonBadge>;
  const since = (c: CompanyRow) => utcDay(c.submitted_at ?? c.created_at, locale);

  return (
    <div className="space-y-4">
      <h1 className="font-heading text-xl font-semibold text-white">{t("list.title")}</h1>
      {me.level === "owner" && <ApprovalSwitch />}

      <div role="group" aria-label={t("list.tabs")} className="flex flex-wrap gap-2">
        {TABS.map((x) => (
          <button
            key={x.key}
            type="button"
            aria-pressed={tab === x.key}
            onClick={() => setTab(x.key)}
            className={cn(tab === x.key ? button.primary : button.plain, tab === x.key && "underline underline-offset-4")}
          >
            {x.key === "waiting" || x.key === "all" ? t(`list.${x.key}`) : t(`state.${x.key}`)}
            {x.key === "waiting" && waiting !== null && (
              <span className="rounded-full bg-amber-surface px-2 text-xs text-amber-signal">{waiting}</span>
            )}
          </button>
        ))}
      </div>

      <label className="block text-xs font-medium text-white/60">
        {t("list.search")}
        <input className={field} type="search" value={q} onChange={(e) => setQ(e.target.value)} />
      </label>

      {error && (
        <div className="space-y-2">
          <p role="alert" className="text-sm text-red-signal">{error}</p>
          <button type="button" className={button.primary} onClick={() => setAttempt((n) => n + 1)}>{t("retry")}</button>
        </div>
      )}
      {!error && rows === null && <p role="status" className="text-sm text-white/40">{t("loading")}</p>}
      {rows?.length === 0 && <p className="text-sm text-white/40">{t("list.empty")}</p>}

      {rows && rows.length > 0 && (
        <>
          <ul className="space-y-3 md:hidden">
            {rows.map((c) => (
              <li key={c.id}>
                <Link
                  href={`/platform/companies/${c.id}`}
                  className="glass block space-y-2 rounded-2xl p-4 text-sm text-white/60 focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon"
                >
                  <span className="flex flex-wrap items-center gap-2">
                    <span className="min-w-0 break-words font-medium text-white">{c.name}</span>
                    <StateBadge state={c.state} />
                    {noAdmin(c)}
                  </span>
                  <span className="block">{t("list.plan")}: {t(`plans.${c.plan}`)}</span>
                  <span className="block">{t("list.trial")}: {trial(c)}</span>
                  <span className="block">{t("list.since")}: {since(c)} · {t("list.staffCount", { count: c.staff_count })}</span>
                </Link>
              </li>
            ))}
          </ul>
          <GlassCard padding="none" className="hidden overflow-x-auto md:block">
            <table className="w-full text-sm">
              <thead className="text-xs text-white/60">
                <tr>
                  {(["company", "state", "plan", "trial", "staff", "since"] as const).map((h) => (
                    <th key={h} scope="col" className="px-4 py-3 text-start font-medium">{t(`list.${h}`)}</th>
                  ))}
                </tr>
              </thead>
              <tbody className="divide-y divide-white/[0.06] text-white/70">
                {rows.map((c) => (
                  <tr key={c.id}>
                    <td className="px-4 py-3 [overflow-wrap:anywhere]">
                      <Link href={`/platform/companies/${c.id}`} className={cn(link, "inline-flex min-h-10 items-center")}>{c.name}</Link>
                    </td>
                    <td className="px-4 py-3">
                      <span className="flex flex-wrap items-center gap-1"><StateBadge state={c.state} />{noAdmin(c)}</span>
                    </td>
                    <td className="px-4 py-3">{t(`plans.${c.plan}`)}</td>
                    <td className="px-4 py-3">{trial(c)}</td>
                    <td className="px-4 py-3">{c.staff_count}</td>
                    <td className="whitespace-nowrap px-4 py-3">{since(c)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </GlassCard>
          {rows.length >= PAGE && <p role="status" className="text-xs text-white/50">{t("list.more")}</p>}
        </>
      )}
    </div>
  );
}

function ApprovalSwitch() {
  const t = useTranslations("platform");
  const refusal = useRefusalText();
  const { reloadMe } = usePlatform();
  const [on, setOn] = useState<boolean | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const read = useCallback(() => {
    platformApi.settings().then((s) => setOn(s.review_new_companies)).catch((e) => setError(refusal(e)));
  }, [refusal]);
  useEffect(read, [read]);

  async function flip() {
    setBusy(true);
    setError(null);
    try {
      setOn((await platformApi.setSettings(!on)).review_new_companies);
    } catch (e) {
      setError(refusal(e));
      reloadMe();
    } finally {
      setBusy(false);
    }
  }

  return (
    <GlassCard>
      {on !== null && (
        <>
          <button
            type="button"
            role="switch"
            aria-checked={on}
            disabled={busy}
            onClick={() => void flip()}
            className="flex min-h-11 w-full items-center justify-between gap-3 rounded-lg text-start text-sm font-medium text-white focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon disabled:opacity-50"
          >
            <span>{t("approval.label")}</span>
            <span
              className={cn(
                "shrink-0 rounded-full border px-3 py-1 text-xs",
                on ? "border-green-signal/40 bg-green-surface text-green-signal" : "border-glass-border bg-glass-200 text-white/60",
              )}
            >
              {t(on ? "approval.onWord" : "approval.offWord")}
            </span>
          </button>
          <p className="mt-2 text-xs text-white/50">{t(on ? "approval.on" : "approval.off")}</p>
        </>
      )}
      {on === null && !error && <p role="status" className="text-sm text-white/40">{t("loading")}</p>}
      {error && <p role="alert" className="mt-2 text-sm text-red-signal">{error}</p>}
      {error && on === null && (
        <button type="button" className={`${button.primary} mt-2`} onClick={() => { setError(null); read(); }}>
          {t("retry")}
        </button>
      )}
    </GlassCard>
  );
}
