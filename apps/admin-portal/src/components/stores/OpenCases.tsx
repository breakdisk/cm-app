"use client";
import { useTranslations } from "next-intl";
import { createStoresApi, type HubParcel } from "@/lib/api/stores";
import { Empty, LoadFailure, Loading, Panel, StateTag, btn, useDates, useLoad } from "./ui";

/** The list has no hub filter, so pages are read and filtered here, up to this many. */
const MAX_PAGES = 10;

async function cases(status: "missing" | "damaged") {
  const api = createStoresApi();
  const rows: HubParcel[] = [];
  let pages = 1;
  for (let page = 1; page <= Math.min(pages, MAX_PAGES); page++) {
    const res = await api.parcels({ status, page, per_page: 100 });
    rows.push(...res.data);
    pages = res.total_pages;
  }
  return { rows, cut: pages > MAX_PAGES };
}

export function OpenCases({ hubId, refresh }: { hubId: string; refresh: number }) {
  const t = useTranslations("stores");
  const date = useDates();
  const { data, loading, failure, reload } = useLoad(async () => {
    const found = await Promise.all([cases("missing"), cases("damaged")]);
    return {
      rows: found.flatMap((f) => f.rows).filter((p) => p.hub_id === hubId),
      cut: found.some((f) => f.cut),
    };
  }, `${hubId}:${refresh}`);

  return (
    <Panel
      title={t("casesTitle")}
      action={<button type="button" className={btn.secondary} onClick={reload} disabled={loading}>{t("refresh")}</button>}
    >
      <p className="mb-2 text-xs text-white/40">{t("casesNote")}</p>
      {failure ? <LoadFailure failure={failure} onRetry={reload} /> : null}
      {loading && !data && <Loading />}
      {data && data.rows.length === 0 && <Empty>{t("noCases")}</Empty>}
      {data?.cut && <p role="status" className="text-sm text-amber-signal">{t("casesCut")}</p>}
      <ul className="divide-y divide-glass-border">
        {data?.rows.map((p) => (
          <li key={p.id} className="space-y-1 py-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <bdi className="min-w-0 break-all font-mono text-sm text-white">{p.awb}</bdi>
              <StateTag tone={p.status === "missing" ? "bad" : "warn"}>{t(`parcel.${p.status}`)}</StateTag>
            </div>
            <p className="break-words text-xs text-white/40">
              <bdi>{p.store_name || t("unknownStore")}</bdi> · <bdi>{date(p.updated_at)}</bdi>
            </p>
          </li>
        ))}
      </ul>
    </Panel>
  );
}
