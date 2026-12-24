"use client";
/**
 * Cash on delivery, from the driver to the merchant: record what a driver hands
 * in, then confirm the merchant's payout. Only handed-in cash reaches a payout.
 */
import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { useLocale, useTranslations } from "next-intl";
import { RefreshCw } from "lucide-react";
import { toast } from "sonner";

import {
  CashRequestError, confirmBatch, fetchDriverCash, fetchWaitingBatches, recordHandIn,
  type CodBatch, type DriverCash,
} from "@/lib/api/driver-cash";
import { createDriversApi } from "@/lib/api/drivers";
import { createIdentityApi } from "@/lib/api/identity";
import { cashErrorKey, money, parseCashAmount } from "@/lib/finance/driver-cash";
import { useDialogA11y } from "@/lib/hooks/use-dialog-a11y";

const button =
  "inline-flex min-h-[44px] w-full items-center justify-center gap-2 rounded-lg border px-4 text-sm font-medium focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon disabled:opacity-50 sm:w-auto sm:shrink-0";
const primary = `${button} border-cyan-neon/40 bg-cyan-neon/10 text-cyan-neon`;
const secondary = `${button} border-glass-border bg-glass-100 text-white/70`;
const field =
  "mt-1 min-h-[44px] w-full rounded-lg border border-glass-border bg-canvas-100 px-3 text-base text-white focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon sm:text-sm";

const statusOf = (e: unknown) => (e instanceof CashRequestError ? e.status : undefined);

export function Dialog({
  title, busy, onClose, children,
}: {
  title: string;
  busy: boolean;
  onClose: () => void;
  children: ReactNode;
}) {
  const id = useId();
  // Closed mid-request, reopening would send the money again under a new key.
  const ref = useDialogA11y<HTMLDivElement>(true, () => {
    if (!busy) onClose();
  });
  const node = (
    <div className="fixed inset-0 z-[70] flex items-end justify-center bg-black/70 p-3 sm:items-center">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={id}
        tabIndex={-1}
        className="max-h-[90vh] w-full max-w-md overflow-y-auto rounded-2xl border border-glass-border bg-canvas-100 p-4 text-start sm:p-5"
      >
        <h2 id={id} className="mb-3 break-words font-heading text-base font-semibold text-white">{title}</h2>
        {children}
      </div>
    </div>
  );
  // No document when rendered to a string (tests, server).
  return typeof document === "undefined" ? node : createPortal(node, document.body);
}

export function RecordCashDialog({
  driverId, name, heldCents, currency, onClose, onDone,
}: {
  driverId: string;
  name: string;
  heldCents: number;
  currency: string;
  onClose: () => void;
  onDone: () => void;
}) {
  const t = useTranslations("cash");
  const locale = useLocale();
  const [amount, setAmount] = useState((heldCents / 100).toFixed(2));
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // One key while the dialog is open, so a retry counts the cash once.
  const [key] = useState(() => crypto.randomUUID());
  const held = money(heldCents, currency, locale);

  async function submit() {
    const cents = parseCashAmount(amount, heldCents);
    if (cents === null) {
      setError(t("amountInvalid", { amount: held }));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await recordHandIn(driverId, cents, note, key);
      toast.success(t("recorded", { amount: money(cents, currency, locale) }));
      onDone();
    } catch (e) {
      setError(t(`error.${cashErrorKey(statusOf(e))}`));
      setBusy(false);
    }
  }

  return (
    <Dialog title={t("recordFrom", { name })} busy={busy} onClose={onClose}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
        className="flex flex-col gap-3"
      >
        <p className="text-sm text-white/60">{t("holds", { amount: held })}</p>
        <label className="block text-xs font-medium text-white/60">
          {t("amountReceived")}
          <input dir="ltr" inputMode="decimal" value={amount} onChange={(e) => setAmount(e.target.value)} className={field} />
        </label>
        <label className="block text-xs font-medium text-white/60">
          {t("note")}
          <input maxLength={500} value={note} onChange={(e) => setNote(e.target.value)} className={field} />
        </label>
        {error && <p role="alert" className="text-sm text-red-signal">{error}</p>}
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" onClick={onClose} disabled={busy} className={secondary}>{t("cancel")}</button>
          <button type="submit" disabled={busy} className={primary}>{t("confirmReceived")}</button>
        </div>
      </form>
    </Dialog>
  );
}

