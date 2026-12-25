"use client";
/** Card sales of one partner: a read-only table, cards below 640 px. */
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { useLocale, useTranslations } from "next-intl";
import { GlassCard } from "@/components/ui/glass-card";
import {
  CARD_SALES_PER_PAGE, answered, emptyPanel, failed, loading, saleLines, type CardLine, type CardSalesPage, type Panel,
} from "@/lib/api/card-sales";
import { formatMoney } from "@/lib/stores/money";

const TYPES = ["card_sale", "commission", "refund", "commission_returned", "adjustment", "payout", "commission_paid_in"];
const button =
  "min-h-11 rounded-lg border border-glass-border bg-glass-100 px-4 text-xs text-white/80 hover:text-white focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-300 aria-disabled:cursor-not-allowed aria-disabled:opacity-40";

/** The balances and the lines of one page. */
export function CardSalesBody({ data }: { data: CardSalesPage }) {
  const t = useTranslations("cardSales");
  const locale = useLocale();
  const blank = (words: string) => (
    <>
      <span aria-hidden>-</span>
      <span className="sr-only">{words}</span>
    </>
  );
  const money = (cents: number | null, currency: string) =>
    cents === null ? blank(t("notHere")) : <bdi>{formatMoney(cents, currency, locale)}</bdi>;
  const dates = new Intl.DateTimeFormat(locale, { dateStyle: "medium" });
  const day = (value: string) => {
    const d = new Date(value);
    return Number.isNaN(d.getTime()) ? value : dates.format(d);
  };
  const percent = (bps: number | null) => (bps === null ? null : `${bps / 100}%`);
  const describe = (line: Extract<CardLine, { kind: "other" }>) =>
    [TYPES.includes(line.type) ? t(`type.${line.type}`) : line.type, line.reason].filter(Boolean).join(": ");

  const lines = saleLines(data.data);
  // With one page there is no other page for the missing half to be on.
  const half = data.total > CARD_SALES_PER_PAGE && lines.some((l) => l.kind === "sale" && l.share === null);

  return (
    <>
      {data.balances.length > 0 && (
        <dl className="flex flex-wrap gap-x-6 gap-y-1">
          {data.balances.map((b) => (
            <div key={b.currency}>
              <dt className="text-xs text-white/50">{t("balance", { currency: b.currency })}</dt>
              <dd className="font-mono text-lg font-semibold text-white">{money(b.balance_cents, b.currency)}</dd>
            </div>
          ))}
        </dl>
      )}

      {lines.length === 0 && <p className="py-3 text-sm text-white/50">{t("empty")}</p>}

      {lines.length > 0 && (
        <>
          <table className="hidden w-full text-start text-[13px] text-white/70 sm:table">
            <caption className="sr-only">{t("title")}</caption>
            <thead className="text-[11px] uppercase tracking-wider text-white/40">
              <tr>
                <th scope="col" className="py-2 pe-3 text-start font-medium">{t("date")}</th>
                <th scope="col" className="py-2 pe-3 text-start font-medium">{t("tracking")}</th>
                <th scope="col" className="py-2 pe-3 text-end font-medium">{t("paid")}</th>
                <th scope="col" className="py-2 pe-3 text-end font-medium">{t("commission")}</th>
                <th scope="col" className="py-2 text-end font-medium">{t("share")}</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-white/5">
              {lines.map((line) => (
                <tr key={line.key}>
                  <td className="py-2 pe-3">{day(line.at)}</td>
                  <td className="break-all py-2 pe-3 font-mono">{line.awb ?? blank(t("none"))}</td>
                  {line.kind === "sale" ? (
                    <>
                      <td className="py-2 pe-3 text-end font-mono">{money(line.paid, line.currency)}</td>
                      <td className="py-2 pe-3 text-end font-mono">
                        {money(line.commission, line.currency)}
                        {percent(line.commissionBps) && <span className="ms-1 text-white/40">({percent(line.commissionBps)})</span>}
                      </td>
                      <td className="py-2 text-end font-mono font-semibold text-white">{money(line.share, line.currency)}</td>
                    </>
                  ) : (
                    <>
                      <td colSpan={2} className="break-words py-2 pe-3">{describe(line)}</td>
                      <td className="py-2 text-end font-mono font-semibold text-white">{money(line.amount, line.currency)}</td>
                    </>
                  )}
                </tr>
              ))}
            </tbody>
          </table>

          <ul aria-label={t("title")} className="space-y-2 sm:hidden">
            {lines.map((line) => (
              <li key={line.key} className="space-y-1 rounded-lg border border-glass-border p-3 text-[13px] text-white/70">
                <div className="flex flex-wrap justify-between gap-x-3">
                  <span className="break-all font-mono text-white">{line.awb ?? blank(t("none"))}</span>
                  <span className="text-white/50">{day(line.at)}</span>
                </div>
                {line.kind === "sale" ? (
                  <dl className="space-y-1">
                    {([
                      [t("paid"), line.paid],
                      [percent(line.commissionBps) ? `${t("commission")} (${percent(line.commissionBps)})` : t("commission"), line.commission],
                      [t("share"), line.share],
                    ] as const).map(([label, cents]) => (
                      <div key={label} className="flex justify-between gap-3">
                        <dt className="text-white/50">{label}</dt>
                        <dd className="font-mono text-white">{money(cents, line.currency)}</dd>
                      </div>
                    ))}
                  </dl>
                ) : (
                  <div className="flex justify-between gap-3">
                    <span className="min-w-0 break-words">{describe(line)}</span>
                    <span className="shrink-0 font-mono text-white">{money(line.amount, line.currency)}</span>
                  </div>
                )}
              </li>
            ))}
          </ul>
          {half && <p className="text-xs text-white/50">{t("halfNote")}</p>}
        </>
      )}
    </>
  );
}

