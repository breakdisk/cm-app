"use client";
/** Box Orders: the list, one order, and the actions on it. */
import { useCallback, useEffect, useRef, useState } from "react";
import { PackageOpen, Plus, RefreshCw, Search } from "lucide-react";
import { GlassCard } from "@/components/ui/glass-card";
import { boxOrdersApi, paymentLabel } from "@/lib/api/box-orders";
import { getAccessToken } from "@/lib/auth/auth-fetch";
import {
  ORDER_STATES, addressText, backAtPickup, boxesText, companyCurrency, errorText, formatDay, hasRefund, money, stateLabel,
  type BoxOrder,
} from "@/lib/box-orders/view";
import { NewOrderDialog, type PartnerChoice } from "./NewOrderDialog";
import { ReadyDialog } from "./ReadyDialog";
import { Modal, Notice, dangerClass, inputClass, primaryClass, quietClass } from "./parts";

const PAGE = 20;

type Open =
  | { kind: "detail"; order: BoxOrder }
  | { kind: "ready"; order: BoxOrder }
  | { kind: "new" }
  | null;

type List = { data: BoxOrder[]; total: number } | "unavailable" | { error: string } | null;

/** The different ways the boxes of one order are paid. */
const boxPayments = (order: BoxOrder) =>
  Array.from(new Set(order.boxes.map((b) => paymentLabel(b.payment)).filter(Boolean))).join(", ");

