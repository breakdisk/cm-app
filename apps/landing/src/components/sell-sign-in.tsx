"use client";

import { useState } from "react";
import { Alert } from "@/components/auth-card";
import { SignInMethods } from "@/components/sign-in-methods";
import { PendingInvitations } from "@/components/pending-invitations";
import { postSession, type Pending } from "@/lib/invitations";

export function SellSignIn({ slug }: { slug: string }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState<Pending | null>(null);

  async function apply(idToken: string) {
    setBusy(true);
    setError(null);
    const out = await postSession({ idToken, role: "merchant", vendorCompany: slug });
    if (out.kind === "in") return window.location.assign(out.next);
    if (out.kind === "pending") setPending(out.pending);
    else setError(out.sentence);
    setBusy(false);
  }

  if (pending) return <PendingInvitations {...pending} onCancel={() => setPending(null)} />;
  return (
    <>
      {error && <Alert>{error}</Alert>}
      <SignInMethods callbackPath={`/sell/${encodeURIComponent(slug)}`} onIdToken={apply} busy={busy} />
    </>
  );
}
