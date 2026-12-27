"use client";
/** The switch that lets sellers apply, and the page to send them to. */
import { useCallback, useEffect, useState } from "react";
import { button } from "@/components/dialog";
import { CopyButton } from "@/components/invite-link";
import { GlassCard } from "@/components/ui/glass-card";
import { Refusal, teamApi } from "@/lib/api/team";
import { sellLink } from "@/lib/team/view";

export function SellWithUs({ slug }: { slug: string }) {
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<Refusal | null>(null);

  const load = useCallback(async () => {
    try {
      setEnabled((await teamApi.vendorSignup()).enabled);
    } catch (e) {
      setFailure(e as Refusal);
    }
  }, []);
  useEffect(() => { void load(); }, [load]);

  async function toggle() {
    setBusy(true);
    setFailure(null);
    try {
      await teamApi.setVendorSignup(!enabled);
      setEnabled(!enabled);
    } catch (e) {
      setFailure(e as Refusal);
    } finally {
      setBusy(false);
    }
  }

  const link = slug && typeof window !== "undefined" ? sellLink(window.location.origin, slug) : "";

  return (
    <GlassCard size="sm">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="min-w-0">
          <h2 className="text-sm font-semibold text-white">Sell with us</h2>
          <p className="text-xs text-white/40">When on, sellers can ask to join from your own page. You approve each store.</p>
        </div>
        {failure?.status === 404 && enabled === null ? (
          <p role="status" className="text-sm text-white/40">Not available yet</p>
        ) : enabled !== null ? (
          <button
            type="button"
            role="switch"
            aria-checked={enabled}
            aria-label="Sell with us"
            disabled={busy}
            onClick={() => void toggle()}
            className={enabled ? button.primary : button.plain}
          >
            {enabled ? "On" : "Off"}
          </button>
        ) : null}
      </div>
      {failure && !(failure.status === 404 && enabled === null) && (
        <p role="alert" className="mt-2 text-sm text-red-signal">{failure.message}</p>
      )}
      {enabled && link && (
        <div className="mt-3 flex flex-wrap items-center gap-2">
          <p className="min-w-0 break-all font-mono text-xs text-white/70" dir="ltr">{link}</p>
          <CopyButton text={link} label="Copy link" className={button.plain} />
        </div>
      )}
    </GlassCard>
  );
}
