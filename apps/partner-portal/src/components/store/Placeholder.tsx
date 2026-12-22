"use client";

import { useTranslations } from "next-intl";
import { GlassCard } from "@/components/ui/glass-card";
import type { StoreSectionKey } from "@/lib/auth/session";

/** A store screen that exists but does nothing yet, and says so. */
export function Placeholder({ section }: { section: StoreSectionKey }) {
  const t = useTranslations("store");
  return (
    <GlassCard className="max-w-2xl">
      <h1 className="font-heading text-lg font-semibold text-white">{t(`nav.${section}`)}</h1>
      <p className="mt-2 text-sm text-white/60">{t(`placeholder.${section}`)}</p>
    </GlassCard>
  );
}
