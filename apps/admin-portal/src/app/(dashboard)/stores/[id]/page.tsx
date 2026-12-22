"use client";
import { useParams } from "next/navigation";
import { useTranslations } from "next-intl";
import { usePermissions } from "@/hooks/usePermissions";
import { StoreDetail } from "@/components/stores/StoreDetail";
import { Loading } from "@/components/stores/ui";
import { storeAccess } from "@/lib/stores/access";

export default function StorePage() {
  const t = useTranslations("stores");
  const { id } = useParams<{ id: string }>();
  const { hasPermission, loading } = usePermissions();
  if (loading) return <Loading />;
  const access = storeAccess(hasPermission);
  if (!access.manageStores) return <p className="text-sm text-white/50">{t("noAccess")}</p>;
  return <StoreDetail id={id} access={access} />;
}
