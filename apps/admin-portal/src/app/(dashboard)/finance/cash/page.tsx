"use client";
/** Finance and admins only (`payments:reconcile`); the server enforces the same. */
import { useTranslations } from "next-intl";
import { DriverCashScreen } from "@/components/finance/driver-cash";
import { usePermissions } from "@/hooks/usePermissions";

export default function CashPage() {
  const { hasPermission, loading } = usePermissions();
  const t = useTranslations("cash");
  if (loading) return <p role="status" className="text-sm text-white/40">{t("loading")}</p>;
  if (!hasPermission("payments:reconcile")) return <p className="text-sm text-white/60">{t("noAccess")}</p>;
  return <DriverCashScreen />;
}
