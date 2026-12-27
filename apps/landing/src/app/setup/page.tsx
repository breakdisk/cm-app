"use client";

import { Suspense, useEffect, useState } from "react";
import { useSearchParams } from "next/navigation";
import { motion } from "framer-motion";
import { Building2, Globe2, Coins, Loader2, Zap, ArrowRight } from "lucide-react";
import { ApplicationState, HEADING_ID, useApplication } from "@/components/application-state";
import { Alert } from "@/components/auth-card";
import { CURRENCIES, REGIONS } from "@/lib/application";
import { asPortal } from "@/lib/return-path";

/**
 * A company's application.
 *
 * Reached from the login flow when identity returns `onboarding_required=true`,
 * and from the merchant portal. The user arrives with a draft JWT whose only
 * mutating permission is `tenants:update-self`, so this page's one write is the
 * POST to `/api/tenants/finalize`. An approved company goes on to its portal;
 * one that waits for review sees so here.
 */

function SetupPageInner() {
  const searchParams = useSearchParams();
  const role         = asPortal(searchParams.get("role")) ?? "merchant";
  const application  = useApplication(role);

  const [businessName, setBusinessName] = useState("");
  const [currency,     setCurrency]     = useState<string>("AED");
  const [region,       setRegion]       = useState<string>("AE");
  const [loading,      setLoading]      = useState(false);
  const [error,        setError]        = useState<string | null>(null);

  // A rejected application is corrected, not typed again.
  const rejected = application.view === "rejected" ? application.company : null;
  useEffect(() => {
    if (!rejected) return;
    setBusinessName(rejected.name);
    if (rejected.currency) setCurrency(rejected.currency);
    if (rejected.region) setRegion(rejected.region);
  }, [rejected]);

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!businessName.trim() || businessName.trim().length < 2) {
      setError("Please enter your business name.");
      return;
    }
    setLoading(true);
    setError(null);
    setError(await application.send({ business_name: businessName.trim(), currency, region }));
    setLoading(false);
  }

  return (
    <div className="min-h-screen bg-[#050810] flex items-center justify-center px-4">
      <div
        className="pointer-events-none fixed inset-0 opacity-30"
        style={{
          backgroundImage: "linear-gradient(rgba(0,229,255,0.04) 1px, transparent 1px), linear-gradient(90deg, rgba(0,229,255,0.04) 1px, transparent 1px)",
          backgroundSize:  "48px 48px",
        }}
      />

      <motion.div
        initial={{ opacity: 0, y: 24 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.5, ease: [0.16, 1, 0.3, 1] }}
        className="w-full max-w-lg min-w-0"
      >
        <div className="flex items-center gap-2.5 justify-center mb-8">
          <div className="relative w-8 h-8 flex items-center justify-center">
            <div className="absolute inset-0 rounded-lg bg-gradient-to-br from-cyan-neon/30 to-purple-plasma/30" />
            <Zap className="w-4 h-4 text-cyan-neon relative z-10" strokeWidth={2.5} />
          </div>
          <span className="text-lg font-bold tracking-tight font-heading">
            <span className="bg-gradient-to-r from-cyan-neon via-purple-plasma to-green-signal bg-clip-text text-transparent">Cargo</span>
            <span className="text-white">Market</span>
          </span>
        </div>

        {application.view !== "form" && application.view !== "rejected" ? (
          <ApplicationState {...application} />
        ) : (
        <form
          onSubmit={submit}
          className="rounded-2xl border border-white/[0.08] bg-white/[0.03] backdrop-blur-xl p-8 shadow-glass-lg break-words"
        >
          {rejected && (
            <Alert>
              Your application was not approved. {rejected.standing.review_note}
              <span className="mt-1 block">Correct it and send it again.</span>
            </Alert>
          )}
          <h1 id={HEADING_ID} tabIndex={-1} className="text-2xl font-bold text-white mb-1 font-heading focus:outline-none">
            Finish setting up
          </h1>
          <p className="text-sm text-white/40 mb-6">
            Tell us a little about your business — you can change this later.
          </p>

          {error && (
            <div role="alert" className="mb-4 rounded-xl border border-red-500/20 bg-red-500/10 px-4 py-3 text-sm text-red-400">
              {error}
            </div>
          )}

          <label className="block mb-4">
            <span className="flex items-center gap-2 text-xs font-medium text-white/60 mb-1.5">
              <Building2 className="h-3.5 w-3.5 text-cyan-neon" /> Business name
            </span>
            <input
              type="text"
              value={businessName}
              onChange={(e) => setBusinessName(e.target.value)}
              placeholder="Cargo Market PH"
              maxLength={100}
              className="w-full rounded-xl border border-white/[0.08] bg-white/[0.04] px-4 py-3 text-sm text-white placeholder:text-white/20 outline-none focus:border-cyan-neon/40"
              disabled={loading}
              required
            />
          </label>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 mb-6">
            <label className="block">
              <span className="flex items-center gap-2 text-xs font-medium text-white/60 mb-1.5">
                <Coins className="h-3.5 w-3.5 text-amber-signal" /> Currency
              </span>
              <select
                value={currency}
                onChange={(e) => setCurrency(e.target.value)}
                disabled={loading}
                className="w-full rounded-xl border border-white/[0.08] bg-white/[0.04] px-3 py-3 text-sm text-white outline-none focus:border-cyan-neon/40"
              >
                {CURRENCIES.map((c) => (
                  <option key={c.code} value={c.code} className="bg-[#050810]">{c.label}</option>
                ))}
              </select>
            </label>

            <label className="block">
              <span className="flex items-center gap-2 text-xs font-medium text-white/60 mb-1.5">
                <Globe2 className="h-3.5 w-3.5 text-green-signal" /> Region
              </span>
              <select
                value={region}
                onChange={(e) => setRegion(e.target.value)}
                disabled={loading}
                className="w-full rounded-xl border border-white/[0.08] bg-white/[0.04] px-3 py-3 text-sm text-white outline-none focus:border-cyan-neon/40"
              >
                {REGIONS.map((r) => (
                  <option key={r.code} value={r.code} className="bg-[#050810]">{r.label}</option>
                ))}
              </select>
            </label>
          </div>

          <button
            type="submit"
            disabled={loading}
            className="flex w-full items-center justify-center gap-2 rounded-xl bg-cyan-neon px-4 py-3 text-sm font-semibold text-[#050810] hover:shadow-glow-cyan transition-all duration-200 disabled:opacity-50"
          >
            {loading ? (
              <Loader2 className="h-4 w-4 animate-spin" />
            ) : (
              <>
                Continue to {role} portal <ArrowRight className="h-4 w-4" />
              </>
            )}
          </button>

          <p className="mt-4 text-center text-xs text-white/30">
            Need to sign out?{" "}
            {/* Belongs to the sign-out form below: forms cannot nest. */}
            <button type="submit" form="signout-form" className="inline-flex min-h-10 items-center text-white/60 hover:text-white">
              Start over
            </button>
          </p>
        </form>
        )}

        {/* The route clears httpOnly cookies, so it only accepts POST. */}
        <form id="signout-form" method="post" action="/api/auth/signout" />
      </motion.div>
    </div>
  );
}

export default function SetupPage() {
  return (
    <Suspense>
      <SetupPageInner />
    </Suspense>
  );
}
