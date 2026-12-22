"use client";
/** Scan parcels in, hand them over, and see what the store holds by state. */

import { useState, type KeyboardEvent } from "react";
import { useTranslations } from "next-intl";
import { useStore } from "@/contexts/store-context";
import type { StoreParcel } from "@/lib/api/store-parcels";
import { storeCan, todayTabs, type TodayTab } from "@/lib/store/permissions";
import { cn } from "@/lib/design-system/cn";
import { HandOver } from "./HandOver";
import { loadHeld } from "./held-data";
import { HeldLists } from "./HeldLists";
import { ReportDialog } from "./ReportDialog";
import { useScans } from "./scan-context";
import { ScanField } from "./ScanField";
import { ScanLog } from "./ScanLog";
import { FOCUS, LoadFailed, Loading, PageTitle } from "./ui";
import { useLoad, useReloadOnReturn, useSettled } from "./use-load";

export function TodayScreen() {
  const t = useTranslations("store.today");
  const { permissions } = useStore();
  const can = storeCan(permissions);
  const tabs = todayTabs(permissions);
  const [tab, setTab] = useState<TodayTab>("receive");
  const [reporting, setReporting] = useState<StoreParcel | null>(null);
  const { entries, answered, submit, retry } = useScans();
  // Reloads after an answer, since a refusal also means something may have
  // changed. A run of scans reloads once: every request counts to the tenant's limit.
  const { data, loading, failed, reload } = useLoad(loadHeld, useSettled(answered, 1500));
  useReloadOnReturn(reload);

  function onTabKey(e: KeyboardEvent) {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
    e.preventDefault();
    const next = tab === "receive" ? "handover" : "receive";
    setTab(next);
    document.getElementById(`tab-${next}`)?.focus();
  }

  const lists = failed ? (
    <LoadFailed onRetry={reload} />
  ) : data ? (
    <HeldLists data={data} onReport={can.receive ? setReporting : undefined} />
  ) : (
    loading && <Loading />
  );

  return (
    <div className="mx-auto max-w-5xl space-y-4">
      <PageTitle onRefresh={reload}>{t("title")}</PageTitle>

      {tabs.length > 1 && (
        <div role="tablist" aria-label={t("title")} className="grid grid-cols-2 gap-2 md:max-w-sm">
          {tabs.map((key) => (
            <button
              key={key}
              id={`tab-${key}`}
              type="button"
              role="tab"
              aria-selected={tab === key}
              aria-controls="today-panel"
              tabIndex={tab === key ? 0 : -1}
              onClick={() => setTab(key)}
              onKeyDown={onTabKey}
              className={cn(
                "min-h-[44px] rounded-lg border text-sm font-medium",
                FOCUS,
                tab === key ? "border-green-signal bg-green-surface text-green-signal underline underline-offset-4" : "border-glass-border-bright text-white/70",
              )}
            >
              {t(`tabs.${key}`)}
            </button>
          ))}
        </div>
      )}

      <div id="today-panel" role={tabs.length > 1 ? "tabpanel" : undefined} aria-labelledby={tabs.length > 1 ? `tab-${tab}` : undefined}>
        {tab === "handover" ? (
          failed ? <LoadFailed onRetry={reload} /> : data ? <HandOver data={data} /> : <Loading />
        ) : (
          <div className="grid gap-4 lg:grid-cols-2 lg:items-start">
            <div className="min-w-0 space-y-4">
              {can.receive && <ScanField label={t("scanIn")} onScan={(awb) => void submit({ action: "receive", awb })} />}
              <ScanLog entries={entries.filter((e) => e.action !== "release")} onRetry={(ref) => void retry(ref)} />
            </div>
            <div className="min-w-0">{lists}</div>
          </div>
        )}
      </div>

      {reporting && (
        <ReportDialog
          parcel={reporting}
          onClose={() => setReporting(null)}
          onReport={(kind, note) => {
            void submit({ action: "report", awb: reporting.awb, parcelId: reporting.id, kind, note });
            setReporting(null);
            setTab("receive");
          }}
        />
      )}
    </div>
  );
}
