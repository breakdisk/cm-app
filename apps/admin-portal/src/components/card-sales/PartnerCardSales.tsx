"use client";
/** Finance: one partner's card sales. Nothing is paid out from here. */
import { useCallback, useEffect, useState } from "react";
import { useTranslations } from "next-intl";
import { createCarriersApi } from "@/lib/api/carriers";
import { cardSalesApi } from "@/lib/api/card-sales";
import { CardSales } from "./CardSales";

export function PartnerCardSales() {
  const t = useTranslations("cardSales");
  const [partners, setPartners] = useState<{ id: string; name: string }[]>([]);
  const [chosen, setChosen] = useState("");

  useEffect(() => {
    createCarriersApi()
      .listCarriers()
      .then((body) => {
        const list = (body.carriers ?? body.data ?? []).map((c) => ({ id: c.id, name: c.name }));
        setPartners(list);
        setChosen(list[0]?.id ?? "");
      })
      // The invoices above report a server that cannot be reached.
      .catch(() => {});
  }, []);

  const load = useCallback((page: number) => cardSalesApi.forCarrier(chosen, page), [chosen]);

  if (!chosen) return null;

  return (
    <CardSales load={load}>
      <p className="text-sm text-white/60">{t("payoutsNote")}</p>
      <label className="block max-w-xs text-xs text-white/60">
        {t("partner")}
        <select
          value={chosen}
          onChange={(e) => setChosen(e.target.value)}
          className="mt-1 min-h-11 w-full rounded-lg border border-glass-border bg-[#0d1422] px-3 text-sm text-white focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-300"
        >
          {partners.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
        </select>
      </label>
    </CardSales>
  );
}
