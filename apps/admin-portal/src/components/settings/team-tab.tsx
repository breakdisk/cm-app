"use client";
/** Settings, Team: who works here and who has been invited. */
import { useCallback, useEffect, useState } from "react";
import { ConfirmDialog, Dialog, button, field } from "@/components/dialog";
import { useInvitationActions } from "@/components/invitation-actions";
import { GlassCard } from "@/components/ui/glass-card";
import { NeonBadge, type BadgeVariant } from "@/components/ui/neon-badge";
import { createIdentityApi } from "@/lib/api/identity";
import { Refusal, teamApi, type Invitation, type IssuedInvitation, type TeamMember } from "@/lib/api/team";
import {
  STAFF_ROLES, inviteState, listState, memberState, roleDescription, roleLabel, type PersonState,
} from "@/lib/team/view";

const BADGE: Record<PersonState, BadgeVariant> = {
  Active: "green",
  Off: "muted",
  Invited: "cyan",
  "Invitation expired": "amber",
};

const row = "flex flex-col gap-3 p-4 lg:flex-row lg:items-center lg:justify-between";

export function TeamTab() {
  const [members, setMembers] = useState<TeamMember[]>([]);
  const [invites, setInvites] = useState<Invitation[]>([]);
  const [loading, setLoading] = useState(true);
  const [failure, setFailure] = useState<Refusal | null>(null);
  const [inviteNote, setInviteNote] = useState<string | null>(null);
  const [company, setCompany] = useState("");
  const [inviting, setInviting] = useState(false);
  const [switching, setSwitching] = useState<TeamMember | null>(null);
  const [notice, setNotice] = useState("");

  const load = useCallback(async () => {
    setLoading(true);
    const [team, open] = await Promise.allSettled([teamApi.members(), teamApi.invitations("staff")]);
    if (team.status === "fulfilled") {
      setMembers(team.value);
      setFailure(null);
    } else {
      setFailure(team.reason as Refusal);
    }
    if (open.status === "fulfilled") {
      setInvites(open.value);
      setInviteNote(null);
    } else {
      const reason = open.reason as Refusal;
      setInviteNote(reason.status === 404 ? "Invitations are not available yet." : reason.message);
    }
    setLoading(false);
  }, []);

  useEffect(() => { void load(); }, [load]);
  useEffect(() => {
    createIdentityApi().getTenant().then((t) => setCompany(t.name)).catch(() => {});
  }, []);

  const actions = useInvitationActions(company, () => void load());
  const state = listState({ loading, status: failure?.status, count: members.length + invites.length });

  if (state === "unavailable") {
    return <GlassCard><p role="status" className="text-sm text-white/60">Not available yet</p></GlassCard>;
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <p className="text-sm text-white/40">People who work in this company.</p>
        <button type="button" className={button.primary} onClick={() => setInviting(true)}>Invite person</button>
      </div>

      {failure && <p role="alert" className="text-sm text-red-signal">{failure.message}</p>}
      {inviteNote && <p role="status" className="text-sm text-amber-signal">{inviteNote}</p>}
      {notice && <p role="status" className="text-sm text-green-signal">{notice}</p>}

      {state !== "failed" && (
        <GlassCard padding="none">
          {state === "loading" && <p role="status" className="p-6 text-sm text-white/40">Loading…</p>}
          {state === "empty" && <p className="p-6 text-sm text-white/40">Nobody here yet. Invite your first person.</p>}
          <ul className="divide-y divide-white/[0.06]">
            {members.map((m) => (
              <MemberRow
                key={m.id}
                member={m}
                onSwitch={() => setSwitching(m)}
                onSaved={(text) => { setNotice(text); void load(); }}
              />
            ))}
            {invites.map((inv) => {
              const status = inviteState(inv);
              const name = [inv.first_name, inv.last_name].filter(Boolean).join(" ") || inv.email;
              return (
                <li key={inv.id} className={row}>
                  <div className="min-w-0">
                    <p className="flex flex-wrap items-center gap-2 text-sm font-medium text-white">
                      <span className="min-w-0 break-words">{name}</span>
                      <NeonBadge variant={BADGE[status]}>{status}</NeonBadge>
                    </p>
                    <p className="break-words text-xs text-white/40">{inv.email} · {roleLabel(inv.role)}</p>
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
        </GlassCard>
      )}

      {inviting && (
        <InviteForm
          onClose={() => setInviting(false)}
          onInvited={(result) => { setInviting(false); actions.shown(result); }}
        />
      )}
      {switching && (
        <ConfirmDialog
          title={switching.active ? `Switch off ${switching.name}?` : `Switch on ${switching.name}?`}
          body={switching.active ? "They can no longer sign in." : "They can sign in again."}
          confirmLabel={switching.active ? "Switch off" : "Switch on"}
          danger={switching.active}
          onClose={() => setSwitching(null)}
          onConfirm={async () => {
            await teamApi.setActive(switching.id, !switching.active);
            setNotice(`${switching.name} is switched ${switching.active ? "off" : "on"}.`);
            setSwitching(null);
            void load();
          }}
        />
      )}
      {actions.dialogs}
    </div>
  );
}

function MemberRow({ member, onSwitch, onSaved }: { member: TeamMember; onSwitch: () => void; onSaved: (text: string) => void }) {
  const current = member.role === "admin" ? "tenant_admin" : member.role;
  const [role, setRole] = useState(current);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => setRole(current), [current]);
  const status = memberState(member);
  const options: string[] = (STAFF_ROLES as readonly string[]).includes(current) ? [...STAFF_ROLES] : [current, ...STAFF_ROLES];
  const lastSeen = member.last_login_at ? new Date(member.last_login_at).toLocaleDateString() : "never";

  async function save() {
    setBusy(true);
    setError(null);
    try {
      await teamApi.setRole(member.id, role);
      onSaved(`${member.name} is now ${roleLabel(role)}.`);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Something went wrong. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <li className={row}>
      <div className="min-w-0">
        <p className="flex flex-wrap items-center gap-2 text-sm font-medium text-white">
          <span className="min-w-0 break-words">{member.name || member.email}</span>
          <NeonBadge variant={BADGE[status]}>{status}</NeonBadge>
          {member.is_me && <span className="text-xs text-white/40">You</span>}
        </p>
        <p className="break-words text-xs text-white/40">{member.email} · Last sign-in: {lastSeen}</p>
        {error && <p role="alert" className="mt-1 text-xs text-red-signal">{error}</p>}
      </div>
      {member.is_me ? (
        <p className="text-sm text-white/60">{roleLabel(member.role)}</p>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <select
            className={`${field} mt-0 w-full sm:w-44`}
            aria-label={`Role of ${member.name}`}
            value={role}
            onChange={(e) => setRole(e.target.value)}
          >
            {options.map((r) => <option key={r} value={r}>{roleLabel(r)}</option>)}
          </select>
          {role !== current && (
            <button type="button" className={button.primary} disabled={busy} onClick={() => void save()} aria-label={`Save role of ${member.name}`}>
              {busy ? "Saving…" : "Save"}
            </button>
          )}
          <button
            type="button"
            className={member.active ? button.danger : button.plain}
            aria-label={`Switch ${member.active ? "off" : "on"} ${member.name}`}
            onClick={onSwitch}
          >
            {member.active ? "Switch off" : "Switch on"}
          </button>
        </div>
      )}
    </li>
  );
}

function InviteForm({ onClose, onInvited }: { onClose: () => void; onInvited: (result: IssuedInvitation) => void }) {
  const [first, setFirst] = useState("");
  const [last, setLast] = useState("");
  const [email, setEmail] = useState("");
  const [role, setRole] = useState<string>("dispatcher");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      onInvited(await teamApi.invite({
        email: email.trim().toLowerCase(),
        role,
        first_name: first.trim(),
        last_name: last.trim(),
      }));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Something went wrong. Try again.");
      setBusy(false);
    }
  }

  const label = "block text-xs font-medium text-white/60";
  return (
    <Dialog title="Invite person" onClose={onClose}>
      <form onSubmit={(e) => void submit(e)} className="space-y-3">
        <label className={label}>First name<input className={field} required maxLength={100} value={first} onChange={(e) => setFirst(e.target.value)} /></label>
        <label className={label}>Last name<input className={field} required maxLength={100} value={last} onChange={(e) => setLast(e.target.value)} /></label>
        <label className={label}>Email<input className={field} type="email" required value={email} onChange={(e) => setEmail(e.target.value)} /></label>
        <label className={label}>
          Role
          <select className={field} value={role} onChange={(e) => setRole(e.target.value)} aria-describedby="invite-role-help">
            {STAFF_ROLES.map((r) => <option key={r} value={r}>{roleLabel(r)}</option>)}
          </select>
        </label>
        <p id="invite-role-help" className="text-xs text-white/40">{roleDescription(role)}</p>
        {error && <p role="alert" className="text-sm text-red-signal">{error}</p>}
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" className={button.plain} onClick={onClose}>Back</button>
          <button type="submit" className={button.primary} disabled={busy}>{busy ? "Inviting…" : "Invite"}</button>
        </div>
      </form>
    </Dialog>
  );
}
