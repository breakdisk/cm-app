"use client";
/** Sending a container off: when it should arrive, and its transport document. */
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { Loader2 } from "lucide-react";
import type { Departure, LoadingView } from "@/lib/api/container-loading";
import { Field, Modal, btn, inputCls, useSubmit } from "@/components/stores/ui";
import { RefusalNote } from "./RefusalNote";

export function DepartModal({
  view, onDepart, onClose,
}: {
  view: Pick<LoadingView, "transport_mode" | "estimated_arrival"> & Partial<Pick<LoadingView, "carrier_ref">>;
  onDepart: (departure: Departure) => Promise<void>;
  onClose: () => void;
}) {
  const t = useTranslations("containers");
  const [day, setDay] = useState(view.estimated_arrival ? localDay(view.estimated_arrival) : "");
  const [reference, setReference] = useState(view.carrier_ref ?? "");
  const { run, busy, failure } = useSubmit(async () => {
    await onDepart({
      eta: day ? new Date(`${day}T00:00`).toISOString() : undefined,
      carrier_ref: reference.trim() || undefined,
    });
    onClose();
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    void run();
  }

  return (
    <Modal title={t("departTitle")} onClose={onClose}>
      <form onSubmit={submit} className="space-y-4">
        <p className="text-sm text-white/70">{t("departEffect")}</p>
        <Field label={t("eta")}>
          <input type="date" className={inputCls} value={day} onChange={(e) => setDay(e.target.value)} />
        </Field>
        <Field label={t(view.transport_mode === "sea" ? "billOfLading" : "reference")}>
          <input
            className={`${inputCls} font-mono`}
            dir="ltr"
            autoComplete="off"
            value={reference}
            onChange={(e) => setReference(e.target.value)}
          />
        </Field>
        <RefusalNote refusal={failure} />
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" className={btn.secondary} onClick={onClose}>{t("back")}</button>
          <button type="submit" className={btn.primary} disabled={busy}>
            {busy && <Loader2 size={14} className="animate-spin" aria-hidden />}
            {t("depart")}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function localDay(iso: string): string {
  const d = new Date(iso);
  const two = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}`;
}
