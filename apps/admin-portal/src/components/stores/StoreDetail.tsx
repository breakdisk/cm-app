"use client";
import Link from "next/link";
import { useTranslations } from "next-intl";
import { createStoresApi } from "@/lib/api/stores";
import { createIdentityApi, type TenantUser } from "@/lib/api/identity";
import type { storeAccess } from "@/lib/stores/access";
import { Checklist } from "./Checklist";
import { HubDropFeePanel } from "./HubDropFeePanel";
import { MembersPanel } from "./MembersPanel";
import { ProfilePanel } from "./ProfilePanel";
import { RatesPanel } from "./RatesPanel";
import { StatusPanel } from "./StatusPanel";
import { LoadFailure, Loading, STORE_TONE, StateTag, useLoad } from "./ui";

export function StoreDetail({ id, access }: { id: string; access: ReturnType<typeof storeAccess> }) {
  const t = useTranslations("stores");
  const store = useLoad(() => createStoresApi().get(id), id);
  const members = useLoad(() => createStoresApi().members(id), id);
  const rates = useLoad(() => createStoresApi().rates(id), id);
  const dropFee = useLoad(
    async () => (access.hubDropFee ? createStoresApi().hubDropFee() : undefined),
    String(access.hubDropFee),
  );
  // Names only; without them members show by their user id.
  const users = useLoad<TenantUser[] | undefined>(
    async () => (access.listUsers ? (await createIdentityApi().listUsers()).data : undefined),
    String(access.listUsers),
  );

  const back = (
    <Link href="/stores" className="text-xs text-white/50 underline hover:text-white">{t("backToStores")}</Link>
  );
  if (!store.data) {
    return (
      <div className="space-y-3">
        {back}
        {store.failure ? <LoadFailure failure={store.failure} onRetry={store.reload} /> : <Loading />}
      </div>
    );
  }

  const s = store.data;
  const refresh = () => {
    void store.reload();
    void rates.reload();
  };

  return (
    <div className="mx-auto max-w-4xl space-y-4">
      {back}
      <div className="flex flex-wrap items-center gap-3">
        <h1 className="min-w-0 break-words font-heading text-2xl font-bold text-white">{s.name}</h1>
        <StateTag tone={STORE_TONE[s.status]}>{t(`status.${s.status}`)}</StateTag>
      </div>
      {s.status_reason && <p className="break-words text-sm text-white/50">{t("statusReason", { reason: s.status_reason })}</p>}

      {s.status !== "active" && members.data && (
        <Checklist store={s} members={members.data} accounts={users.data} rates={rates.data ?? []} hubDropFeeMissing={dropFee.data === null} />
      )}
      <StatusPanel store={s} onChanged={refresh} />
      <ProfilePanel store={s} onChanged={refresh} />
      <RatesPanel store={s} rates={rates} onAdded={refresh} />
      {access.hubDropFee && <HubDropFeePanel fee={dropFee} onAdded={() => void dropFee.reload()} />}
      <MembersPanel
        store={s}
        members={members}
        users={users.data}
        access={access}
        onLinked={() => { void members.reload(); void users.reload(); }}
      />
    </div>
  );
}