function ConfirmPayoutDialog({
  batch, merchant, onClose, onDone,
}: {
  batch: CodBatch;
  merchant: string;
  onClose: () => void;
  onDone: () => void;
}) {
  const t = useTranslations("cash");
  const locale = useLocale();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const amount = money(batch.net_cents, batch.currency, locale);

  async function submit() {
    setBusy(true);
    setError(null);
    try {
      await confirmBatch(batch.id);
      toast.success(t("paidOut", { amount }));
      onDone();
    } catch (e) {
      setError(t(`error.${cashErrorKey(statusOf(e))}`));
      setBusy(false);
    }
  }

  return (
    <Dialog title={t("confirmPayout")} busy={busy} onClose={onClose}>
      <p className="mb-3 break-words text-sm text-white/70">{t("payoutWarning", { amount, merchant })}</p>
      {error && <p role="alert" className="mb-3 text-sm text-red-signal">{error}</p>}
      <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
        <button type="button" onClick={onClose} disabled={busy} className={secondary}>{t("cancel")}</button>
        <button type="button" onClick={() => void submit()} disabled={busy} className={primary}>{t("confirmPayout")}</button>
      </div>
    </Dialog>
  );
}

interface ListState<T> {
  rows: T[] | null;
  status?: number;
  failed: boolean;
}

/** A list from the server: its rows, or why there are none. */
function useList<T>(load: () => Promise<T[]>) {
  const [state, setState] = useState<ListState<T>>({ rows: null, failed: false });
  const reload = useCallback(async () => {
    try {
      setState({ rows: await load(), failed: false });
    } catch (e) {
      // A list that could not be refreshed is not shown: it may be paid already.
      setState({ rows: null, status: statusOf(e), failed: true });
    }
  }, [load]);
  return { ...state, reload };
}

/** Names when this user may read them; otherwise the screen shows short ids. */
function useNames() {
  const [names, setNames] = useState<Record<string, string>>({});
  useEffect(() => {
    const add = (more: Record<string, string>) => setNames((n) => ({ ...n, ...more }));
    createDriversApi().listDrivers({ per_page: 200 }).then(
      (r) => add(Object.fromEntries((r.data ?? []).flatMap((d) => {
        const name = d.name || `${d.first_name} ${d.last_name}`;
        return [[d.id, name], [d.user_id, name]];
      }))),
      () => {},
    );
    createIdentityApi().listUsers({ per_page: 200 }).then(
      (r) => add(Object.fromEntries((r.data ?? []).map((u) => [u.id, `${u.first_name} ${u.last_name}`.trim() || u.email]))),
      () => {},
    );
  }, []);
  return (id: string) => names[id] || id.slice(0, 8);
}

function Section<T>({
  title, hint, empty, list, children,
}: {
  title: string;
  hint: string;
  empty: string;
  list: ListState<T>;
  children: (row: T) => ReactNode;
}) {
  const t = useTranslations("cash");
  const id = useId();
  return (
    <section aria-labelledby={id} className="glass-sm min-w-0 rounded-2xl p-4 sm:p-5">
      <h2 id={id} className="font-heading text-base font-semibold text-white">{title}</h2>
      <p className="mb-3 text-xs text-white/60">{hint}</p>
      {list.failed ? (
        <p role="alert" className="text-sm text-amber-signal">{t(`error.${cashErrorKey(list.status)}`)}</p>
      ) : list.rows === null ? (
        <p role="status" className="text-sm text-white/60">{t("loading")}</p>
      ) : list.rows.length === 0 ? (
        <p className="text-sm text-white/60">{empty}</p>
      ) : (
        <ul className="divide-y divide-white/5">{list.rows.map(children)}</ul>
      )}
    </section>
  );
}

