"use client";
/**
 * OmniDeliv courier payouts, on the Finance page.
 *
 * Finance covered merchant invoices and nothing else, so the money owed to
 * couriers — and the cash they were holding on the platform's behalf — was
 * invisible to ops. `POST /admin/payouts/run` had no caller anywhere.
 *
 * Preview first, then run. Ops was otherwise firing an irreversible money batch
 * with no idea what it would do, and the most common outcome is the least
 * obvious one: a courier who is owed money but still holding COD cash is
 * skipped, every run, until they remit.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import { Banknote, RefreshCw, AlertTriangle, Wallet } from "lucide-react";
import { toast } from "sonner";

import { GlassCard } from "@/components/ui/glass-card";
import {
  confirmHandin,
  fetchCashHandins,
  fetchPayoutPreview,
  recordCash,
  rejectHandin,
  runPayout,
  type CashHandin,
  type CashHandins,
  type CashHolder,
  type Disposition,
  type PayoutPreview,
} from "@/lib/api/courier-payouts";
import { parseReceived } from "@/lib/finance/cash-handins";

function peso(cents: number): string {
  return `₱${(cents / 100).toFixed(2)}`;
}

/**
 * Never colour alone — the reason is the point.
 *
 * "Holding cash" is the one an operator has to act on: it is not a failure, it
 * is a courier who owes the platform money, and the fix is a remittance rather
 * than a retry.
 */
function DispositionCell({ d, held }: { d: Disposition; held: number }) {
  if (d === "pay") return <span className="text-[12px] text-emerald-300">will be paid</span>;
  if (d === "holding_cash") {
    return (
      <span className="text-[12px] text-amber-300">
        holding {peso(held)} — pays after they remit
      </span>
    );
  }
  return <span className="text-[12px] text-white/40">nothing owed</span>;
}

const inputClass =
  "w-28 rounded-lg bg-white/5 px-2 py-1.5 font-mono text-[12px] text-white outline-none focus:ring-1 focus:ring-cyan-400/50";
const confirmClass =
  "rounded-lg bg-emerald-500/15 px-3 py-1.5 text-[12px] font-medium text-emerald-300 hover:bg-emerald-500/25 disabled:opacity-40";
const quietClass =
  "rounded-lg bg-white/5 px-3 py-1.5 text-[12px] text-white/70 hover:bg-white/10 disabled:opacity-40";

/** Run one hand-in decision and report it. Resolves true when it was accepted. */
async function decide(action: () => Promise<void>, done: string): Promise<boolean> {
  try {
    await action();
    toast.success(done);
    return true;
  } catch (e) {
    toast.error(e instanceof Error ? e.message : "That did not go through");
    return false;
  }
}

function PendingHandin({ h, onDone }: { h: CashHandin; onDone: () => void }) {
  const [amount, setAmount] = useState((h.amount_cents / 100).toFixed(2));
  const [reason, setReason] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(action: () => Promise<void>, done: string) {
    setBusy(true);
    await decide(action, done);
    setBusy(false);
    // Reload either way: a refusal usually means the list is out of date.
    onDone();
  }

  function confirm() {
    const parsed = parseReceived(amount, h.cash_held_cents);
    if ("error" in parsed) {
      toast.error(parsed.error);
      return;
    }
    void submit(() => confirmHandin(h.id, parsed.cents), `Received ${peso(parsed.cents)}`);
  }

  return (
    <li className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
      <div className="text-[13px] text-white">
        {h.courier_name}
        <div className="text-[11px] text-white/40">
          declared {peso(h.amount_cents)} of {peso(h.cash_held_cents)} held
          {h.reference ? ` · ${h.reference}` : ""} · {new Date(h.declared_at).toLocaleString()}
        </div>
      </div>
      {reason === null ? (
        <div className="flex items-center gap-2">
          <input
            aria-label={`Amount received from ${h.courier_name}`}
            inputMode="decimal"
            value={amount}
            onChange={(e) => setAmount(e.target.value)}
            className={inputClass}
          />
          <button onClick={confirm} disabled={busy} className={confirmClass}>Confirm</button>
          <button onClick={() => setReason("")} disabled={busy} className={quietClass}>Reject</button>
        </div>
      ) : (
        <div className="flex items-center gap-2">
          <input
            aria-label={`Reason for rejecting the hand-in from ${h.courier_name}`}
            placeholder="Reason"
            maxLength={500}
            value={reason}
            onChange={(e) => setReason(e.target.value)}
            className={`${inputClass} w-56`}
          />
          <button
            onClick={() => void submit(() => rejectHandin(h.id, reason.trim()), "Hand-in rejected")}
            disabled={busy || !reason.trim()}
            className="rounded-lg bg-amber-500/15 px-3 py-1.5 text-[12px] font-medium text-amber-300 disabled:opacity-40"
          >
            Reject hand-in
          </button>
          <button onClick={() => setReason(null)} disabled={busy} className={quietClass}>Cancel</button>
        </div>
      )}
    </li>
  );
}

