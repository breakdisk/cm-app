"use client";
/** /services: the partner chooses its services, adds proof and follows the answer. */
import { useCallback, useEffect, useState } from "react";
import { useTranslations } from "next-intl";
import { Button } from "@/components/store/ui";
import { ServicesView } from "@/components/services/ServicesView";
import { useCarrier } from "@/contexts/carrier-context";
import { partnerServicesApi, perform, type ServiceList } from "@/lib/api/partner-services";

export default function ServicesPage() {
  const t = useTranslations("services");
  const { carrierId, loading, reload: reloadCarrier } = useCarrier();
  const [list, setList] = useState<ServiceList | null>(null);
  const [failed, setFailed] = useState(false);

  const reload = useCallback(async () => {
    if (carrierId) setList(await partnerServicesApi.list(carrierId));
  }, [carrierId]);

  const load = useCallback(() => {
    setFailed(false);
    reload().catch(() => setFailed(true));
  }, [reload]);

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
  return (
    <ServicesView
      list={list}
      today={new Date()}
      onRetry={load}
      onSave={(view, details, submit) =>
        perform(() => partnerServicesApi.save(id, view.service, { version: view.version, details, submit }), reload)}
      onSwitch={(view, to) => perform(() => partnerServicesApi[to](id, view.service, view.version), reload)}
      onUpload={(input) => perform(() => partnerServicesApi.upload(input), reload)}
    />
  );
}
