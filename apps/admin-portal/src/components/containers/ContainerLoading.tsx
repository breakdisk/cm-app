"use client";
/** One container: scan boxes in, take them off, close it, send it off. */
import { useMemo, useRef, useState } from "react";
import Link from "next/link";
import { useTranslations } from "next-intl";
import { AlertTriangle, ArrowLeft, CheckCircle2, ChevronDown, Info, Loader2, XCircle } from "lucide-react";
import { createContainerLoadingApi, type LoadedShipment, type LoadingView, type Refusal } from "@/lib/api/container-loading";
import { transportModeLabel } from "@/lib/api/hub-transfer";
import { outcomeOf, remember, scanLine, type Outcome } from "@/lib/containers/scan-queue";
import { cn } from "@/lib/design-system/cn";
import { ScanField } from "@/components/stores/ScanField";
import { Empty, LoadFailure, Loading, Panel, StateTag, btn, useDates, useLoad } from "@/components/stores/ui";
import { DepartModal } from "./DepartModal";
import { RefusalNote } from "./RefusalNote";

export function ContainerLoading({ containerId }: { containerId: string }) {
  const api = useMemo(() => createContainerLoadingApi(), []);
  const { data: view, failure, reload } = useLoad(() => api.view(containerId), containerId);
  const [waiting, setWaiting] = useState(0);
  const [last, setLast] = useState<Outcome>();
  const [refused, setRefused] = useState<Outcome[]>([]);
  const [busy, setBusy] = useState(false);
  const [refusal, setRefusal] = useState<Refusal>();
  const [departing, setDeparting] = useState(false);
  const [taps, setTaps] = useState(0);

  async function send(awb: string) {
    const outcome = await api.load(containerId, awb).then(() => outcomeOf(awb), (e) => outcomeOf(awb, e));
    setLast(outcome);
    setRefused((list) => remember(list, outcome));
    setRefusal(undefined);
  }
  const latest = useRef({ send, reload });
  latest.current = { send, reload };
  const scan = useMemo(() => scanLine({
    send: (awb) => latest.current.send(awb),
    onWaiting: setWaiting,
    onIdle: () => void latest.current.reload(),
  }), []);

  async function act(step: () => Promise<void>) {
    if (busy) return;
    setBusy(true);
    setRefusal(undefined);
    setLast(undefined);
    try {
      await step();
    } catch (e) {
      setRefusal(e as Refusal);
    }
    // After a refusal too: someone else may have changed the container.
    await reload();
    setBusy(false);
    setTaps((n) => n + 1);
  }

  if (!view) return failure ? <LoadFailure failure={failure} onRetry={() => void reload()} /> : <Loading />;
  return (
    <>
      {failure !== undefined && <LoadFailure failure={failure} onRetry={() => void reload()} />}
      <ContainerLoadingView
        view={view}
        busy={busy}
        taps={taps}
        waiting={waiting}
        last={last}
        refused={refused}
        refusal={refusal}
        onScan={scan}
        onRemoved={(awb) => {
          setRefused((list) => list.filter((r) => r.awb !== awb));
          setTaps((n) => n + 1);
        }}
        onUnload={(awb) => void act(() => api.unload(containerId, awb))}
        onClose={() => void act(() => api.close(containerId))}
        onReopen={() => void act(() => api.reopen(containerId))}
        onDepart={() => setDeparting(true)}
      />
      {departing && view.status === "manifested" && (
        <DepartModal
          view={view}
          onClose={() => setDeparting(false)}
          onDepart={async (departure) => {
            // Also when no answer came: it may have left all the same.
            await api.depart(containerId, departure).finally(reload);
          }}
        />
      )}
    </>
  );
}

const missing = (s: LoadedShipment) => (s.expected_pieces === null ? 0 : s.expected_pieces - s.loaded_pieces);

