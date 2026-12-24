"use client";
/** Counter staff: choose the rider, then scan each of their parcels out. */

import { useState } from "react";
import { useTranslations } from "next-intl";
import { Check } from "lucide-react";
import { ridersHolding, type HoldingRider } from "@/lib/store/held";
import { isolate } from "@/lib/store/isolate";
import type { ScanEntry } from "@/lib/store/scan-session";
import { cn } from "@/lib/design-system/cn";
import type { HeldData } from "./held-data";
import { useScans } from "./scan-context";
import { ScanField } from "./ScanField";
import { ScanLog } from "./ScanLog";
import { Code, Empty, FOCUS, Panel } from "./ui";

export function HandOver({ data }: { data: HeldData }) {
  const t = useTranslations("store.handover");
  const { entries, submit, retry } = useScans();
  const [chosen, setChosen] = useState<Omit<HoldingRider, "count"> | null>(null);

  // Scanned-out parcels leave `assigned` at once; the job catches up later.
  const onShelf = new Set(data.held.assigned.map((p) => p.awb));
  const waiting = data.assignedJobs.filter((j) => onShelf.has(j.awb));
  const riders = ridersHolding(waiting);
  const theirs = waiting.filter((j) => j.rider_user_id === chosen?.userId);
  const nameOf = (rider: { name?: string }, index: number) => rider.name ?? t("unnamed", { number: index + 1 });

  /** A parcel of another rider is refused by naming that rider, when known. */
  function explain(entry: ScanEntry) {
    if (entry.refusal !== "not_assigned_to_rider") return undefined;
    const other = [...data.assignedJobs, ...data.outJobs].find(
      (j) => j.awb === entry.awb && j.rider_user_id !== entry.riderUserId,
    );
    return other?.rider_name ? t("otherRider", { name: isolate(other.rider_name) }) : undefined;
  }

  return (
    <div className="space-y-4">
      <Panel title={t("chooseRider")}>
        {riders.length === 0 ? (
          <Empty>{t("noRiders")}</Empty>
        ) : (
          <ul className="grid gap-2 sm:grid-cols-2">
            {riders.map((rider, index) => {
              const selected = rider.userId === chosen?.userId;
              return (
                <li key={rider.userId}>
                  <button
                    type="button"
                    aria-pressed={selected}
                    onClick={() => setChosen({ userId: rider.userId, name: nameOf(rider, index) })}
                    className={cn(
                      "flex min-h-[52px] w-full items-center gap-3 rounded-lg border px-3 text-start text-sm",
                      FOCUS,
                      selected ? "border-green-signal bg-green-surface text-white" : "border-glass-border-bright text-white/80",
                    )}
                  >
                    <Check className={cn("h-4 w-4 flex-shrink-0", !selected && "invisible")} aria-hidden="true" />
                    <span className="min-w-0 flex-1 font-medium"><bdi>{nameOf(rider, index)}</bdi></span>
                    <span className="text-xs text-white/60">{t("parcels", { count: rider.count })}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        )}
      </Panel>

      {chosen && (
        <>
          <ScanField
            key={chosen.userId}
            label={t("scanLabel", { name: isolate(chosen.name ?? t("thisRider")) })}
            onScan={(awb) => void submit({ action: "release", awb, riderUserId: chosen.userId, riderName: chosen.name })}
          />
          <ScanLog entries={entries.filter((e) => e.action === "release")} onRetry={(ref) => void retry(ref)} explain={explain} />
          <Panel title={t("toScan", { count: theirs.length })}>
            {theirs.length === 0 ? (
              <Empty>{t("noneLeft")}</Empty>
            ) : (
              <ul className="divide-y divide-glass-border">
                {theirs.map((job) => (
                  <li key={job.job_id} className="py-2"><Code>{job.awb}</Code></li>
                ))}
              </ul>
            )}
          </Panel>
        </>
      )}
    </div>
  );
}
