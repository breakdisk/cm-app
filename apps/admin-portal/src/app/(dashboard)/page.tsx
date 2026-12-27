"use client";
/** Sends each person to the first page they may open. */
import { useEffect } from "react";
import { useRouter } from "next/navigation";
import { usePermissions } from "@/hooks/usePermissions";
import { firstPage } from "@/lib/nav/menu";
import { NoAccess } from "@/components/no-access";

export default function AdminRootPage() {
  const router = useRouter();
  const { hasPermission, loading } = usePermissions();
  const target = loading ? undefined : firstPage(hasPermission);

  useEffect(() => {
    if (target) router.replace(target);
  }, [router, target]);

  return target === null ? <NoAccess /> : <p role="status" className="text-sm text-white/40">Loading…</p>;
}
