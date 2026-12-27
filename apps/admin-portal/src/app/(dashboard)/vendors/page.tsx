"use client";
/**
 * Admin Portal — OmniDeliv vendor review.
 *
 * A store applies from the merchant portal and lands in `onboarding`. Nothing
 * customer-facing shows it until an operator approves it here: `find_near`,
 * which is what puts a shop in front of a customer, returns active stores only.
 *
 * This page is the missing half of that flow. The approve endpoint existed and
 * the apply endpoint existed; neither had a caller, so every vendor on the
 * platform had been inserted by hand in SQL.
 *
 * Vendors are also invited from here, and turned down here.
 */
import { useCallback, useEffect, useState } from "react";
import { motion } from "framer-motion";
import { Store, RefreshCw, CheckCircle2, AlertTriangle } from "lucide-react";
import { toast } from "sonner";

import { variants } from "@/lib/design-system/tokens";
import { GlassCard } from "@/components/ui/glass-card";
import {
  fetchVendors, approveVendor, rejectVendor, switchOffVendorLogin, type AdminVendor,
} from "@/lib/api/vendors";
import { createIdentityApi } from "@/lib/api/identity";
import { Dialog, button, field } from "@/components/dialog";
import { VendorInvitations } from "@/components/vendors/vendor-invitations";
import { SellWithUs } from "@/components/vendors/sell-with-us";
import { WebOrderingControl } from "@/components/vendors/web-ordering-control";

function statusPill(v: AdminVendor) {
  const status = v.status;
  const base = "rounded-full px-2 py-0.5 text-[11px] font-medium";
  if (status === "active") {
    return <span className={`${base} bg-emerald-400/10 text-emerald-300`}>active</span>;
  }
  if (status === "onboarding") {
    return <span className={`${base} bg-amber-400/10 text-amber-300`}>awaiting review</span>;
  }
  if (status === "offboarded" && v.rejected_reason) {
    return <span className={`${base} bg-rose-400/10 text-rose-300`}>rejected</span>;
  }
  return <span className={`${base} bg-white/5 text-white/50`}>{status}</span>;
}

