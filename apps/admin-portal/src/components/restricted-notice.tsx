"use client";
/** Said above every page while the company cannot take new orders. */
import { useEffect, useState } from "react";
import { useTranslations } from "next-intl";
import { AlertTriangle } from "lucide-react";
import { createIdentityApi, type Standing } from "@/lib/api/identity";
import { onRestricted } from "@/lib/auth/auth-fetch";

export function RestrictedBanner({ standing }: { standing?: Standing }) {
  const t = useTranslations("restricted");
  if (standing?.state !== "restricted") return null;
  // Only people who manage the company are told why.
  const reason = standing.restriction_note?.trim();
  return (
    <div role="status" className="mb-4 flex gap-3 rounded-xl border border-amber-signal/40 bg-amber-surface p-4 text-sm text-amber-signal">
      <AlertTriangle aria-hidden className="mt-0.5 h-4 w-4 flex-shrink-0" />
      <div className="min-w-0">
        <p className="font-medium">{t("message")}</p>
        {reason && <p className="mt-1 break-words text-white/70">{t.rich("reason", { reason, v: (chunks) => <bdi>{chunks}</bdi> })}</p>}
      </div>
    </div>
  );
}

/** Reads once when the layout loads, and again after a refusal for it. */
export function RestrictedNotice() {
  const [standing, setStanding] = useState<Standing>();

  useEffect(() => {
    let live = true;
    const read = () => {
      createIdentityApi().getTenant()
        .then((t) => { if (live) setStanding(t.standing); })
        .catch(() => {});
    };
    read();
    const off = onRestricted(read);
    return () => { live = false; off(); };
  }, []);

  return <RestrictedBanner standing={standing} />;
}
