"use client";

import { Loader2, RefreshCw } from "lucide-react";

interface Props {
  email: string;
  /** Null when the user is linked to the carrier. */
  linkError: string | null;
  retrying: boolean;
  onRetry: () => void;
}

export function PartnerLinkNotice({ email, linkError, retrying, onRetry }: Props) {
  if (linkError === null) {
    return (
      <div className="rounded-xl border border-green-signal/30 bg-green-signal/5 p-4">
        <p className="text-xs font-semibold text-green-signal">Partner user linked</p>
        <p className="text-2xs font-mono text-white/40 mt-0.5">
          Ask <span className="text-white/70">{email}</span> to sign in to the Partner Portal with this email. No
          password is issued. If they are already signed in, access appears when their session refreshes (within an
          hour) or after they sign in again.
        </p>
      </div>
    );
  }
  return (
    <div role="alert" className="rounded-xl border border-amber-signal/30 bg-amber-signal/5 p-4 space-y-2">
      <p className="text-xs font-semibold text-amber-signal">User created, but not linked to this carrier yet</p>
      <p className="text-2xs font-mono text-white/50">
        <span className="text-white/70">{email}</span> cannot use this carrier in the Partner Portal until linked. {linkError}
      </p>
      <button
        type="button"
        onClick={onRetry}
        disabled={retrying}
        className="flex items-center gap-1.5 rounded-lg border border-amber-signal/40 bg-amber-signal/10 px-3 py-2 text-xs font-semibold text-amber-signal hover:bg-amber-signal/20 transition-colors disabled:opacity-50"
      >
        {retrying ? <Loader2 size={12} className="animate-spin" /> : <RefreshCw size={12} />}
        Retry link
      </button>
    </div>
  );
}
