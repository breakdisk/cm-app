"use client";

import { useState } from "react";
import { Loader2 } from "lucide-react";
import { Alert } from "@/components/auth-card";
import { portalForRole, postSession, roleLabel, type Pending, type PendingInvitation } from "@/lib/invitations";

/** The invitations waiting for an address. Choosing one sends the same sign-in again. */
export function PendingInvitations({ idToken, invitations, onCancel }: Pending & { onCancel: () => void }) {
  const [joining, setJoining] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function join(invitation: PendingInvitation) {
    setJoining(invitation.id);
    setError(null);
    const out = await postSession({ idToken, role: portalForRole(invitation.role), acceptInvitationId: invitation.id });
    // A full load: the portals are separate apps behind a rewrite.
    if (out.kind === "in") return window.location.assign(out.next);
    setError(out.kind === "refused" ? out.sentence : "Sign-in did not work. Please try again.");
    setJoining(null);
  }

  return (
    <div className="flex flex-col gap-3">
      <p className="text-sm text-white/60">
        {invitations.length ? "You have been invited. Choose to join." : "Your invitation is no longer open. Ask for a new link."}
      </p>
      {error && <Alert>{error}</Alert>}
      {invitations.map((i) => (
        <button
          key={i.id}
          type="button"
          onClick={() => void join(i)}
          disabled={joining !== null}
          className="flex w-full items-center justify-center gap-2 break-words rounded-xl border border-cyan-neon/30 bg-cyan-neon/5 px-4 py-3 text-sm font-semibold text-white hover:bg-cyan-neon/10 disabled:opacity-50 focus-visible:outline focus-visible:outline-2 focus-visible:outline-cyan-neon"
        >
          {joining === i.id && <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />}
          <span className="min-w-0">Join {i.company} as {roleLabel(i.role)}?</span>
        </button>
      ))}
      <button type="button" onClick={onCancel} className="min-h-11 text-xs text-white/50 underline hover:text-white focus-visible:outline focus-visible:outline-2 focus-visible:outline-cyan-neon">
        Use a different account
      </button>
    </div>
  );
}
