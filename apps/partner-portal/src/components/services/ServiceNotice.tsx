"use client";
/** A line on a page whose service brings no new work while checks are on. */
import { useEffect, useState } from "react";
import Link from "next/link";
import { useTranslations } from "next-intl";
import { FOCUS } from "@/components/store/ui";
import { partnerServicesApi, type ServiceList, type ServiceName } from "@/lib/api/partner-services";

export function ServiceNoticeView({ list, service }: { list: ServiceList; service: ServiceName }) {
  const t = useTranslations("services");
  const view = list.services.find((s) => s.service === service);
  if (!list.enforced || !view?.closed_because) return null;
  return (
    <div role="note" className="flex flex-wrap items-center gap-x-3 rounded-lg border border-amber-signal/40 bg-amber-surface p-3 text-sm text-white">
      <p className="min-w-0 flex-1 basis-64">
        <strong className="font-semibold">{t("notice.title", { service: t(`name.${service}`) })}</strong>{" "}
        {t("notice.body")}
      </p>
      <Link href="/services" className={`flex min-h-[44px] items-center text-amber-signal underline underline-offset-4 ${FOCUS}`}>
        {t("notice.link")}
      </Link>
    </div>
  );
}

export function ServiceNotice({ carrierId, service }: { carrierId: string | null; service: ServiceName }) {
  const [loaded, setLoaded] = useState<{ id: string; list: ServiceList } | null>(null);

  useEffect(() => {
    if (!carrierId) return;
    let current = true;
    // The notice is extra: without an answer the page stays as it is.
    partnerServicesApi.list(carrierId)
      .then((list) => { if (current) setLoaded({ id: carrierId, list }); })
      .catch(() => {});
    return () => { current = false; };
  }, [carrierId]);

  if (!loaded || loaded.id !== carrierId) return null;
  return <ServiceNoticeView list={loaded.list} service={service} />;
}