export default function VendorsPage() {
  const [vendors, setVendors] = useState<AdminVendor[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [rejecting, setRejecting] = useState<AdminVendor | null>(null);
  // Stores rejected whose login could not be switched off afterwards.
  const [stillOn, setStillOn] = useState<{ userId: string; name: string; why: string }[]>([]);
  const [notice, setNotice] = useState("");
  const [company, setCompany] = useState({ name: "", slug: "" });

  useEffect(() => {
    createIdentityApi()
      .getTenant()
      .then((t) => setCompany({ name: t.name, slug: t.slug }))
      .catch(() => {});
  }, []);

  async function switchOff(userId: string, name: string) {
    try {
      const done = await switchOffVendorLogin(userId);
      setStillOn((list) => list.filter((x) => x.userId !== userId));
      setNotice(done
        ? `${name} is rejected and the login is switched off.`
        : `${name} is rejected. The login belongs to your team, so it stays on.`);
    } catch (e) {
      const why = e instanceof Error ? e.message : "Something went wrong. Try again.";
      setStillOn((list) => [...list.filter((x) => x.userId !== userId), { userId, name, why }]);
    }
  }

  async function reject(v: AdminVendor, reason: string) {
    await rejectVendor(v.id, reason);
    setRejecting(null);
    setNotice(`${v.name} is rejected.`);
    if (v.owner_user_id) await switchOff(v.owner_user_id, v.name);
    await load();
  }

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setVendors(await fetchVendors());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : "could not load vendors");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function approve(v: AdminVendor) {
    setBusy(v.id);
    try {
      await approveVendor(v.id);
      toast.success(`${v.name} is now live to customers`);
      await load();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "approval failed");
    } finally {
      setBusy(null);
    }
  }

  const pending = vendors.filter((v) => v.status === "onboarding");

  return (
    <motion.div
      variants={variants.fadeIn}
      initial="hidden"
      animate="visible"
      className="space-y-5 p-4 sm:p-6"
    >
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="min-w-0">
          <h1 className="font-heading text-lg font-semibold text-white">OmniDeliv Vendors</h1>
          <p className="mt-1 text-sm text-white/50">
            {pending.length === 0
              ? "Nothing is waiting for review."
              : `${pending.length} store${pending.length === 1 ? "" : "s"} waiting for review.`}
          </p>
        </div>
        <button
          type="button"
          onClick={() => void load()}
          className="inline-flex items-center gap-2 self-start rounded-lg border border-white/10 px-3 py-1.5 text-xs text-white/70 hover:bg-white/5"
        >
          <RefreshCw className="h-3.5 w-3.5" />
          Refresh
        </button>
      </div>

      {error && (
        <GlassCard className="p-4">
          <p className="text-sm text-rose-300">{error}</p>
        </GlassCard>
      )}

      {notice && <p role="status" className="text-sm text-emerald-300">{notice}</p>}
      {stillOn.map((x) => (
        <GlassCard key={x.userId} size="sm">
          <div role="alert" className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <p className="text-sm text-amber-300">
              {x.name} was rejected, but the login is still switched on. {x.why}
            </p>
            <button type="button" className={button.danger} onClick={() => void switchOff(x.userId, x.name)}>
              Switch login off
            </button>
          </div>
        </GlassCard>
      ))}

      <SellWithUs slug={company.slug} />
      <VendorInvitations company={company.name} />

      {loading ? (
        <GlassCard className="p-8 text-center">
          <p className="text-sm text-white/40">Loading…</p>
        </GlassCard>
      ) : vendors.length === 0 ? (
        <GlassCard className="p-8 text-center">
          <Store className="mx-auto mb-3 h-8 w-8 text-white/30" />
          <p className="text-white/60">No vendor stores yet.</p>
          <p className="mt-2 text-xs text-white/40">
            Invite a vendor, or switch on &ldquo;Sell with us&rdquo;.
          </p>
        </GlassCard>
      ) : (
        <GlassCard padding="none">
          <div className="divide-y divide-white/5">
            {vendors.map((v) => (
              <div key={v.id} className="flex flex-col gap-3 p-4 sm:flex-row sm:items-center sm:justify-between">
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="truncate font-medium text-white">{v.name}</span>
                    {statusPill(v)}
                    <span className="text-[11px] uppercase tracking-wide text-white/30">{v.vertical}</span>
                  </div>
                  <p className="mt-1 truncate text-xs text-white/45">{v.address}</p>
                  {v.rejected_reason && (
                    <p className="mt-1 break-words text-xs text-rose-300">Reason: {v.rejected_reason}</p>
                  )}
                  {!v.has_owner && (
                    <p className="mt-1.5 inline-flex items-center gap-1.5 text-xs text-amber-300/90">
                      <AlertTriangle className="h-3.5 w-3.5" />
                      No login owns this store — nobody can edit its catalog.
                    </p>
                  )}
                </div>

                {v.status === "active" && <WebOrderingControl vendor={v} onChanged={load} />}

                {v.status === "onboarding" && (
                  <div className="flex shrink-0 flex-wrap gap-2">
                    <button
                      type="button"
                      onClick={() => void approve(v)}
                      disabled={busy === v.id}
                      aria-label={`Approve ${v.name}`}
                      className="inline-flex min-h-11 items-center gap-2 rounded-lg bg-emerald-500/90 px-3 text-xs font-medium text-[#04140d] hover:bg-emerald-400 disabled:opacity-40"
                    >
                      <CheckCircle2 className="h-3.5 w-3.5" />
                      {busy === v.id ? "Approving…" : "Approve"}
                    </button>
                    <button
                      type="button"
                      onClick={() => setRejecting(v)}
                      aria-label={`Reject ${v.name}`}
                      className={button.danger}
                    >
                      Reject
                    </button>
                  </div>
                )}
                {v.status === "active" && (
                  <span className="shrink-0 text-xs text-white/30">
                    live since {new Date(v.created_at).toLocaleDateString()}
                  </span>
                )}
              </div>
            ))}
          </div>
        </GlassCard>
      )}

      {rejecting && (
        <RejectDialog
          name={rejecting.name}
          onClose={() => setRejecting(null)}
          onReject={(reason) => reject(rejecting, reason)}
        />
      )}
    </motion.div>
  );
}

function RejectDialog({ name, onClose, onReject }: { name: string; onClose: () => void; onReject: (reason: string) => Promise<void> }) {
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await onReject(reason.trim());
    } catch (err) {
      setError(err instanceof Error ? err.message : "Something went wrong. Try again.");
      setBusy(false);
    }
  }

  return (
    <Dialog title={`Reject ${name}?`} onClose={onClose}>
      <form onSubmit={(e) => void submit(e)} className="space-y-3 text-sm text-white/70">
        <p>The store is not shown to customers, and the vendor&apos;s login is switched off.</p>
        <label className="block text-xs font-medium text-white/60">
          Reason
          <textarea className={`${field} py-2`} required maxLength={500} rows={4} value={reason} onChange={(e) => setReason(e.target.value)} />
        </label>
        {error && <p role="alert" className="text-red-signal">{error}</p>}
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" className={button.plain} onClick={onClose}>Back</button>
          <button type="submit" className={button.danger} disabled={busy || !reason.trim()}>
            {busy ? "Rejecting…" : "Reject"}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
