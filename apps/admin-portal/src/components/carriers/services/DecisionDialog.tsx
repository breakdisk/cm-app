"use client";
/** The company's answer to one service, or a refused document, with what to know first. */
import { useEffect, useId, useState } from "react";
import Link from "next/link";
import { useTranslations } from "next-intl";
import { Dialog, button, field, focusRefusal } from "@/components/dialog";
import { cn } from "@/lib/design-system/cn";
import {
  canApprove, decisions, driverWarning, partnerServicesApi, reasonProblem, MAX_REASON_CHARS,
  type DialogKind, type DocumentState, type OpenWork, type Problem, type ServiceDocument, type ServiceName,
  type ServiceView,
} from "@/lib/api/partner-services";
import { Comparison, ProblemNote } from "./ServiceRow";
import { OFF, useDocumentName } from "./shared";

export interface Asking {
  kind: DialogKind;
  service: ServiceName;
  /** For `rejectDocument`. */
  doc?: ServiceDocument;
}

export interface DecisionBodyProps {
  kind: DialogKind;
  view: ServiceView;
  partnerActive: boolean;
  enforced: boolean;
  drivers: number | null;
  /** For `rejectDocument`: where the document stands, and the services resting on it. */
  documentState?: DocumentState;
  affected?: ServiceName[];
  /** Balikbayan Box is open and loses the Pickup it needs. */
  closesBoxes?: boolean;
  reason: string;
  busy: boolean;
  problem: Problem | null;
  /** For a stop; undefined while loading. */
  work: OpenWork | undefined;
  /** The extra tick for stopping without the whole open work. */
  unseen: boolean;
  today: Date;
  onReason: (reason: string) => void;
  onUnseen: (unseen: boolean) => void;
  onConfirm: () => void;
  onClose: () => void;
}

const wordsFor = (kind: DialogKind, view: ServiceView) =>
  kind === "approve" && view.state === "stopped" ? "reopen" : kind;

const incomplete = (work: OpenWork) =>
  !work.carrier || !work.boxes || work.packing === null || work.packingFailed === null;

function OpenWorkList({ work }: { work: OpenWork | undefined }) {
  const t = useTranslations("partnerServices.work");
  if (!work) return <p role="status">{t("loading")}</p>;
  const { carrier, boxes, packing, packingFailed } = work;
  const bookings = carrier && (carrier.truck_bookings.length < carrier.truck_bookings_total
    ? t("bookingsCut", { shown: carrier.truck_bookings.length, total: carrier.truck_bookings_total })
    : t("bookings", { count: carrier.truck_bookings_total }));
  const orders = boxes && (boxes.data.length < boxes.total
    ? t("boxesCut", { shown: boxes.data.length, total: boxes.total })
    : t("boxes", { count: boxes.total }));

  return (
    <section aria-label={t("title")} className="space-y-2 rounded-lg border border-glass-border p-3">
      <p className="font-semibold text-white">{t("title")}</p>
      {incomplete(work) && <p role="alert" className="text-red-signal">{t("failed")}</p>}
      {carrier && (
        <>
          <p>{t("parcels", { count: carrier.parcels })}</p>
          <p>{bookings}</p>
          {carrier.truck_bookings.length > 0 && (
            <ul className="max-h-32 overflow-y-auto ps-3 text-xs" tabIndex={0} aria-label={bookings!}>
              {carrier.truck_bookings.map((b) => (
                <li key={b.id} className="break-all">
                  <bdi>{b.awb}</bdi> · {["pending", "accepted", "in_transit", "disputed"].includes(b.status) ? t(`bookingStatus.${b.status}`) : b.status}
                </li>
              ))}
            </ul>
          )}
        </>
      )}
      {boxes && (
        <>
          <p>{orders}</p>
          {boxes.data.length > 0 && (
            <ul className="max-h-32 overflow-y-auto ps-3 text-xs" tabIndex={0} aria-label={orders!}>
              {boxes.data.map((o) => (
                <li key={o.id}>
                  <Link href="/box-orders" className="underline"><bdi>{o.customer_name}</bdi></Link> · {t("boxCount", { count: o.boxes })}
                </li>
              ))}
            </ul>
          )}
        </>
      )}
      {packing !== null && <p>{t("packing", { count: packing })}</p>}
      {packingFailed !== null && <p>{t("packingFailed", { count: packingFailed })}</p>}
    </section>
  );
}