export function ContainerLoadingView({
  view, busy, taps = 0, waiting, last, refused = [], refusal, onScan, onRemoved, onUnload, onClose, onReopen, onDepart,
}: {
  view: LoadingView;
  /** Closing, reopening or taking a box off. */
  busy?: boolean;
  /** Buttons pressed so far: after each, the scan field takes focus back. */
  taps?: number;
  /** Scans not answered yet. */
  waiting: number;
  last?: Outcome;
  /** Boxes that did not go in. Listed until loaded or taken out, so a later scan cannot hide one. */
  refused?: Outcome[];
  refusal?: Refusal;
  onScan: (awb: string) => void;
  onRemoved?: (awb: string) => void;
  onUnload: (awb: string) => void;
  onClose: () => void;
  onReopen: () => void;
  onDepart: () => void;
}) {
  const t = useTranslations("containers");
  const date = useDates();
  const open = view.status === "planning";
  const closed = view.status === "manifested";
  const boxes = view.shipments.reduce((sum, s) => sum + s.loaded_pieces, 0);
  // Shipments with missing boxes first: those keep the container open.
  const shipments = [...view.shipments].sort((a, b) => Number(missing(b) !== 0) - Number(missing(a) !== 0));

  return (
    <div className="space-y-4">
      <header className="space-y-2">
        <Link
          href="/hub-transfer"
          className="inline-flex min-h-[44px] items-center gap-2 rounded text-sm text-white/60 hover:text-white focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon"
        >
          <ArrowLeft size={14} className="rtl:rotate-180" aria-hidden />
          {t("allContainers")}
        </Link>
        <div className="flex flex-wrap items-center gap-3">
          <h1 className="font-heading text-2xl font-bold text-white">
            {t("title")} <span className="font-mono" dir="ltr">{view.id.slice(0, 8)}</span>
          </h1>
          <StateTag tone={open ? "waiting" : closed ? "warn" : "good"}>{t(`status.${view.status}`)}</StateTag>
        </div>
        <p className="text-sm text-white/60">
          {t("route", {
            from: view.origin_hub_name ?? view.origin_hub_id.slice(0, 8),
            to: view.destination_hub_name ?? view.destination_hub_id.slice(0, 8),
          })}
          {" · "}
          {transportModeLabel(view.transport_mode)}
          {view.carrier_ref && <> · <span className="font-mono" dir="ltr">{view.carrier_ref}</span></>}
          {view.estimated_arrival && <> · {t("arrives", { date: date(view.estimated_arrival) })}</>}
        </p>
      </header>

      {open && (
        <Panel title={t("scanTitle")}>
          <ScanField label={t("boxLabel")} focusKey={String(taps)} onScan={onScan} />
          <Result last={last} waiting={waiting} />
        </Panel>
      )}

      {refused.length > 0 && <Refused boxes={refused} onRemoved={onRemoved} />}
      <RefusalNote refusal={refusal} />

      {(open || closed) && (
        <div className="flex flex-col gap-2 sm:flex-row">
          {open && (
            <button type="button" className={btn.primary} disabled={busy || waiting > 0 || refused.length > 0} onClick={onClose}>
              {busy && <Loader2 size={14} className="animate-spin" aria-hidden />}
              {t("close")}
            </button>
          )}
          {closed && (
            <>
              <button type="button" className={btn.primary} disabled={busy} onClick={onDepart}>{t("depart")}</button>
              <button type="button" className={btn.secondary} disabled={busy} onClick={onReopen}>{t("reopen")}</button>
            </>
          )}
        </div>
      )}

      <Panel title={t("onBoard", { boxes, shipments: view.shipments.length })}>
        {view.pallet_count > 0 && <p className="mb-3 text-sm text-white/60">{t("pallets", { count: view.pallet_count })}</p>}
        {shipments.length === 0 && view.pallet_count === 0 && <Empty>{t("empty")}</Empty>}
        <ul className="space-y-2">
          {shipments.map((s) => (
            <li key={s.master_awb}>
              <Shipment shipment={s} busy={busy} onUnload={open ? onUnload : undefined} />
            </li>
          ))}
        </ul>
      </Panel>
    </div>
  );
}

const RESULT = {
  ok: { cls: "text-green-signal", Icon: CheckCircle2 },
  info: { cls: "text-cyan-neon", Icon: Info },
  error: { cls: "text-red-signal", Icon: XCircle },
};

