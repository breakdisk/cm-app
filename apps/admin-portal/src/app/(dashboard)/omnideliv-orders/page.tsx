"use client";
/**
 * Admin Portal — Delivery orders.
 *
 * The orders the recovery sweep gave up on and those a courier is holding
 * (omnideliv), and the problems couriers reported (field-ops). Each list loads
 * and fails on its own.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { AlertTriangle, PackageSearch, RefreshCw } from "lucide-react";

import { GlassCard } from "@/components/ui/glass-card";
import {
  MAX_TEXT, cancelOrder, fetchCourierReports, fetchEscalatedOrders, fetchHeldOrders,
  reofferOrder, reportCourier, resolveReport,
  type CourierReport, type EscalatedOrder, type HeldOrder, type ListResult,
} from "@/lib/api/omnideliv-orders";
import {
  ageText, canCancel, canReoffer, cancelMoneyText, heldText, money, noteLabel, paymentText, reasonText,
  reportText, resolveMoneyText, statusText, type Outcome, type Resolution,
} from "@/lib/omnideliv-orders/view";

type Pending =
  | { kind: "cancel"; order: EscalatedOrder }
  | { kind: "report"; order: HeldOrder }
  | { kind: "resolve"; report: CourierReport; resolution: Resolution };

const buttonClass =
  "min-h-[40px] flex-1 rounded-lg px-3 py-2 text-[12px] font-medium focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-300 disabled:opacity-40 sm:flex-none";
const quietClass = `${buttonClass} bg-white/5 text-white/80 hover:bg-white/10`;
const primaryClass = `${buttonClass} bg-emerald-500/15 text-emerald-300 hover:bg-emerald-500/25`;
const dangerClass = `${buttonClass} bg-red-500/15 text-red-300 hover:bg-red-500/25`;

const TONE: Record<Outcome["tone"], string> = {
  success: "border-emerald-400/30 text-emerald-300",
  warning: "border-amber-400/30 text-amber-300",
  error:   "border-red-400/30 text-red-300",
};

const shortId = (id: string) => id.slice(0, 8);

const reportRef = (r: CourierReport) =>
  r.external_ref ? `Order ${shortId(r.external_ref)}` : `Job ${shortId(r.assignment_id)}`;
const when = (iso: string) => new Date(iso).toLocaleString();

export default function DeliveryOrdersPage() {
  const [orders, setOrders] = useState<ListResult<EscalatedOrder> | null>(null);
  const [held, setHeld] = useState<ListResult<HeldOrder> | null>(null);
  const [reports, setReports] = useState<ListResult<CourierReport> | null>(null);
  const [loading, setLoading] = useState(false);
  const [notice, setNotice] = useState<Outcome | null>(null);
  const [pending, setPending] = useState<Pending | null>(null);
  const [offering, setOffering] = useState<string | null>(null);
  // State updates too late to stop a second click in the same tick.
  const offerInFlight = useRef(false);
  const noticeRef = useRef<HTMLDivElement>(null);

  // The button that acted can be far down the list.
  useEffect(() => {
    if (notice) noticeRef.current?.scrollIntoView({ block: "nearest" });
  }, [notice]);

  const load = useCallback(async () => {
    setLoading(true);
    await Promise.all([
      fetchEscalatedOrders().then(setOrders),
      fetchHeldOrders().then(setHeld),
      fetchCourierReports().then(setReports),
    ]);
    setLoading(false);
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function offerAgain(id: string) {
    if (offerInFlight.current) return;
    offerInFlight.current = true;
    setOffering(id);
    setNotice(null);
    setNotice(await reofferOrder(id));
    await load();
    offerInFlight.current = false;
    setOffering(null);
  }

  return (
    <div className="space-y-5 p-4 sm:p-6">
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h1 id="delivery-orders-title" tabIndex={-1} className="flex items-center gap-2 text-xl font-semibold text-white focus:outline-none">
            <PackageSearch aria-hidden className="h-5 w-5 text-cyan-300" /> Delivery orders
          </h1>
          <p className="mt-1 text-[13px] text-white/50">Orders that are stuck or held, and problems couriers have reported.</p>
        </div>
        <button type="button" onClick={() => void load()} disabled={loading} className={`${quietClass} inline-flex !flex-none items-center gap-2`}>
          <RefreshCw aria-hidden className={`h-4 w-4 ${loading ? "animate-spin" : ""}`} /> Refresh
        </button>
      </header>

      {/* Always mounted, so screen readers hear a message put into it. */}
      <div ref={noticeRef} role="status" aria-live="polite">
        {notice && <p className={`rounded-lg border bg-white/[0.03] px-3 py-2 text-[13px] ${TONE[notice.tone]}`}>{notice.text}</p>}
      </div>

      <Section title="Orders needing attention" result={orders} empty="No orders need attention.">
        {(o: EscalatedOrder) => (
          <li key={o.id} className="space-y-2 p-4">
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <h3 className="min-w-0 break-words text-[14px] font-medium text-white">{o.vendor_names || "Store name not available"}</h3>
              <span className="font-mono text-[14px] text-white">{money(o.grand_total_cents)}</span>
            </div>
            <p className="text-[12px] text-white/70">
              {statusText(o.status)} · {paymentText(o)} · {o.stops_total} stop(s)
            </p>
            <p className="text-[12px] text-amber-300">
              No courier yet. Ordered {ageText(o.minutes_waiting)} ago.
              {o.last_reoffered_at ? ` Last offered again ${when(o.last_reoffered_at)}.` : ""}
            </p>
            <p className="font-mono text-[11px] text-white/40">Order {shortId(o.id)}</p>
            {!canReoffer(o) && (
              <p className="text-[12px] text-white/50">This order cannot be offered to couriers in its current state.</p>
            )}
            <div className="flex flex-wrap gap-2 sm:justify-end">
              {canReoffer(o) && (
                <button type="button" onClick={() => void offerAgain(o.id)} disabled={offering !== null || loading} className={primaryClass}>
                  {offering === o.id ? "Offering…" : "Offer again"}
                  <span className="sr-only">, order {shortId(o.id)}</span>
                </button>
              )}
              {canCancel(o) && (
                <button type="button" onClick={() => setPending({ kind: "cancel", order: o })} disabled={offering !== null} className={dangerClass}>
                  Cancel order<span className="sr-only"> {shortId(o.id)}</span>
                </button>
              )}
            </div>
          </li>
        )}
      </Section>

      <Section title="Courier reports" result={reports} empty="No open reports.">
        {(r: CourierReport) => (
          <li key={r.id} className="space-y-2 p-4">
            <h3 className="text-[14px] font-medium text-white">{reasonText(r.reason)}</h3>
            {r.note && <p className="break-words text-[13px] text-white/70">{noteLabel(r.reason)}: {r.note}</p>}
            {r.goods_disposition && <p className="break-words text-[13px] text-white/70">Goods: {r.goods_disposition}</p>}
            <p className="text-[12px] text-white/50">
              Reported {when(r.device_timestamp ?? r.server_timestamp)}
              {r.capture_lat != null && r.capture_lng != null && (
                <>
                  {" · "}
                  <a
                    href={`https://www.google.com/maps?q=${r.capture_lat},${r.capture_lng}`}
                    target="_blank"
                    rel="noreferrer"
                    className="text-cyan-300 underline"
                  >
                    Courier position {r.capture_lat.toFixed(5)}, {r.capture_lng.toFixed(5)}
                  </a>
                </>
              )}
            </p>
            <p className="font-mono text-[11px] text-white/40">{reportRef(r)} · Courier {r.courier_name || shortId(r.courier_id)}</p>
            <div className="flex flex-wrap gap-2 sm:justify-end">
              <button type="button" onClick={() => setPending({ kind: "resolve", report: r, resolution: "retry" })} className={primaryClass}>
                Try delivery again<span className="sr-only">, {reportRef(r)}</span>
              </button>
              <button type="button" onClick={() => setPending({ kind: "resolve", report: r, resolution: "failed" })} className={dangerClass}>
                Mark as failed<span className="sr-only">, {reportRef(r)}</span>
              </button>
            </div>
          </li>
        )}
      </Section>

      <Section title="Held by a courier" result={held} empty="No courier has held an order for long.">
        {(o: HeldOrder) => (
          <li key={o.id} className="space-y-2 p-4">
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <h3 className="min-w-0 break-words text-[14px] font-medium text-white">{o.vendor_names || "Store name not available"}</h3>
              <span className="font-mono text-[14px] text-white">{money(o.grand_total_cents)}</span>
            </div>
            <p className="text-[12px] text-white/70">
              {statusText(o.status)} · {paymentText(o)} · {o.stops_total} stop(s)
            </p>
            <p className="text-[12px] text-amber-300">{heldText(o)}</p>
            <p className="font-mono text-[11px] text-white/40">Order {shortId(o.id)}</p>
            <div className="flex flex-wrap gap-2 sm:justify-end">
              {o.exception_open ? (
                <p className="text-[12px] text-white/50">Already reported. See Courier reports.</p>
              ) : (
                <button type="button" onClick={() => setPending({ kind: "report", order: o })} className={dangerClass}>
                  Courier not responding<span className="sr-only">, order {shortId(o.id)}</span>
                </button>
              )}
            </div>
          </li>
        )}
      </Section>

      {pending && (
        <ConfirmDialog
          pending={pending}
          onClose={() => setPending(null)}
          onDone={(outcome) => {
            setNotice(outcome);
            setPending(null);
            void load();
          }}
        />
      )}
    </div>
  );
}

