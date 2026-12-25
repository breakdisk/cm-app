"use client";
/** What a rates page shows about whose rates these are: a picker, or why there are none. */
import { GlassCard } from "@/components/ui/glass-card";
import { carrierIdOf } from "@/lib/api/carriers";
import type { RatesCarrier } from "@/lib/rates/use-rates-carrier";

export function PartnerBar({ partner }: { partner: RatesCarrier }) {
  const { status, carrier, choices, selectedId, error, select, reload } = partner;

  if (status === "not_linked") {
    return (
      <GlassCard size="sm">
        <p className="text-sm text-white/70">
          This login is not linked to a partner. Ask your company admin to invite you as a partner user.
        </p>
      </GlassCard>
    );
  }

  return (
    <>
      {choices && (
        <GlassCard size="sm">
          <label className="flex flex-col gap-2 sm:flex-row sm:items-center">
            <span className="text-sm font-semibold text-white">Choose a partner</span>
            <select
              value={selectedId}
              onChange={(e) => select(e.target.value)}
              className="min-h-11 w-full rounded-lg border border-glass-border bg-glass-100 px-3 text-sm text-white outline-none focus:border-cyan-neon/40 sm:w-80"
            >
              <option value="" style={{ background: "#0d1422" }}>Select…</option>
              {choices.map((c) => (
                <option key={carrierIdOf(c)} value={carrierIdOf(c)} style={{ background: "#0d1422" }}>
                  {c.name} ({c.code})
                </option>
              ))}
            </select>
          </label>
          {choices.length === 0 && <p className="mt-2 text-xs text-white/50">There are no partners yet.</p>}
        </GlassCard>
      )}

      {status === "error" && (
        <GlassCard size="sm">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <p className="text-xs font-mono text-red-signal">{error}</p>
            <button
              onClick={() => (choices && selectedId ? select(selectedId) : reload())}
              className="min-h-11 rounded-lg border border-glass-border px-4 text-xs text-white/70 hover:text-white transition-colors"
            >
              Try again
            </button>
          </div>
        </GlassCard>
      )}

      {status === "loading" && !carrier && (
        <GlassCard size="sm">
          <div className="h-8 animate-pulse rounded bg-glass-200" />
        </GlassCard>
      )}
    </>
  );
}