/** Read from a step away, scanner in hand. */
function Result({ last, waiting }: { last?: Outcome; waiting: number }) {
  const t = useTranslations("containers");
  const { cls, Icon } = RESULT[last?.tone ?? "info"];
  return (
    <div className="mt-4 min-h-[5.5rem]">
      <div role="status">
        {last && (
          <div className={cn("flex items-start gap-3", cls)}>
            <Icon size={28} className="mt-0.5 shrink-0" aria-hidden />
            <div className="min-w-0">
              <p className="break-words text-2xl font-semibold leading-tight" dir="auto">
                {last.lost ? t("notSaved") : (last.message ?? t("loaded"))}
              </p>
              <p className="mt-1 break-all font-mono text-sm text-white/60" dir="ltr">{last.awb}</p>
            </div>
          </div>
        )}
      </div>
      {waiting > 0 && (
        <p className="mt-2 flex items-center gap-2 text-sm text-white/60">
          <Loader2 size={14} className="animate-spin" aria-hidden />
          {t("waiting", { count: waiting })}
        </p>
      )}
    </div>
  );
}

/** Outside the scan panel: these stay when the container is closed meanwhile. */
function Refused({ boxes, onRemoved }: { boxes: Outcome[]; onRemoved?: (awb: string) => void }) {
  const t = useTranslations("containers");
  return (
    <Panel title={t("refusedTitle", { count: boxes.length })}>
      <p className="mb-3 text-sm text-white/70">{t("refusedHint")}</p>
      <ul className="space-y-2">
        {boxes.map((box) => (
          <li key={box.awb} className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-red-signal/30 bg-red-surface p-3">
            <div className="min-w-0 flex-1 basis-48">
              <p className="break-all font-mono text-sm text-white" dir="ltr">{box.awb}</p>
              <p className="text-sm text-red-signal" dir="auto">{box.lost ? t("notSaved") : box.message}</p>
            </div>
            <button type="button" className={btn.secondary} aria-label={`${t("removed")} ${box.awb}`} onClick={() => onRemoved?.(box.awb)}>
              {t("removed")}
            </button>
          </li>
        ))}
      </ul>
    </Panel>
  );
}

function Shipment({
  shipment, busy, onUnload,
}: {
  shipment: LoadedShipment;
  busy?: boolean;
  /** Left out when nothing may come off. */
  onUnload?: (awb: string) => void;
}) {
  const t = useTranslations("containers");
  const { master_awb, expected_pieces, loaded_pieces, pieces } = shipment;
  const short = missing(shipment) !== 0;
  return (
    <details className="group rounded-lg border border-glass-border bg-glass-100">
      {/* A tap must not take focus from the scan field. The keyboard still reaches this. */}
      <summary onMouseDown={(e) => e.preventDefault()} className="flex min-h-[44px] cursor-pointer list-none flex-wrap items-center justify-between gap-x-3 gap-y-1 rounded-lg px-3 py-2 focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon">
        <span className="font-mono text-sm text-white" dir="ltr">{master_awb}</span>
        <span className={cn("flex items-center gap-2 text-sm", short ? "text-amber-signal" : "text-white/60")}>
          {short && <AlertTriangle size={14} aria-hidden />}
          {expected_pieces === null
            ? t("boxes", { count: loaded_pieces })
            : t("boxesOf", { loaded: loaded_pieces, count: expected_pieces })}
          <ChevronDown size={14} className="transition-transform group-open:rotate-180" aria-hidden />
        </span>
      </summary>
      <ul className="border-t border-glass-border px-3 py-1">
        {pieces.map((awb) => (
          <li key={awb} className="flex min-h-[44px] flex-wrap items-center justify-between gap-2 py-1">
            <span className="font-mono text-sm text-white/70" dir="ltr">{awb}</span>
            {onUnload && (
              <button
                type="button"
                className={btn.secondary}
                aria-label={`${t("takeOff")} ${awb}`}
                disabled={busy}
                onClick={() => onUnload(awb)}
              >
                {t("takeOff")}
              </button>
            )}
          </li>
        ))}
      </ul>
    </details>
  );
}
