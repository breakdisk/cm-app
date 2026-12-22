"use client";
/** Manager: choose a rider, give them up to 24 shelf parcels, or take one back. */

import { useRef, useState } from "react";
import { useTranslations } from "next-intl";
import { Bike, Check, Clock } from "lucide-react";
import { useStore } from "@/contexts/store-context";
import { storeDeliveryApi, type StoreJob, type StoreRider } from "@/lib/api/store-delivery";
import { storeParcelsApi, type StoreParcel } from "@/lib/api/store-parcels";
import { batchOutcome, MAX_BATCH, toggleSelected, type BatchLine } from "@/lib/store/batch";
import { fetchAll, PER_PAGE, riderState } from "@/lib/store/held";
import { isolate } from "@/lib/store/isolate";
import { storeCan } from "@/lib/store/permissions";
import { describeFailure } from "@/lib/store/refusals";
import { singleFlight } from "@/lib/store/single-flight";
import { cn } from "@/lib/design-system/cn";
import { Button, Code, Empty, FOCUS, LoadFailed, Loading, PageTitle, Panel } from "./ui";
import { useLoad, useReloadOnReturn } from "./use-load";

async function load() {
  const jobs = (status: StoreJob["status"]) => fetchAll<StoreJob>((p) => storeDeliveryApi.jobs(status, p, PER_PAGE));
  const parcels = (status: StoreParcel["status"]) =>
    fetchAll<StoreParcel>((p) => storeParcelsApi.list(status, p, PER_PAGE));
  const [riders, shelf, assigned, out, missing, damaged, withRider] = await Promise.all([
    storeDeliveryApi.riders(),
    jobs("at_store"),
    jobs("assigned"),
    jobs("out_for_delivery"),
    parcels("missing"),
    parcels("damaged"),
    parcels("with_rider"),
  ]);
  // Dispatch refuses a reported parcel, and hears of a scan-out a moment late.
  const reported = new Set([...missing.data, ...damaged.data].map((p) => p.awb));
  const scannedOut = new Set(withRider.data.map((p) => p.awb));
  return {
    riders: riders.filter((r) => r.is_active),
    shelf: shelf.data.filter((j) => !reported.has(j.awb)),
    shelfTruncated: shelf.total > shelf.data.length,
    assigned: assigned.data.filter((j) => !scannedOut.has(j.awb)),
    open: [...assigned.data, ...out.data],
  };
}

interface Report {
  tone: "ok" | "bad";
  text: string;
  lines: (BatchLine & { awb: string })[];
}

const STATE_ICON = { free: Check, busy: Bike, onRoute: Clock } as const;

const fullName = (r: StoreRider) => `${r.first_name} ${r.last_name}`.trim();