export function CardSalesView({ panel, children, onRetry, onPage }: {
  panel: Panel;
  children?: ReactNode;
  onRetry: () => void;
  onPage: (page: number) => void;
}) {
  const t = useTranslations("cardSales");
  const { data, page, busy } = panel;

  if (!panel.shown) return null;

  const pages = data ? Math.max(1, Math.ceil(data.total / CARD_SALES_PER_PAGE)) : 1;
  // aria-disabled, not disabled: a disabled button drops the keyboard focus.
  const step = (to: number, label: string) => {
    const off = busy || to < 1 || to > pages;
    return (
      <button type="button" className={button} aria-disabled={off} onClick={() => { if (!off) onPage(to); }}>{label}</button>
    );
  };

  return (
    <GlassCard padding="none">
      <section aria-labelledby="card-sales-title" aria-busy={busy} className="min-w-0 space-y-3 p-4 sm:p-5">
        <h2 id="card-sales-title" className="font-heading text-base font-semibold text-white">{t("title")}</h2>
        {children}

        {busy && <p role="status" className={data ? "sr-only" : "py-3 text-sm text-white/50"}>{t("loading")}</p>}
        {panel.failed && (
          <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-amber-300">
            <span>{t("loadFailed")}</span>
            <button type="button" className={button} aria-disabled={busy} onClick={() => { if (!busy) onRetry(); }}>{t("retry")}</button>
          </div>
        )}

        {data && <CardSalesBody data={data} />}

        {data && (pages > 1 || page > 1) && (
          <nav aria-label={t("pages")} className="flex flex-wrap items-center gap-3">
            {step(page - 1, t("previous"))}
            <span className="text-xs text-white/50">{t("pageOf", { page, pages })}</span>
            {step(page + 1, t("next"))}
          </nav>
        )}
      </section>
    </GlassCard>
  );
}

export function CardSales({ load, children }: {
  /** Null = the server has no card sales. A new function starts again at page 1. */
  load: (page: number) => Promise<CardSalesPage | null>;
  children?: ReactNode;
}) {
  const [asked, setAsked] = useState({ load, page: 1 });
  const [panel, setPanel] = useState<Panel>(emptyPanel);
  const turn = useRef(0);

  const fetchPage = useCallback(async () => {
    const mine = ++turn.current;
    const page = asked.load === load ? asked.page : 1;
    setPanel((p) => loading(p, load));
    try {
      const result = await load(page);
      if (mine === turn.current) setPanel((p) => answered(p, page, result));
    } catch {
      if (mine === turn.current) setPanel(failed);
    }
  }, [load, asked]);

  useEffect(() => { void fetchPage(); }, [fetchPage]);

  return (
    // Before the effect runs, a new `load` must already hide the former figures.
    <CardSalesView
      panel={panel.key === load ? panel : loading(panel, load)}
      onRetry={() => void fetchPage()}
      onPage={(page) => setAsked({ load, page })}
    >
      {children}
    </CardSalesView>
  );
}
