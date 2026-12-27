"use client";
/** Keeps a platform session out of the company dashboard, and out of everything it starts. */
import { useEffect, type ReactNode } from "react";
import { useRouter } from "next/navigation";
import { button } from "@/components/dialog";
import { NoAccess } from "@/components/no-access";
import { usePermissions } from "@/hooks/usePermissions";
import { signOut } from "@/lib/auth/sign-out";

export function CompanyArea({ children }: { children: ReactNode }) {
  const { user, loading, failed } = usePermissions();
  const router = useRouter();
  const platform = !!user?.platform;

  useEffect(() => {
    if (platform) router.replace("/platform");
  }, [platform, router]);

  if (loading || platform) return <p role="status" className="p-6 text-sm text-white/40">Loading…</p>;
  // It may be a platform session, so nothing of the dashboard starts. A reload asks again.
  if (failed) {
    return (
      <main className="relative z-10 p-4 md:p-8">
        <NoAccess
          unchecked
          action={
            <>
              <button type="button" className={button.primary} onClick={() => window.location.reload()}>Try again</button>
              <button type="button" className={button.plain} onClick={() => void signOut()}>Sign out</button>
            </>
          }
        />
      </main>
    );
  }
  return <>{children}</>;
}