export function RidersScreen() {
  const t = useTranslations("store.riders");
  const tr = useTranslations("store.refusal");
  const { permissions, store } = useStore();
  const can = storeCan(permissions);
  const { data, loading, failed, reload } = useLoad(load, 0);
  useReloadOnReturn(reload);

  const [riderId, setRiderId] = useState<string | null>(null);
  const [selected, setSelected] = useState<string[]>([]);
  const [sending, setSending] = useState<string | null>(null);
  const [report, setReport] = useState<Report | null>(null);
  const once = useRef(singleFlight()).current;

  const rider = data?.riders.find((r) => r.user_id === riderId && riderState(r, data.open) !== "busy");
  // Only what is still on the shelf counts as chosen.
  const chosen = data ? selected.filter((id) => data.shelf.some((j) => j.job_id === id)) : [];
  const blocked = !!store && store.status !== "active" && store.status !== "paused";

  const reasonFor = (failure: unknown) => {
    const { outcome, key } = describeFailure(failure);
    if (outcome === "unconfirmed") return t("noAnswer");
    return key === "unknown" ? t("notDone") : tr(key);
  };

  function assign() {
    if (!rider || chosen.length === 0) return;
    const sent = data!.shelf.filter((j) => chosen.includes(j.job_id));
    const lines = (result: BatchLine[]) =>
      result.map((l) => ({ ...l, awb: sent.find((j) => j.job_id === l.jobId)?.awb ?? l.jobId }));

    void once("assign", async () => {
      setSending("assign");
      setReport(null);
      try {
        const done = await storeDeliveryApi.createBatch(rider.user_id, chosen);
        setSelected([]);
        setRiderId(null);
        setReport({
          tone: "ok",
          text: t("assigned", { count: done.job_ids.length, name: isolate(fullName(rider)) }),
          lines: lines(done.job_ids.map((jobId) => ({ jobId, result: "assigned" as const }))),
        });
        await reload();
      } catch (failure) {
        const fresh = await reload();
        const answered = describeFailure(failure).outcome === "refused";
        setReport({
          tone: "bad",
          text: reasonFor(failure),
          // Without an answer nothing is known per parcel.
          lines: answered && fresh ? lines(batchOutcome(chosen, failure, fresh.shelf.map((j) => j.job_id))) : [],
        });
      } finally {
        setSending(null);
      }
    });
  }

  function takeBack(job: StoreJob) {
    void once(job.job_id, async () => {
      setSending(job.job_id);
      setReport(null);
      try {
        await storeDeliveryApi.unassign(job.job_id);
        setReport({ tone: "ok", text: t("takenBack", { awb: job.awb }), lines: [] });
      } catch (failure) {
        setReport({ tone: "bad", text: reasonFor(failure), lines: [] });
      }
      await reload();
      setSending(null);
    });
  }

  const reportBox = report && (
    <div className={cn("rounded-lg border p-3 text-sm", report.tone === "ok" ? "border-green-signal/40 text-green-signal" : "border-red-signal/40 text-red-signal")}>
      <p className="font-medium">{report.text}</p>
      {report.lines.length > 0 && (
        <ul className="mt-2 space-y-1">
          {report.lines.map((l) => (
            <li key={l.jobId} className="flex flex-wrap items-baseline gap-x-2 text-white/80">
              <Code>{l.awb}</Code>
              <span>{t(`line.${l.result}`)}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );

  return (
    <div className="mx-auto max-w-5xl space-y-4">
      <PageTitle onRefresh={reload}>{t("title")}</PageTitle>
      <div role="status">{report?.tone === "ok" && reportBox}</div>
      <div role="alert">{report?.tone === "bad" && reportBox}</div>
      {blocked && <p className="rounded-lg border border-amber-signal/40 p-3 text-sm text-amber-signal">{t("blocked")}</p>}
      {failed && <LoadFailed onRetry={reload} />}
      {!data && loading && <Loading />}

      {data && (
        <div className="grid gap-4 lg:grid-cols-2 lg:items-start">
          <Panel title={t("chooseRider")}>
            {data.riders.length === 0 ? (
              <Empty>{t("noRiders")}</Empty>
            ) : (
              <ul className="space-y-2">
                {data.riders.map((r) => {
                  const state = riderState(r, data.open);
                  const Icon = STATE_ICON[state];
                  const picked = r.user_id === rider?.user_id;
                  return (
                    <li key={r.user_id}>
                      <button
                        type="button"
                        aria-pressed={picked}
                        disabled={!can.assign || state === "busy"}
                        onClick={() => setRiderId(r.user_id)}
                        className={cn(
                          "flex min-h-[52px] w-full items-center gap-3 rounded-lg border px-3 text-start text-sm disabled:cursor-not-allowed disabled:opacity-50",
                          FOCUS,
                          picked ? "border-green-signal bg-green-surface text-white" : "border-glass-border-bright text-white/80",
                        )}
                      >
                        <span className="min-w-0 flex-1 font-medium"><bdi>{fullName(r)}</bdi></span>
                        <span className={cn("flex items-center gap-1 text-xs", state === "free" ? "text-green-signal" : "text-amber-signal")}>
                          <Icon className="h-4 w-4" aria-hidden="true" />
                          {t(`state.${state}`)}
                        </span>
                      </button>
                    </li>
                  );
                })}
              </ul>
            )}
          </Panel>

          <Panel title={t("shelf")}>
            {data.shelfTruncated && <p className="mb-2 text-xs text-amber-signal">{t("shelfTruncated")}</p>}
            {data.shelf.length === 0 ? (
              <Empty>{t("shelfEmpty")}</Empty>
            ) : (
              <ul className="divide-y divide-glass-border">
                {data.shelf.map((job) => {
                  const checked = chosen.includes(job.job_id);
                  return (
                    <li key={job.job_id}>
                      <label className="flex min-h-[52px] cursor-pointer items-center gap-3 py-1">
                        <input
                          type="checkbox"
                          checked={checked}
                          disabled={!can.assign || (!checked && chosen.length >= MAX_BATCH)}
                          onChange={() => setSelected(toggleSelected(chosen, job.job_id))}
                          className={cn("h-6 w-6 flex-shrink-0 scroll-mb-48 accent-green-signal", FOCUS)}
                        />
                        <span className="min-w-0 flex-1">
                          <Code>{job.awb}</Code>
                          {(job.recipient_name || job.recipient_address) && (
                            <span className="block text-xs text-white/60">
                              <bdi>{[job.recipient_name, job.recipient_address].filter(Boolean).join(" · ")}</bdi>
                            </span>
                          )}
                          {job.attempt_no > 0 && (
                            <span className="block text-xs text-amber-signal">
                              {t("attempts", { done: job.attempt_no, max: job.max_attempts })}
                            </span>
                          )}
                        </span>
                      </label>
                    </li>
                  );
                })}
              </ul>
            )}
          </Panel>
        </div>
      )}

      {data && can.assign && data.shelf.length > 0 && (
        // Stays above the phone's bottom bar while the list scrolls.
        <div className="sticky bottom-[calc(57px+env(safe-area-inset-bottom))] z-30 rounded-xl border border-glass-border-bright bg-canvas-100 p-3 md:bottom-3">
          <p className="mb-2 text-xs text-white/60" aria-live="polite">
            {t("selected", { count: chosen.length, max: MAX_BATCH })}
          </p>
          <Button tone="primary" className="w-full" disabled={blocked || !rider || chosen.length === 0 || sending !== null} onClick={assign}>
            {sending === "assign" ? t("assigning") : rider ? t("assignTo", { name: isolate(fullName(rider)) }) : t("pickRider")}
          </Button>
        </div>
      )}

      {data && (
        <Panel title={t("notScannedOut")}>
          {data.assigned.length === 0 ? (
            <Empty>{t("noneAssigned")}</Empty>
          ) : (
            <ul className="divide-y divide-glass-border">
              {data.assigned.map((job) => (
                <li key={job.job_id} className="flex min-h-[56px] items-center gap-3 py-2">
                  <div className="min-w-0 flex-1">
                    <Code>{job.awb}</Code>
                    {job.rider_name && <p className="text-xs text-white/60"><bdi>{job.rider_name}</bdi></p>}
                  </div>
                  {can.assign && (
                    <Button disabled={sending !== null} onClick={() => takeBack(job)} aria-label={t("takeBackFor", { awb: job.awb })}>
                      {sending === job.job_id ? t("takingBack") : t("takeBack")}
                    </Button>
                  )}
                </li>
              ))}
            </ul>
          )}
        </Panel>
      )}
    </div>
  );
}
