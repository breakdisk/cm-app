"use client";
import { useTranslations } from "next-intl";
import { usePermissions } from "@/hooks/usePermissions";
import { StoreList } from "@/components/stores/StoreList";
import { Loading } from "@/components/stores/ui";
import { storeAccess } from "@/lib/stores/access";

export default function StoresPage() {
  const t = useTranslations("stores");
  const { hasPermission, loading } = usePermissions();
  if (loading) return <Loading />;
  if (!storeAccess(hasPermission).manageStores) return <p className="text-sm text-white/50">{t("noAccess")}</p>;
  return <StoreList />;
}
