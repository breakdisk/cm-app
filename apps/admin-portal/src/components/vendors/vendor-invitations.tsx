"use client";
/** Inviting a vendor, and the invitations still open. */
import { useCallback, useEffect, useState } from "react";
import { Dialog, button, field } from "@/components/dialog";
import { useInvitationActions } from "@/components/invitation-actions";
import { GlassCard } from "@/components/ui/glass-card";
import { NeonBadge } from "@/components/ui/neon-badge";
import { Refusal, teamApi, type Invitation, type IssuedInvitation } from "@/lib/api/team";
import { inviteState, listState } from "@/lib/team/view";

export function VendorInvitations({ company }: { company: string }) {
  const [invites, setInvites] = useState<Invitation[]>([]);
  const [loading, setLoading] = useState(true);
  const [failure, setFailure] = useState<Refusal | null>(null);
  const [inviting, setInviting] = useState(false);

  const load = useCallback(async () => {
    try {
      setInvites(await teamApi.invitations("vendor"));
      setFailure(null);
    } catch (e) {
      setFailure(e as Refusal);
    } finally {
      setLoading(false);
    }
  }, []);
  useEffect(() => { void load(); }, [load]);

  const actions = useInvitationActions(company, () => void load());
  const state = listState({ loading, status: failure?.status, count: invites.length });

  return (
    <GlassCard padding="none">
      <div className="flex flex-col gap-3 p-4 sm:flex-row sm:items-center sm:justify-between">
        <h2 className="text-sm font-semibold text-white">Vendor invitations</h2>
        {state !== "unavailable" && (
          <button type="button" className={button.primary} onClick={() => setInviting(true)}>Invite vendor</button>
        )}
      </div>
      {state === "unavailable" && <p role="status" className="px-4 pb-4 text-sm text-white/40">Not available yet</p>}
      {state === "loading" && <p role="status" className="px-4 pb-4 text-sm text-white/40">Loading…</p>}
      {state === "empty" && <p className="px-4 pb-4 text-sm text-white/40">No open invitations.</p>}
      {failure && state !== "unavailable" && <p role="alert" className="px-4 pb-4 text-sm text-red-signal">{failure.message}</p>}
      {invites.length > 0 && (
        <ul className="divide-y divide-white/5 border-t border-white/5">
          {invites.map((inv) => {
            const status = inviteState(inv);
            const name = inv.store_name || inv.email;
            return (
              <li key={inv.id} className="flex flex-col gap-3 p-4 sm:flex-row sm:items-center sm:justify-between">
                <div className="min-w-0">
                  <p className="flex flex-wrap items-center gap-2 text-sm font-medium text-white">
                    <span className="min-w-0 break-words">{name}</span>
                    <NeonBadge variant={status === "Invited" ? "cyan" : "amber"}>{status}</NeonBadge>
                  </p>
                  <p className="break-words text-xs text-white/40">{inv.email}{inv.phone ? ` · ${inv.phone}` : ""}</p>
                </div>
                <div className="flex flex-wrap gap-2">
                  <button type="button" className={button.plain} aria-label={`Send again to ${name}`} onClick={() => actions.sendAgain(inv)}>
                    Send again
                  </button>
                  <button type="button" className={button.danger} aria-label={`Cancel the invitation for ${name}`} onClick={() => actions.cancel(inv)}>
                    Cancel
                  </button>
                </div>
              </li>
            );
          })}
        </ul>
      )}
      {inviting && (
        <InviteVendorForm
          onClose={() => setInviting(false)}
          onInvited={(result) => { setInviting(false); actions.shown(result); }}
        />
      )}
      {actions.dialogs}
    </GlassCard>
  );
}

function InviteVendorForm({ onClose, onInvited }: { onClose: () => void; onInvited: (result: IssuedInvitation) => void }) {
  const [form, setForm] = useState({ store: "", first: "", last: "", email: "", phone: "" });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = (key: keyof typeof form) => (e: React.ChangeEvent<HTMLInputElement>) =>
    setForm((f) => ({ ...f, [key]: e.target.value }));

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      onInvited(await teamApi.invite({
        role: "vendor",
        store_name: form.store.trim(),
        first_name: form.first.trim(),
        last_name: form.last.trim(),
        email: form.email.trim().toLowerCase(),
        phone: form.phone.trim() || undefined,
      }));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Something went wrong. Try again.");
      setBusy(false);
    }
  }

  const label = "block text-xs font-medium text-white/60";
  return (
    <Dialog title="Invite vendor" onClose={onClose}>
      <form onSubmit={(e) => void submit(e)} className="space-y-3">
        <label className={label}>Store name<input className={field} required maxLength={100} value={form.store} onChange={set("store")} /></label>
        <label className={label}>Contact first name<input className={field} required maxLength={100} value={form.first} onChange={set("first")} /></label>
        <label className={label}>Contact last name<input className={field} required maxLength={100} value={form.last} onChange={set("last")} /></label>
        <label className={label}>Email<input className={field} type="email" required value={form.email} onChange={set("email")} /></label>
        <label className={label}>Phone (optional)<input className={field} type="tel" maxLength={30} value={form.phone} onChange={set("phone")} /></label>
        {error && <p role="alert" className="text-sm text-red-signal">{error}</p>}
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" className={button.plain} onClick={onClose}>Back</button>
          <button type="submit" className={button.primary} disabled={busy}>{busy ? "Inviting…" : "Invite"}</button>
        </div>
      </form>
    </Dialog>
  );
}