const rowClass = "flex flex-col gap-3 py-3 sm:flex-row sm:items-center sm:justify-between";

export function DriverCashScreen() {
  const t = useTranslations("cash");
  const locale = useLocale();
  const [currency, setCurrency] = useState("PHP");
  const loadDrivers = useCallback(async () => {
    const cash = await fetchDriverCash();
    setCurrency(cash.currency);
    return cash.rows;
  }, []);
  const drivers = useList<DriverCash>(loadDrivers);
  const batches = useList<CodBatch>(fetchWaitingBatches);
  const nameOf = useNames();
  const [receiving, setReceiving] = useState<DriverCash | null>(null);
  const [paying, setPaying] = useState<CodBatch | null>(null);

  const { reload: reloadDrivers } = drivers;
  const { reload: reloadBatches } = batches;
  const reload = useCallback(() => {
    void reloadDrivers();
    void reloadBatches();
  }, [reloadDrivers, reloadBatches]);
  useEffect(() => reload(), [reload]);

  // Reload on close too: the request may have gone through without an answer.
  const close = () => {
    setReceiving(null);
    setPaying(null);
    reload();
  };
  // The paid row, and the button that had focus, may be gone after a success.
  // Moved in an effect: it must follow the dialog handing focus back.
  const heading = useRef<HTMLHeadingElement>(null);
  const [successes, setSuccesses] = useState(0);
  useEffect(() => {
    if (successes > 0) heading.current?.focus();
  }, [successes]);
  const done = () => {
    close();
    setSuccesses((n) => n + 1);
  };
  const day = (iso: string) => new Date(iso).toLocaleDateString(locale);

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <h1 ref={heading} tabIndex={-1} className="font-heading text-2xl font-bold text-white focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon">{t("title")}</h1>
        <button type="button" onClick={reload} className={secondary}>
          <RefreshCw size={14} aria-hidden /> {t("refresh")}
        </button>
      </div>

      <Section title={t("driversTitle")} hint={t("driversHint")} empty={t("noDrivers")} list={drivers}>
        {(d) => (
          <li key={d.driver_id} className={rowClass}>
            <div className="min-w-0">
              <p className="break-words text-sm text-white">{nameOf(d.driver_id)}</p>
              <p className="font-mono text-base text-amber-signal">{money(d.balance_cents, currency, locale)}</p>
              {d.oldest_unpaid_at && (
                <p className="text-xs text-white/60">{t("oldest", { date: day(d.oldest_unpaid_at) })}</p>
              )}
            </div>
            {d.balance_cents > 0 && (
              <button type="button" onClick={() => setReceiving(d)} className={primary}>{t("record")}</button>
            )}
          </li>
        )}
      </Section>

      <Section title={t("payoutsTitle")} hint={t("payoutsHint")} empty={t("noBatches")} list={batches}>
        {(b) => (
          <li key={b.id} className={rowClass}>
            <div className="min-w-0">
              <p className="break-words text-sm text-white">{nameOf(b.merchant_id)}</p>
              <p className="font-mono text-base text-green-signal">{money(b.net_cents, b.currency, locale)}</p>
              <p className="text-xs text-white/60">{t("batchDetail", { count: b.cod_count, date: day(b.cutoff_date) })}</p>
            </div>
            <button type="button" onClick={() => setPaying(b)} className={primary}>{t("confirmPayout")}</button>
          </li>
        )}
      </Section>

      {receiving && (
        <RecordCashDialog
          driverId={receiving.driver_id}
          name={nameOf(receiving.driver_id)}
          heldCents={receiving.balance_cents}
          currency={currency}
          onClose={close}
          onDone={done}
        />
      )}
      {paying && (
        <ConfirmPayoutDialog batch={paying} merchant={nameOf(paying.merchant_id)} onClose={close} onDone={done} />
      )}
    </div>
  );
}