export function DecisionBody(props: DecisionBodyProps) {
  const { kind, view, reason, busy, problem, work } = props;
  const t = useTranslations("partnerServices");
  const errorId = useId();
  const words = wordsFor(kind, view);
  const possible = kind === "rejectDocument" || decisions(view).includes(kind);
  const wrong = reasonProblem(kind, reason);
  const unseenNeeded = kind === "stop" && !!work && incomplete(work);
  const off = busy || wrong !== null
    || (kind === "stop" && (!work || (unseenNeeded && !props.unseen)))
    || (kind === "approve" && !canApprove(view, props.today));

  const boxesClose = props.closesBoxes && (
    <p className="text-amber-signal">{t(props.enforced ? "dialog.closesBoxes" : "dialog.closesBoxesNotEnforced")}</p>
  );

  return (
    <div className="space-y-4 text-sm text-white/70">
      {kind === "approve" && (
        <>
          <Comparison view={view} />
          {!props.partnerActive && <p className="text-amber-signal">{t("partnerNotActive")}</p>}
          {driverWarning(view.service, props.drivers) && <p className="text-amber-signal">{t("noDriver")}</p>}
        </>
      )}
      {kind === "sendBack" && possible && <Comparison view={view} />}
      {kind === "rejectDocument" && props.documentState === "approved" && !!props.affected?.length && (
        <p className="text-amber-signal">
          {t("dialog.sendsBack", { services: props.affected.map((s) => t(`name.${s}`)).join(t("listJoin")) })}
        </p>
      )}
      {kind === "rejectDocument" && boxesClose}
      {kind === "stop" && possible && (
        <>
          <p>{t(props.enforced ? "dialog.stopEnforced" : "dialog.stopNotEnforced")}</p>
          {boxesClose}
          {view.pending_details && <p className="text-amber-signal">{t("dialog.dropsChange")}</p>}
          <p>{t("dialog.workContinues")}</p>
          <OpenWorkList work={work} />
          {unseenNeeded && (
            <label className="flex min-h-11 items-center gap-3 text-white">
              <input type="checkbox" className="h-5 w-5 shrink-0 accent-green-signal" checked={props.unseen}
                onChange={(e) => props.onUnseen(e.target.checked)} />
              {t("dialog.unseen")}
            </label>
          )}
        </>
      )}

      {kind !== "approve" && (
        <label className="block">
          {t("dialog.reason")}
          <textarea
            value={reason}
            onChange={(e) => props.onReason(e.target.value)}
            rows={3}
            maxLength={MAX_REASON_CHARS}
            dir="auto"
            aria-describedby={wrong ? errorId : undefined}
            className={cn(field, "py-2")}
          />
          {wrong && <span id={errorId} className="mt-1 block text-xs text-white/60">{t(`dialog.${wrong}`)}</span>}
        </label>
      )}

      {problem && <ProblemNote problem={problem} />}
      {/* The pressed button is gone with the decision; the reason for it takes the focus. */}
      {!possible && (
        <p role="alert" tabIndex={-1} ref={focusRefusal} className="text-amber-signal focus:outline-none">
          {t("dialog.gone")}
        </p>
      )}

      <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
        <button type="button" className={cn(button.plain, OFF)} aria-disabled={busy} onClick={props.onClose}>
          {t("dialog.cancel")}
        </button>
        {possible && (
          <button
            type="button"
            className={cn(kind === "stop" || kind === "rejectDocument" ? button.danger : button.primary, OFF)}
            aria-disabled={off}
            onClick={() => { if (!off) props.onConfirm(); }}
          >
            {busy ? t("dialog.working") : t(`dialog.confirm.${words}`)}
          </button>
        )}
      </div>
    </div>
  );
}

export function DecisionDialog({
  asking, view, carrierId, partnerActive, enforced, drivers, affected, closesBoxes, onConfirm, onClose,
}: {
  asking: Asking;
  view: ServiceView;
  carrierId: string;
  partnerActive: boolean;
  enforced: boolean;
  drivers: number | null;
  affected: ServiceName[];
  closesBoxes: boolean;
  /** Null = done, and the dialog is closed by the caller. */
  onConfirm: (reason: string) => Promise<Problem | null | "busy">;
  onClose: () => void;
}) {
  const t = useTranslations("partnerServices");
  const documentName = useDocumentName();
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<Problem | null>(null);
  const [unseen, setUnseen] = useState(false);
  const [work, setWork] = useState<OpenWork>();

  useEffect(() => {
    if (asking.kind !== "stop") return;
    partnerServicesApi.openWork(carrierId)
      .then(setWork)
      .catch(() => setWork({ carrier: null, boxes: null, packing: null, packingFailed: null }));
  }, [asking.kind, carrierId]);

  async function confirm() {
    setBusy(true);
    setProblem(null);
    const result = await onConfirm(reason);
    if (result === null) return;
    setBusy(false);
    if (result !== "busy") setProblem(result);
  }

  const subject = asking.doc ? documentName(asking.doc) : t(`name.${view.service}`);

  return (
    <Dialog
      title={t(`dialog.title.${wordsFor(asking.kind, view)}`, { service: subject })}
      onClose={onClose}
      closeLabel={t("dialog.cancel")}
    >
      <DecisionBody
        kind={asking.kind}
        view={view}
        partnerActive={partnerActive}
        enforced={enforced}
        drivers={drivers}
        documentState={asking.doc?.state}
        affected={affected}
        closesBoxes={closesBoxes}
        reason={reason}
        busy={busy}
        problem={problem}
        work={work}
        unseen={unseen}
        today={new Date()}
        onReason={setReason}
        onUnseen={setUnseen}
        onConfirm={() => void confirm()}
        onClose={onClose}
      />
    </Dialog>
  );
}