function Section<T>({ title, result, empty, children }: {
  title: string;
  result: ListResult<T> | null;
  empty: string;
  children: (row: T) => React.ReactNode;
}) {
  return (
    <section aria-label={title} aria-busy={result === null}>
      <GlassCard padding="none" className="overflow-hidden">
        <h2 className="border-b border-white/5 px-4 py-3 text-[15px] font-semibold text-white">{title}</h2>
        {result === null ? (
          <p className="px-4 py-8 text-center text-[13px] text-white/40">Loading…</p>
        ) : "error" in result ? (
          <p role="alert" className="flex items-center gap-2 px-4 py-4 text-[13px] text-amber-300">
            <AlertTriangle aria-hidden className="h-4 w-4 shrink-0" /> {result.error.text}
          </p>
        ) : result.rows.length === 0 ? (
          <p className="px-4 py-8 text-center text-[13px] text-white/40">{empty}</p>
        ) : (
          <ul className="divide-y divide-white/5">{result.rows.map(children)}</ul>
        )}
      </GlassCard>
    </section>
  );
}

function ConfirmDialog({ pending, onClose, onDone }: {
  pending: Pending;
  onClose: () => void;
  onDone: (outcome: Outcome) => void;
}) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const inFlight = useRef(false);
  const [opener] = useState(() => document.activeElement as HTMLElement | null);
  const isCancel = pending.kind === "cancel";
  const failing = pending.kind === "resolve" && pending.resolution === "failed";
  const isReport = pending.kind === "report";
  const title = isCancel ? "Cancel order" : isReport ? "Courier not responding"
    : failing ? "Mark delivery as failed" : "Try delivery again";
  const confirmLabel = isCancel ? "Cancel order" : isReport ? "Report job" : failing ? "Mark as failed" : "Try again";
  const lines = pending.kind === "cancel" ? [cancelMoneyText(pending.order)]
    : pending.kind === "report" ? reportText(pending.order)
    : resolveMoneyText(pending.resolution, pending.report.reason);
  const subject = pending.kind === "resolve"
    ? `${reasonText(pending.report.reason)} · ${reportRef(pending.report)}`
    : `Order ${shortId(pending.order.id)} · ${money(pending.order.grand_total_cents)} · ${paymentText(pending.order)}`;

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (inFlight.current || (isCancel && !text.trim())) return;
    inFlight.current = true;
    setBusy(true);
    onDone(
      pending.kind === "cancel"
        ? await cancelOrder(pending.order.id, text.trim())
        : pending.kind === "report"
          ? await reportCourier(pending.order.id, text.trim())
          : await resolveReport(pending.report.id, pending.resolution, text.trim()),
    );
  }

  return (
    <Dialog.Root open onOpenChange={(open) => { if (!open && !inFlight.current) onClose(); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-black/60 backdrop-blur-sm" />
        <Dialog.Content
          onCloseAutoFocus={(e) => {
            e.preventDefault();
            // The row that opened this may be gone once the list reloads.
            const target = opener?.isConnected ? opener : document.getElementById("delivery-orders-title");
            target?.focus();
          }}
          className="fixed inset-x-3 bottom-3 z-50 max-h-[92vh] overflow-y-auto rounded-2xl border border-glass-border bg-canvas-100 p-4 shadow-2xl sm:inset-x-auto sm:bottom-auto sm:left-1/2 sm:top-1/2 sm:w-full sm:max-w-md sm:-translate-x-1/2 sm:-translate-y-1/2 sm:p-6"
        >
          <Dialog.Title className="font-heading text-base font-semibold text-white">{title}</Dialog.Title>
          <p className="mt-1 break-words font-mono text-xs text-white/60">{subject}</p>
          <Dialog.Description asChild>
            <div className="mt-3 space-y-2 rounded-lg border border-amber-signal/30 bg-amber-surface px-3 py-2 text-xs text-amber-signal">
              {lines.map((line) => <p key={line}>{line}</p>)}
            </div>
          </Dialog.Description>
          <form onSubmit={submit} className="mt-4 space-y-4">
            <label className="block text-xs text-white/60">
              {isCancel ? "Reason (required)" : "Note (optional)"}
              <textarea
                value={text}
                onChange={(e) => setText(e.target.value)}
                required={isCancel}
                maxLength={MAX_TEXT}
                rows={3}
                disabled={busy}
                className="mt-1.5 w-full resize-none rounded-lg border border-glass-border bg-glass-100 px-3 py-2 text-xs text-white/80 outline-none focus:border-cyan-400/50"
              />
            </label>
            <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
              <button type="button" onClick={onClose} disabled={busy} className={quietClass}>Go back</button>
              <button type="submit" disabled={busy || (isCancel && !text.trim())} className={isCancel || failing ? dangerClass : primaryClass}>
                {busy ? "Working…" : confirmLabel}
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
