"use client";
/** Said above every page while the company cannot take new orders. */
import { useEffect, useState } from "react";
import { AlertTriangle } from "lucide-react";
import { identityApi, type Standing } from "@/lib/api/identity";
import { onRestricted } from "@/lib/auth/auth-fetch";

export function RestrictedBanner({ standing }: { standing?: Standing }) {
  if (standing?.state !== "restricted") return null;
  // Only people who manage the company are told why.
  const reason = standing.restriction_note?.trim();
  return (
    <div role="status" className="mb-4 flex gap-3 rounded-xl border border-amber-signal/40 bg-amber-surface p-4 text-sm text-amber-signal">
      <AlertTriangle aria-hidden className="mt-0.5 h-4 w-4 flex-shrink-0" />
      <div className="min-w-0">
        <p className="font-medium">Your company can finish its current work but cannot take new orders.</p>
        {reason && <p className="mt-1 break-words text-white/70">Reason: <bdi>{reason}</bdi></p>}
      </div>
    </div>
  );
}

/** `standing` is what the layout read on load; a later refusal reads it again. */
export function RestrictedNotice({ standing }: { standing?: Standing }) {
  const [later, setLater] = useState<Standing>();

  useEffect(
    () => onRestricted(() => {
      identityApi.getTenant().then((t) => setLater(t.standing)).catch(() => {});
    }),
    [],
  );

  return <RestrictedBanner standing={later ?? standing} />;
}
