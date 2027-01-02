"use client";
/** /services: the partner chooses its services, adds proof and follows the answer. */
import { useCallback, useEffect, useState } from "react";
import { useTranslations } from "next-intl";
import { Button } from "@/components/store/ui";
import { ServicesView } from "@/components/services/ServicesView";
import { useCarrier } from "@/contexts/carrier-context";
import { markFailed, partnerServicesApi, perform, withService, type ServiceList, type ServiceView } from "@/lib/api/partner-services";

export default function ServicesPage() {
  const t = useTranslations("services");
  const { carrierId, loading, reload: reloadCarrier } = useCarrier();
  const [list, setList] = useState<ServiceList | null>(null);
  const [failed, setFailed] = useState(false);

  const reload = useCallback(async () => {
    if (!carrierId) return;
    setList(await partnerServicesApi.list(carrierId));
    // A list read after a change also ends an earlier "could not be loaded".
    setFailed(false);
  }, [carrierId]);

  // After a change too: a list that stays old is said, with a way to read it again.
  const refresh = useCallback(() => markFailed(reload, () => setFailed(true))(), [reload]);

  const load = useCallback(() => {
    setFailed(false);
    refresh().catch(() => {});
  }, [refresh]);

  useEffect(() => { load(); }, [load]);

  // The carrier is read again after a change of page; the list, once here, stays.
  if (!list) {
    if (loading || (carrierId && !failed)) {
      return <p role="status" className="text-sm text-white/60">{t("loading")}</p>;
    }
    return (
      <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-white">
        <span>{t(carrierId ? "loadFailed" : "noPartner")}</span>
        <Button onClick={carrierId ? load : () => void reloadCarrier()}>{t("retry")}</Button>
      </div>
    );
  }

  const id = carrierId!;
  // The server's answer is shown at once, also when the list cannot be read again.
  const apply = (view: ServiceView) => setList((all) => all && withService(all, view));
  return (
    <ServicesView
      list={list}
      today={new Date()}
      reloadFailed={failed}
      onRetry={load}
      onSave={(view, details, submit) =>
        perform(async () => apply(await partnerServicesApi.save(id, view.service, { version: view.version, details, submit })), refresh)}
      onSwitch={(view, to) => perform(async () => apply(await partnerServicesApi[to](id, view.service, view.version)), refresh)}
      onUpload={(input) => perform(() => partnerServicesApi.upload(input), refresh)}
    />
  );
}
