"use client";
/** Staff stop of a parcel at a hub or store: the button, its dialog and the outcome. */
import { useEffect, useId, useRef, useState } from "react";
import { useTranslations } from "next-intl";
import { Loader2 } from "lucide-react";
import { Field, Modal, btn, inputCls, useSubmit } from "@/components/stores/ui";
import { usePermissions } from "@/hooks/usePermissions";
import { stopAndReturnShipment, type HeldBy } from "@/lib/api/shipments";
import {
  STOP_NOTE_MAX, STOP_REASONS, canStop, stopInputProblem, stopRefusalKey, type StopReason,
} from "@/lib/shipments/stop";

interface Stoppable {
  id: string;
  awb: string;
  status: string;
  service_type: string;
}

export function StopAndReturn({ shipment, onStopped }: { shipment: Stoppable; onStopped: () => void }) {
  const t = useTranslations("shipments.stop");
  const { hasPermission } = usePermissions();
  const [asking, setAsking] = useState(false);
  const [heldBy, setHeldBy] = useState<HeldBy | null>(null);
  const outcome = useRef<HTMLParagraphElement>(null);

  // The button is gone after a stop, so focus goes to what happened.
  useEffect(() => {
    if (heldBy) outcome.current?.focus();
  }, [heldBy]);

  if (heldBy) {
    return (
      <p ref={outcome} role="status" tabIndex={-1} className="mt-3 rounded-lg border border-green-signal/30 p-3 text-sm text-green-signal">
        {t(`done.${heldBy}`)}
      </p>
    );
  }
  if (!canStop(shipment, hasPermission)) return null;

  return (
    <div className="mt-2">
      <button type="button" className={btn.danger} aria-haspopup="dialog" onClick={() => setAsking(true)}>
        {t("button")}
      </button>
      {asking && (
        <StopDialog
          shipment={shipment}
          onClose={() => setAsking(false)}
          onDone={(holder) => {
            setAsking(false);
            setHeldBy(holder);
            onStopped();
          }}
        />
      )}
    </div>
  );
}

function StopDialog({
  shipment, onClose, onDone,
}: {
  shipment: Stoppable;
  onClose: () => void;
  onDone: (heldBy: HeldBy) => void;
}) {
  const t = useTranslations("shipments.stop");
  const back = useTranslations("stores");
  const [reason, setReason] = useState<StopReason | "">("");
  const [note, setNote] = useState("");
  const hintId = useId();
  const problem = stopInputProblem(reason, note);
  const { run, busy, failure } = useSubmit(async () => {
    const trimmed = note.trim();
    onDone(await stopAndReturnShipment(shipment.id, { reason_code: reason, ...(trimmed && { note: trimmed }) }));
  });
  // Closing mid-request would hide the answer.
  const close = () => {
    if (!busy) onClose();
  };

  return (
    <Modal title={t("title")} onClose={close}>
      <form
        className="space-y-4 text-sm text-white/70"
        onSubmit={(e) => {
          e.preventDefault();
          if (!problem) void run();
        }}
      >
        <p>
          {t("tracking")}: <bdi dir="ltr" className="break-all font-mono font-semibold text-white">{shipment.awb}</bdi>
        </p>
        <Field label={t("reason")}>
          <select required className={inputCls} value={reason} onChange={(e) => setReason(e.target.value as StopReason | "")}>
            <option value="" disabled>{t("choose")}</option>
            {STOP_REASONS.map((r) => (
              <option key={r} value={r}>{t(`reasons.${r}`)}</option>
            ))}
          </select>
        </Field>
        <Field label={t("note")}>
          <textarea
            className={`${inputCls} py-2`}
            rows={3}
            maxLength={STOP_NOTE_MAX}
            required={reason === "other"}
            aria-describedby={hintId}
            value={note}
            onChange={(e) => setNote(e.target.value)}
          />
        </Field>
        <p id={hintId} className="!mt-1 text-xs text-white/40">
          {problem === "note" ? t("noteRequired") : t("noteLimit", { max: STOP_NOTE_MAX })}
        </p>
        <div className="rounded-lg border border-amber-signal/30 p-3 text-amber-signal">
          <p>{t("noRefund")}</p>
          <p>{t("irreversible")}</p>
        </div>
        {failure != null && (
          <p role="alert" className="rounded-lg border border-red-signal/30 bg-red-surface p-3 text-red-signal">
            {t(stopRefusalKey(failure))}
          </p>
        )}
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" className={btn.secondary} disabled={busy} onClick={close}>{back("back")}</button>
          <button type="submit" className={btn.danger} disabled={busy || problem !== null}>
            {busy && <Loader2 size={14} className="animate-spin" aria-hidden />}
            {t("confirm")}
          </button>
        </div>
      </form>
    </Modal>
  );
}