export function BoxOrdersView({ loadPartners }: { loadPartners: () => Promise<PartnerChoice[]> }) {
  const [list, setList] = useState<List>(null);
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState({ phone: "", state: "", page: 0 });
  const [open, setOpen] = useState<Open>(null);
  const [currency, setCurrency] = useState("PHP");
  const latest = useRef(0);

  useEffect(() => {
    getAccessToken().then((t) => setCurrency(companyCurrency(t))).catch(() => {});
  }, []);

  const load = useCallback(async () => {
    const n = ++latest.current;
    setList(null);
    try {
      const result = await boxOrdersApi.list({
        phone: filter.phone, state: filter.state, limit: PAGE, offset: filter.page * PAGE,
      });
      if (n === latest.current) setList(result ?? "unavailable");
    } catch (e) {
      if (n === latest.current) setList({ error: errorText(e) });
    }
  }, [filter]);

  useEffect(() => { void load(); }, [load]);

  const page = list && typeof list === "object" && "data" in list ? list : null;
  const pages = page ? Math.max(1, Math.ceil(page.total / PAGE)) : 1;

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h1 className="flex items-center gap-2 text-xl font-semibold text-white">
            <PackageOpen aria-hidden className="h-5 w-5 text-cyan-300" /> Box Orders
          </h1>
          <p className="mt-1 text-[13px] text-white/50">Packing delivered first, the box collected when the customer is ready.</p>
        </div>
        <div className="flex gap-2">
          <button type="button" onClick={() => void load()} aria-label="Refresh" className={quietClass}>
            <RefreshCw aria-hidden className="h-4 w-4" />
          </button>
          <button type="button" onClick={() => setOpen({ kind: "new" })} disabled={list === "unavailable"} className={`${primaryClass} inline-flex items-center gap-1.5`}>
            <Plus aria-hidden className="h-4 w-4" /> New order for a caller
          </button>
        </div>
      </header>

      <form
        onSubmit={(e) => { e.preventDefault(); setFilter((f) => ({ ...f, phone: search.trim(), page: 0 })); }}
        className="flex flex-wrap items-end gap-2"
      >
        <label className="min-w-0 flex-1 basis-48 text-xs text-white/60">
          Phone
          <input type="search" inputMode="tel" value={search} onChange={(e) => setSearch(e.target.value)} className={`${inputClass} mt-1`} />
        </label>
        <button type="submit" className={`${quietClass} inline-flex items-center gap-1.5`}>
          <Search aria-hidden className="h-4 w-4" /> Search
        </button>
        <label className="basis-48 text-xs text-white/60">
          State
          <select value={filter.state} onChange={(e) => setFilter((f) => ({ ...f, state: e.target.value, page: 0 }))} className={`${inputClass} mt-1`}>
            <option value="" style={{ background: "#0d1422" }}>All</option>
            {ORDER_STATES.map((s) => <option key={s} value={s} style={{ background: "#0d1422" }}>{stateLabel(s)}</option>)}
          </select>
        </label>
      </form>

      <GlassCard padding="none" className="overflow-hidden">
        {list === null ? (
          <p role="status" className="px-4 py-8 text-center text-[13px] text-white/40">Loading…</p>
        ) : list === "unavailable" ? (
          <p role="status" className="px-4 py-8 text-center text-[13px] text-white/50">Box orders are not available yet. Please try again later.</p>
        ) : "error" in list ? (
          <p role="alert" className="px-4 py-4 text-[13px] text-amber-300">{list.error}</p>
        ) : list.data.length === 0 ? (
          <p className="px-4 py-8 text-center text-[13px] text-white/40">No box orders found.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full min-w-[46rem] text-left text-[13px] text-white/70">
              <thead className="text-[11px] uppercase tracking-wider text-white/40">
                <tr>
                  {["Customer", "Phone", "Boxes", "Packing", "State", "Visit day", "Price held until"].map((h) => (
                    <th key={h} scope="col" className="px-3 py-2 font-medium">{h}</th>
                  ))}
                </tr>
              </thead>
              <tbody className="divide-y divide-white/5">
                {list.data.map((o) => (
                  <tr key={o.id} className="hover:bg-white/[0.03]">
                    <td className="px-3 py-2">
                      <button type="button" onClick={() => setOpen({ kind: "detail", order: o })} className="min-h-11 text-left text-cyan-300 underline">
                        {o.customer_name}
                      </button>
                    </td>
                    <td className="px-3 py-2 font-mono">{o.customer_phone}</td>
                    <td className="px-3 py-2">
                      {boxesText(o.boxes)}
                      {boxPayments(o) && <span className="block text-xs text-white/50">{boxPayments(o)}</span>}
                    </td>
                    <td className="px-3 py-2 font-mono">
                      {o.packing ? money(o.packing.total_cents, o.currency) : "None"}
                      {paymentLabel(o.packing?.payment) && (
                        <span className="block font-sans text-xs text-white/50">{paymentLabel(o.packing?.payment)}</span>
                      )}
                    </td>
                    <td className="px-3 py-2">{stateLabel(o.state)}</td>
                    <td className="px-3 py-2">{formatDay(o.visit_on)}</td>
                    <td className="px-3 py-2">{formatDay(o.price_holds_until)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </GlassCard>

      {page && page.total > PAGE && (
        <nav aria-label="Pages" className="flex items-center justify-end gap-3 text-xs text-white/50">
          <button type="button" className={quietClass} disabled={filter.page === 0} onClick={() => setFilter((f) => ({ ...f, page: f.page - 1 }))}>Previous</button>
          <span>Page {filter.page + 1} of {pages}</span>
          <button type="button" className={quietClass} disabled={filter.page + 1 >= pages} onClick={() => setFilter((f) => ({ ...f, page: f.page + 1 }))}>Next</button>
        </nav>
      )}

      {open?.kind === "detail" && (
        <DetailDialog
          key={open.order.id}
          initial={open.order}
          onClose={() => setOpen(null)}
          onReady={(order) => setOpen({ kind: "ready", order })}
          onChanged={() => void load()}
        />
      )}
      {open?.kind === "ready" && (
        <ReadyDialog order={open.order} onClose={() => setOpen(null)} onSent={() => void load()} />
      )}
      {open?.kind === "new" && (
        <NewOrderDialog
          currency={currency}
          loadPartners={loadPartners}
          onClose={() => setOpen(null)}
          onCreated={(order, needsReady) => {
            setOpen({ kind: needsReady ? "ready" : "detail", order });
            void load();
          }}
        />
      )}
    </div>
  );
}

function DetailDialog({ initial, onClose, onReady, onChanged }: {
  initial: BoxOrder;
  onClose: () => void;
  onReady: (order: BoxOrder) => void;
  onChanged: () => void;
}) {
  const [order, setOrder] = useState(initial);
  const [confirming, setConfirming] = useState<"cancel" | "close" | null>(null);
  const [busy, setBusy] = useState(false);
  const inFlight = useRef(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    const next = await boxOrdersApi.get(initial.id).catch(() => null);
    if (next) setOrder(next);
  }, [initial.id]);

  useEffect(() => { void refresh(); }, [refresh]);

  async function act(kind: "cancel" | "close") {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      await boxOrdersApi[kind](order.id);
      setConfirming(null);
    } catch (e) {
      setError(errorText(e));
    }
    await refresh();
    onChanged();
    inFlight.current = false;
    setBusy(false);
  }

  const line = (label: string, value: React.ReactNode) => (
    <div className="flex flex-wrap justify-between gap-x-3">
      <dt className="text-white/40">{label}</dt>
      <dd className="min-w-0 break-words text-white/80">{value}</dd>
    </div>
  );

  return (
    <Modal title={order.customer_name} onClose={onClose} busy={busy}>
      <dl className="space-y-1.5 text-xs">
        {line("State", stateLabel(order.state))}
        {line("Phone", order.customer_phone)}
        {line("Address", addressText(order.address))}
        {line("Partner", `${order.carrier_name} from ${order.origin_name}`)}
        {line("Visit day", formatDay(order.visit_on))}
        {line("Price held until", formatDay(order.price_holds_until))}
        {line("Ordered", formatDay(order.created_at))}
      </dl>

      <section className="space-y-1">
        <h3 className="text-sm font-semibold text-white">Boxes</h3>
        <ul className="space-y-1 text-xs text-white/70">
          {order.boxes.map((b) => (
            <li key={b.id} className="flex flex-wrap justify-between gap-x-3">
              <span>
                {b.size_name}
                {hasRefund(order) && b.credit_cents > 0 && (
                  <span className="text-white/40"> · {backAtPickup(b.credit_cents, order.currency)}</span>
                )}
              </span>
              <span className="break-all font-mono">{b.tracking_number ?? (b.shipment_id ? "Sent" : "Not sent yet")}</span>
              {b.payment && paymentLabel(b.payment) && (
                <span className="basis-full text-white/50">
                  {paymentLabel(b.payment)} · {money(b.payment.amount_cents, order.currency)}
                </span>
              )}
            </li>
          ))}
        </ul>
      </section>

      {order.packing && (
        <section className="space-y-1 text-xs text-white/70">
          <h3 className="text-sm font-semibold text-white">Packing</h3>
          {order.packing.rows.map((r, i) => (
            <div key={i} className="flex justify-between gap-3">
              <span className="min-w-0 break-words">{r.label}{r.note && <span className="text-white/40"> · {r.note}</span>}</span>
              <span className="shrink-0 font-mono">{money(r.amount_cents, order.currency)}</span>
            </div>
          ))}
          <div className="flex justify-between gap-3 border-t border-glass-border pt-1 font-semibold text-white">
            <span>Total</span><span className="font-mono">{money(order.packing.total_cents, order.currency)}</span>
          </div>
          {paymentLabel(order.packing.payment) && (
            <div className="flex justify-between gap-3">
              <span className="text-white/40">Payment</span>
              <span>{paymentLabel(order.packing.payment)}</span>
            </div>
          )}
          {order.packing.tracking_number && <p className="break-all font-mono text-white/40">Tracking number {order.packing.tracking_number}</p>}
          {!hasRefund(order) && (
            <p className="text-white/40">{order.taken_off_shipping ? "Taken off the shipping price." : "Shipping is paid separately."}</p>
          )}
        </section>
      )}

      {error && <div role="alert"><Notice>{error}</Notice></div>}

      {confirming ? (
        <div role="alertdialog" aria-label={confirming === "cancel" ? "Cancel order" : "Close order"} className="space-y-2">
          <Notice>
            {confirming === "cancel"
              ? "Cancel this order? Nothing has been delivered yet."
              : "Close this order? Boxes not sent yet cannot be sent on it. Packing already sold is not refunded."}
          </Notice>
          <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
            <button type="button" autoFocus onClick={() => setConfirming(null)} disabled={busy} className={quietClass}>Keep order</button>
            <button type="button" onClick={() => void act(confirming)} disabled={busy} className={dangerClass}>
              {busy ? "Working…" : confirming === "cancel" ? "Yes, cancel it" : "Yes, close it"}
            </button>
          </div>
        </div>
      ) : (
        <div className="flex flex-col gap-2 sm:flex-row sm:flex-wrap sm:justify-end">
          {order.can_cancel && <button type="button" onClick={() => setConfirming("cancel")} className={dangerClass}>Cancel order</button>}
          {order.can_close && <button type="button" onClick={() => setConfirming("close")} className={dangerClass}>Close order</button>}
          {order.can_ready && <button type="button" onClick={() => onReady(order)} className={primaryClass}>Customer is ready</button>}
        </div>
      )}
    </Modal>
  );
}
