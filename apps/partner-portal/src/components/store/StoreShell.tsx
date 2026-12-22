"use client";

import { type ReactNode } from "react";
import Link from "next/link";
import { usePathname } from "next/navigation";
import { useTranslations } from "next-intl";
import { motion } from "framer-motion";
import { DollarSign, LogOut, PackageCheck, Settings, Users } from "lucide-react";
import { StoreProvider, useStore } from "@/contexts/store-context";
import { clearAuthCache } from "@/lib/auth/auth-fetch";
import { storeSections, type StoreSectionKey } from "@/lib/auth/session";
import { cn } from "@/lib/design-system/cn";
import { ScanProvider } from "./scan-context";
import { FOCUS } from "./ui";

const ICONS: Record<StoreSectionKey, React.ElementType> = {
  today: PackageCheck,
  riders: Users,
  earnings: DollarSign,
  settings: Settings,
};

const STATUS_STYLE: Record<string, string> = {
  active:     "border-green-signal/40 text-green-signal",
  suspended:  "border-red-signal/40 text-red-signal",
  offboarded: "border-red-signal/40 text-red-signal",
};

/** Ends the session: the cookies belong to the sign-in app on the same origin. */
async function signOut() {
  clearAuthCache();
  try {
    await fetch("/api/auth/signout", { method: "POST", redirect: "manual" });
  } finally {
    window.location.assign("/login?role=partner");
  }
}

function Frame({ permissions, children }: { permissions: string[]; children: ReactNode }) {
  const t = useTranslations("store");
  const pathname = usePathname();
  const { store, loading, failed, reload } = useStore();
  const sections = storeSections(permissions);
  const current = sections.find((s) => s.href === pathname)?.key ?? "today";
  const known = store && ["applied", "active", "paused", "suspended", "offboarded"].includes(store.status);

  return (
    <div className="relative z-10 flex min-h-screen flex-col bg-canvas md:flex-row">
      <a
        href="#store-main"
        className={cn("sr-only focus:not-sr-only focus:absolute focus:start-3 focus:top-3 focus:z-50 focus:rounded-lg focus:bg-canvas-100 focus:px-3 focus:py-2 focus:text-sm", FOCUS)}
      >
        {t("skip")}
      </a>

      {/* Bottom bar on a phone, side column from tablet up. */}
      <nav
        aria-label={t("navLabel")}
        className="fixed inset-x-0 bottom-0 z-40 border-t border-glass-border bg-canvas/95 pb-[env(safe-area-inset-bottom)] backdrop-blur-xl md:sticky md:top-0 md:h-screen md:w-56 md:flex-shrink-0 md:border-e md:border-t-0"
      >
        <ul className="flex md:flex-col md:gap-1 md:p-3">
          {sections.map(({ key, href }) => {
            const Icon = ICONS[key];
            const active = key === current;
            return (
              <li key={key} className="min-w-0 flex-1 md:flex-none">
                <Link
                  href={href}
                  aria-current={active ? "page" : undefined}
                  className={cn(
                    "flex min-h-[56px] flex-col items-center justify-center gap-1 rounded-lg px-1 text-xs font-medium transition-colors md:min-h-[44px] md:flex-row md:justify-start md:gap-3 md:px-3 md:text-sm",
                    FOCUS,
                    active ? "bg-green-surface text-green-signal" : "text-white/60 hover:bg-glass-200 hover:text-white",
                  )}
                >
                  <Icon className="h-5 w-5 flex-shrink-0 md:h-4 md:w-4" aria-hidden="true" />
                  <span className="max-w-full truncate">{t(`nav.${key}`)}</span>
                </Link>
              </li>
            );
          })}
        </ul>
      </nav>

      <div className="flex min-w-0 flex-1 flex-col">
        <header className="flex min-h-[64px] items-center justify-between gap-3 border-b border-glass-border px-4 py-2 md:px-6">
          <div className="min-w-0">
            <p dir="auto" className="truncate text-start font-heading text-sm font-bold text-white">
              <bdi>{loading ? t("loading") : store?.name ?? t("fallbackName")}</bdi>
            </p>
            {known && (
              <span className={cn("mt-1 inline-block rounded-full border px-2 py-0.5 text-xs", STATUS_STYLE[store.status] ?? "border-amber-signal/40 text-amber-signal")}>
                {t(`status.${store.status}`)}
              </span>
            )}
          </div>
          <button
            type="button"
            onClick={signOut}
            className={cn("flex min-h-[44px] flex-shrink-0 items-center gap-2 rounded-lg px-3 text-xs text-white/60 hover:bg-red-surface hover:text-red-signal", FOCUS)}
          >
            <LogOut className="h-4 w-4 rtl:rotate-180" aria-hidden="true" />
            {t("signOut")}
          </button>
        </header>

        <main id="store-main" tabIndex={-1} className="flex-1 p-4 pb-[calc(6rem+env(safe-area-inset-bottom))] md:p-6">
          {failed && (
            <div role="alert" className="mb-4 flex flex-wrap items-center gap-3 rounded-xl border border-red-signal/30 bg-red-surface px-4 py-3 text-sm text-white/80">
              <span className="min-w-0 flex-1">{t("loadFailed")}</span>
              <button type="button" onClick={reload} className={cn("min-h-[44px] rounded-lg border border-glass-border px-3 text-white", FOCUS)}>
                {t("retry")}
              </button>
            </div>
          )}
          {(store?.status === "suspended" || store?.status === "offboarded") && (
            <div role="status" className="mb-4 rounded-xl border border-red-signal/30 bg-red-surface px-4 py-3 text-sm text-white/80">
              {t(`notice.${store.status}`)}
              {store.status_reason && <span className="mt-1 block text-white/60">{t("reason", { reason: store.status_reason })}</span>}
            </div>
          )}
          <motion.div
            key={pathname}
            initial={{ opacity: 0, y: 8 }}
            animate={{ opacity: 1, y: 0 }}
            transition={{ duration: 0.3, ease: [0.16, 1, 0.3, 1] }}
          >
            {children}
          </motion.div>
        </main>
      </div>
    </div>
  );
}

export function StoreShell({ permissions, children }: { permissions: string[]; children: ReactNode }) {
  return (
    <StoreProvider permissions={permissions}>
      <ScanProvider>
        <Frame permissions={permissions}>{children}</Frame>
      </ScanProvider>
    </StoreProvider>
  );
}