function HolderRow({ c, onDone }: { c: CashHolder; onDone: () => void }) {
  // One id for as long as the form is open, so a double click or a retry counts once.
  const [formId, setFormId] = useState<string | null>(null);
  const [amount, setAmount] = useState("");
  const [reference, setReference] = useState("");
  const [busy, setBusy] = useState(false);

  async function record(id: string) {
    const parsed = parseReceived(amount, c.cash_held_cents);
    if ("error" in parsed) {
      toast.error(parsed.error);
      return;
    }
    setBusy(true);
    const ok = await decide(
      () => recordCash(c.courier_id, parsed.cents, reference, id),
      `Received ${peso(parsed.cents)}`,
    );
    setBusy(false);
    if (ok) setFormId(null);
    onDone();
  }

  return (
    <li className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
      <div className="text-[13px] text-white">
        {c.courier_name}
        <div className="text-[11px] text-amber-300">holds {peso(c.cash_held_cents)}</div>
      </div>
      {c.has_pending ? (
        <span className="text-[12px] text-white/40">decide their hand-in above first</span>
      ) : formId === null ? (
        <button
          onClick={() => {
            setAmount((c.cash_held_cents / 100).toFixed(2));
            setReference("");
            setFormId(crypto.randomUUID());
          }}
          className={quietClass}
        >
          Record cash received
        </button>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <input
            aria-label={`Amount received from ${c.courier_name}`}
            inputMode="decimal"
            value={amount}
            onChange={(e) => setAmount(e.target.value)}
            className={inputClass}
          />
          <input
            aria-label="Reference"
            placeholder="Reference (optional)"
            maxLength={200}
            value={reference}
            onChange={(e) => setReference(e.target.value)}
            className={`${inputClass} w-48`}
          />
          <button onClick={() => void record(formId)} disabled={busy} className={confirmClass}>Record</button>
          <button onClick={() => setFormId(null)} disabled={busy} className={quietClass}>Cancel</button>
        </div>
      )}
    </li>
  );
}

function CashHandinsSection({ data, onDone }: { data: CashHandins; onDone: () => void }) {
  return (
    <div className="border-t border-white/5">
      <h3 className="px-4 pt-4 text-[13px] font-semibold text-white">Cash hand-ins</h3>
      <p className="px-4 text-[11px] text-white/40">
        Cash from any week. A balance changes only when you confirm or record it.
      </p>
      {data.handins.length === 0 ? (
        <p className="px-4 py-3 text-[12px] text-white/40">No hand-ins waiting.</p>
      ) : (
        <ul className="divide-y divide-white/5">
          {data.handins.map((h) => <PendingHandin key={h.id} h={h} onDone={onDone} />)}
        </ul>
      )}
      {data.holding.length > 0 && (
        <>
          <h4 className="px-4 pt-3 text-[11px] uppercase tracking-wide text-white/40">Couriers holding cash</h4>
          <ul className="divide-y divide-white/5">
            {data.holding.map((c) => <HolderRow key={c.courier_id} c={c} onDone={onDone} />)}
          </ul>
        </>
      )}
    </div>
  );
}

