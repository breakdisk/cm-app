"use client";

import { Suspense, useCallback, useEffect, useState } from "react";
import { useSearchParams } from "next/navigation";
import { Alert, AuthCard } from "@/components/auth-card";
import { SignInMethods } from "@/components/sign-in-methods";
import { PendingInvitations } from "@/components/pending-invitations";
import { goneSentence, invitationPage, postSession, type InvitationView, type Pending } from "@/lib/invitations";

type Loaded = { view: InvitationView | null } | "loading" | "failed";

function JoinInner() {
  const token = useSearchParams().get("token") ?? "";
  const [loaded, setLoaded] = useState<Loaded>("loading");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState<Pending | null>(null);

  const load = useCallback(async () => {
    setLoaded("loading");
    if (!token) return setLoaded({ view: null });
    try {
      const res = await fetch("/api/invitations/preview", {
        method:  "POST",
        headers: { "Content-Type": "application/json" },
        body:    JSON.stringify({ token }),
      });
      if (res.status === 404) return setLoaded({ view: null });
      if (!res.ok) return setLoaded("failed");
      setLoaded({ view: (await res.json()) as InvitationView });
    } catch {
      setLoaded("failed");
    }
  }, [token]);

  useEffect(() => { void load(); }, [load]);

  async function join(idToken: string) {
    setBusy(true);
    setError(null);
    // The server takes the portal from the invitation.
    const out = await postSession({ idToken, invitationToken: token });
    if (out.kind === "in") return window.location.assign(out.next);
    if (out.kind === "pending") setPending(out.pending);
    else if (out.state) setError(goneSentence(out.state));
    else setError(out.sentence);
    setBusy(false);
  }

  if (loaded === "loading") {
    return <p role="status" className="text-sm text-white/60">Opening your invitation...</p>;
  }
  if (loaded === "failed") {
    return (
      <>
        <Alert>We could not open your invitation. Please try again.</Alert>
        <button type="button" onClick={() => void load()} className="w-full rounded-xl bg-cyan-neon px-4 py-3 text-sm font-semibold text-[#050810]">
          Try again
        </button>
      </>
    );
  }

  const page = invitationPage(loaded.view);
  if (page.kind === "gone") {
    return (
      <>
        <h1 className="mb-3 text-2xl font-bold text-white font-heading">Invitation</h1>
        <Alert>{page.sentence}</Alert>
        <a href="/login" className="inline-flex min-h-11 items-center text-sm text-cyan-neon underline focus-visible:outline focus-visible:outline-2 focus-visible:outline-cyan-neon">Already joined? Sign in</a>
      </>
    );
  }
  return (
    <>
      <h1 className="mb-2 text-2xl font-bold text-white font-heading">{page.title}</h1>
      <p className="mb-6 text-sm text-white/60">{page.hint}</p>
      {error && <Alert>{error}</Alert>}
      {pending ? (
        <PendingInvitations {...pending} onCancel={() => setPending(null)} />
      ) : (
        <SignInMethods callbackPath={`/join?token=${encodeURIComponent(token)}`} onIdToken={join} busy={busy} verb="Join" />
      )}
    </>
  );
}

export default function JoinPage() {
  return (
    <AuthCard>
      <Suspense>
        <JoinInner />
      </Suspense>
    </AuthCard>
  );
}
