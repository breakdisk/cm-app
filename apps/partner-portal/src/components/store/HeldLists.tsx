"use client";
/** What the store holds, one disclosure per state with its count. */

import { useTranslations } from "next-intl";
import { ChevronDown } from "lucide-react";
import type { StoreParcel } from "@/lib/api/store-parcels";
import type { Held } from "@/lib/store/held";
import { cn } from "@/lib/design-system/cn";
import type { HeldData } from "./held-data";
import { Button, Code, FOCUS } from "./ui";

const ORDER: (keyof Held)[] = ["onTheWay", "shelf", "assigned", "out", "failed", "toHub", "cases"];
/** The states hub-ops lets a store report from. */
const REPORTABLE: StoreParcel["status"][] = ["in_transit", "received", "with_rider", "failed", "return_pending"];

export function HeldLists({ data, onReport }: { data: HeldData; onReport?: (parcel: StoreParcel) => void }) {
  const t = useTranslations("store.lists");
  const riderOf = new Map(
    [...data.assignedJobs, ...data.outJobs].flatMap((j) => (j.rider_name ? [[j.awb, j.rider_name] as const] : [])),
  );

  return (
    <div className="space-y-2">
      {data.truncated && <p className="text-xs text-amber-signal">{t("truncated")}</p>}
      {ORDER.map((key) => (
        <details key={key} className="glass-sm group">
          <summary className={cn("flex min-h-[52px] cursor-pointer list-none items-center gap-3 rounded-xl px-4 [&::-webkit-details-marker]:hidden", FOCUS)}>
            <span className="min-w-0 flex-1 text-sm font-medium text-white">{t(`${key}.title`)}</span>
            <span className={cn("font-mono text-lg font-bold", data.held[key].length ? "text-green-signal" : "text-white/40")}>
              {data.held[key].length}
            </span>
            <ChevronDown className="h-4 w-4 flex-shrink-0 text-white/60 transition-transform group-open:rotate-180" aria-hidden="true" />
          </summary>
          <div className="border-t border-glass-border px-4 py-2">
            <p className="text-xs text-white/60">{t(`${key}.hint`)}</p>
            {data.held[key].length === 0 ? (
              <p className="py-2 text-sm text-white/60">{t("empty")}</p>
            ) : (
              <ul className="divide-y divide-glass-border">
                {data.held[key].map((parcel) => (
                  <li key={parcel.id} className="flex min-h-[52px] items-center gap-3 py-1">
                    <div className="min-w-0 flex-1">
                      <Code>{parcel.awb}</Code>
                      {(key === "assigned" || key === "out") && riderOf.has(parcel.awb) && (
                        <p className="text-xs text-white/60"><bdi>{riderOf.get(parcel.awb)}</bdi></p>
                      )}
                      {(key === "cases" || key === "onTheWay") && (
                        <p className="text-xs text-white/60">{t(`status.${parcel.status}`)}</p>
                      )}
                    </div>
                    {onReport && REPORTABLE.includes(parcel.status) && (
                      <Button onClick={() => onReport(parcel)} aria-label={t("reportFor", { awb: parcel.awb })}>
                        {t("report")}
                      </Button>
                    )}
                  </li>
                ))}
              </ul>
            )}
          </div>
        </details>
      ))}
    </div>
  );
}
