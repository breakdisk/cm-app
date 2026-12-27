"use client";
/** CargoMarket's own area: companies and platform people. No company data here. */
import { useCallback, useEffect, useState, type ReactNode } from "react";
import Link from "next/link";
import { usePathname } from "next/navigation";
import { useTranslations } from "next-intl";
import { button } from "@/components/dialog";
import { PlatformNoAccess } from "@/components/platform/platform-no-access";
import { PlatformContext, useRefusalText } from "@/components/platform/session";
import { usePermissions } from "@/hooks/usePermissions";
import { platformApi, type Me } from "@/lib/api/platform";
import { signOut } from "@/lib/auth/sign-out";
import { cn } from "@/lib/design-system/cn";

export default function PlatformLayout({ children }: { children: ReactNode }) {
  const t = useTranslations("platform");
  const { user, loading, failed } = usePermissions();

  if (loading) return <p role="status" className="p-6 text-sm text-white/40">{t("loading")}</p>;
  if (!user?.platform) {
    return (
      <main className="relative z-10 p-4 md:p-8">
        <PlatformNoAccess
          unchecked={failed}
          action={failed ? undefined : <Link href="/" className={button.primary}>{t("goCompany")}</Link>}
        />
      </main>
    );
  }
  return <PlatformShell>{children}</PlatformShell>;
}

function PlatformShell({ children }: { children: ReactNode }) {
  const t = useTranslations("platform");
  const refusal = useRefusalText();
  const pathname = usePathname();
  const [me, setMe] = useState<Me | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [leaving, setLeaving] = useState(false);
  const [leaveFailed, setLeaveFailed] = useState(false);

  const load = useCallback(() => {
    setError(null);
    platformApi.me().then(setMe).catch((e) => setError(refusal(e)));
  }, [refusal]);

  useEffect(load, [load]);

  // Switching areas is signing out: a Google sign-in then asks which one.
  async function leave() {
    setLeaving(true);
    setLeaveFailed(false);
    if (await signOut()) return;
    setLeaving(false);
    setLeaveFailed(true);
  }

  const sections = [
    { href: "/platform", label: t("companiesNav"), active: !pathname.startsWith("/platform/people") },
    ...(me?.level === "owner"
      ? [{ href: "/platform/people", label: t("peopleNav"), active: pathname.startsWith("/platform/people") }]
      : []),
  ];

  return (
    <div className="relative z-10 min-h-screen">
      <header className="border-b border-glass-border bg-canvas/80 px-4 py-3 backdrop-blur md:px-8">
        <div className="mx-auto flex max-w-5xl flex-col gap-3 md:flex-row md:items-center md:justify-between">
          <div className="min-w-0">
            <p className="font-heading text-base font-bold text-white">{t("title")}</p>
            {me && <p className="break-words font-mono text-xs text-white/60">{me.email}</p>}
          </div>
          <div className="flex flex-wrap gap-2">
            <button type="button" className={button.plain} disabled={leaving} onClick={() => void leave()}>
              {t("switchCompany")}
            </button>
            <button type="button" className={button.plain} disabled={leaving} onClick={() => void leave()}>
              {t("signOut")}
            </button>
          </div>
        </div>
        <nav aria-label={t("nav")} className="mx-auto mt-2 flex max-w-5xl gap-2">
          {sections.map((s) => (
            <Link
              key={s.href}
              href={s.href}
              aria-current={s.active ? "page" : undefined}
              className={cn(
                "inline-flex min-h-11 items-center rounded-lg px-4 text-sm font-medium",
                "focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon",
                s.active ? "bg-purple-surface text-purple-plasma underline underline-offset-4" : "text-white/60 hover:text-white",
              )}
            >
              {s.label}
            </Link>
          ))}
        </nav>
        {leaveFailed && <p role="alert" className="mx-auto mt-2 max-w-5xl text-sm text-red-signal">{t("signOutFailed")}</p>}
      </header>

      <main className="mx-auto max-w-5xl p-4 md:p-8">
        {me ? (
          <PlatformContext.Provider value={{ me, reloadMe: load }}>{children}</PlatformContext.Provider>
        ) : error ? (
          <div className="space-y-3">
            <p role="alert" className="text-sm text-red-signal">{error}</p>
            <button type="button" className={button.primary} onClick={load}>{t("retry")}</button>
          </div>
        ) : (
          <p role="status" className="text-sm text-white/40">{t("loading")}</p>
        )}
      </main>
    </div>
  );
}
