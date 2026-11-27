"use client";

import { useBranding } from "@/lib/branding";

/** Brand-aware top nav for the customer tracking portal. */
export function BrandedNav() {
  const { branding } = useBranding();
  return (
    <nav className="relative z-10 flex items-center justify-between px-6 py-4 border-b border-white/5">
      <div className="flex items-center gap-2">
        {branding.logo_url ? (
          <>
            {/* eslint-disable-next-line @next/next/no-img-element */}
            <img
              src={branding.logo_url}
              alt={branding.display_name}
              className="h-7 w-7 rounded-lg object-contain"
            />
            <span className="font-heading text-sm font-bold text-white">{branding.display_name}</span>
          </>
        ) : (
          // eslint-disable-next-line @next/next/no-img-element
          <img src="/cargomarket-logo.png" alt="CargoMarket" className="h-8 w-auto rounded-md" />
        )}
      </div>
      <span className="text-2xs font-mono text-white/30">Track · Reschedule · Feedback</span>
    </nav>
  );
}

/** Brand-aware footer. */
export function BrandedFooter() {
  const { branding } = useBranding();
  return (
    <footer className="relative z-10 border-t border-white/5 py-8 text-center">
      <p className="text-2xs font-mono text-white/20">
        Powered by {branding.display_name} · {new Date().getFullYear()}
      </p>
    </footer>
  );
}