export function CourierPayouts() {
  const [preview, setPreview] = useState<PayoutPreview | null>(null);
  const [handins, setHandins] = useState<CashHandins | null>(null);
  const [handinsError, setHandinsError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadHandins = useCallback(async () => {
    try {
      setHandins(await fetchCashHandins());
      setHandinsError(null);
    } catch (e) {
      setHandinsError(e instanceof Error ? e.message : "Could not load cash hand-ins");
    }
  }, []);

  const load = useCallback(async () => {
    setLoading(true);
    void loadHandins();
    try {
      setPreview(await fetchPayoutPreview());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not load the payout preview");
    } finally {
      setLoading(false);
    }
  }, [loadHandins]);

  useEffect(() => {
    void load();
  }, [load]);

  const counts = useMemo(() => {
    const rows = preview?.rows ?? [];
    return {
      pay: rows.filter((r) => r.disposition === "pay").length,
      holding: rows.filter((r) => r.disposition === "holding_cash").length,
      heldCents: rows.reduce((n, r) => n + r.cash_held_cents, 0),
    };
  }, [preview]);

  async function run() {
    if (!preview) return;
    setRunning(true);
    const tid = toast.loading("Running the payout batch…");
    try {
      // The period the operator was looking at, not whatever the server would
      // default to — the two clicks must not straddle a week boundary.
      const result = await runPayout(preview.period);
      const failed = result.failed.length;
      toast[failed ? "warning" : "success"](
        `Paid ${peso(result.paid_cents)} to ${result.paid.length} courier(s)` +
          (failed ? ` · ${failed} ledger write(s) failed and must be retried` : ""),
        { id: tid },
      );
      await load();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "The batch did not run", { id: tid });
    } finally {
      setRunning(false);
    }
  }

  return (
    <GlassCard className="p-0">
      <div className="flex items-start justify-between gap-4 border-b border-white/5 p-4">
        <div>
          <h2 className="flex items-center gap-2 text-[15px] font-semibold text-white">
            <Banknote className="h-4 w-4 text-cyan-300" /> OmniDeliv courier payouts
          </h2>
          <p className="mt-1 text-[12px] text-white/50">
            Period {preview?.period ?? "—"} · gig couriers paid per job from a weekly ledger.
            Separate from merchant invoices above.
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            onClick={() => void load()}
            className="flex items-center gap-2 rounded-lg bg-white/5 px-3 py-2 text-[12px] text-white/70 hover:bg-white/10"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} /> Refresh
          </button>
          <button
            onClick={() => void run()}
            disabled={running || loading || !preview || preview.payable_cents <= 0}
            className="rounded-lg bg-emerald-500/15 px-3 py-2 text-[12px] font-medium text-emerald-300 hover:bg-emerald-500/25 disabled:opacity-40"
          >
            {running ? "Running…" : `Pay ${peso(preview?.payable_cents ?? 0)}`}
          </button>
        </div>
      </div>

      <div className="grid grid-cols-3 gap-3 p-4">
        <div>
          <div className="text-[11px] uppercase tracking-wide text-white/40">To be paid</div>
          <div className="mt-1 text-xl font-semibold text-emerald-300">
            {peso(preview?.payable_cents ?? 0)}
          </div>
          <div className="text-[11px] text-white/40">{counts.pay} courier(s)</div>
        </div>
        <div>
          <div className="text-[11px] uppercase tracking-wide text-white/40">Cash held by couriers</div>
          <div className="mt-1 text-xl font-semibold text-amber-300">{peso(counts.heldCents)}</div>
          <div className="text-[11px] text-white/40">{counts.holding} blocked until remitted</div>
        </div>
        <div>
          <div className="text-[11px] uppercase tracking-wide text-white/40">Open ledgers</div>
          <div className="mt-1 text-xl font-semibold text-white">{preview?.rows.length ?? 0}</div>
        </div>
      </div>

      {error && (
        <div className="flex items-center gap-2 border-t border-white/5 p-4 text-[12px] text-amber-300">
          <AlertTriangle className="h-4 w-4" /> {error}
        </div>
      )}

      {handinsError && (
        <div className="flex items-center gap-2 border-t border-white/5 p-4 text-[12px] text-amber-300">
          <AlertTriangle className="h-4 w-4" /> {handinsError}
        </div>
      )}
      {handins && <CashHandinsSection data={handins} onDone={() => void load()} />}

      <div className="overflow-x-auto border-t border-white/5">
        <table className="w-full min-w-[620px] text-left text-[13px]">
          <thead className="bg-white/[0.03] text-[11px] uppercase tracking-wide text-white/40">
            <tr>
              <th className="px-4 py-3">Courier</th>
              <th className="px-4 py-3 text-right">Balance</th>
              <th className="px-4 py-3 text-right">Cash held</th>
              <th className="px-4 py-3">Next run</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-white/5">
            {loading && !preview && (
              <tr><td colSpan={4} className="px-4 py-8 text-center text-white/40">Loading…</td></tr>
            )}
            {preview?.rows.length === 0 && !loading && (
              <tr>
                <td colSpan={4} className="px-4 py-8 text-center text-white/40">
                  <Wallet className="mx-auto mb-2 h-5 w-5 opacity-40" />
                  No open courier ledgers this period.
                </td>
              </tr>
            )}
            {preview?.rows.map((r) => (
              <tr key={r.courier_id}>
                <td className="px-4 py-3 font-mono text-[11px] text-white/60">
                  {r.courier_id.slice(0, 8)}
                </td>
                <td className="px-4 py-3 text-right font-mono text-white">
                  {peso(r.balance_cents)}
                </td>
                <td className="px-4 py-3 text-right font-mono text-amber-300">
                  {r.cash_held_cents > 0 ? peso(r.cash_held_cents) : "—"}
                </td>
                <td className="px-4 py-3">
                  <DispositionCell d={r.disposition} held={r.cash_held_cents} />
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </GlassCard>
  );
}
