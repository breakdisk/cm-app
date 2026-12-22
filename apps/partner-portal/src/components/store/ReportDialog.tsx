"use client";
/** Report a held parcel missing or damaged. It opens a case and moves no money. */

import { useState } from "react";
import { useTranslations } from "next-intl";
import { motion } from "framer-motion";
import { useDialogA11y } from "@/lib/hooks/use-dialog-a11y";
import type { StoreParcel } from "@/lib/api/store-parcels";
import { Button, Code, FIELD, FOCUS } from "./ui";

interface Props {
  parcel: StoreParcel;
  onClose: () => void;
  onReport: (kind: "missing" | "damaged", note?: string) => void;
}

export function ReportDialog({ parcel, onClose, onReport }: Props) {
  const t = useTranslations("store.report");
  const [kind, setKind] = useState<"missing" | "damaged">("damaged");
  const [note, setNote] = useState("");
  const ref = useDialogA11y<HTMLDivElement>(true, onClose);

  return (
    <div className="fixed inset-0 z-50 flex items-end justify-center bg-black/70 backdrop-blur-sm sm:items-center sm:p-4">
      <motion.div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby="report-title"
        tabIndex={-1}
        initial={{ opacity: 0, y: 16 }}
        animate={{ opacity: 1, y: 0 }}
        className="max-h-full w-full max-w-md overflow-y-auto rounded-t-2xl border border-glass-border-bright bg-canvas-100 p-4 pb-[calc(1rem+env(safe-area-inset-bottom))] sm:rounded-2xl"
      >
        <h2 id="report-title" className="font-heading text-lg font-semibold text-white">{t("title")}</h2>
        <p className="mt-1"><Code>{parcel.awb}</Code></p>

        <fieldset className="mt-3">
          <legend className="mb-1 text-sm font-medium text-white">{t("what")}</legend>
          {(["damaged", "missing"] as const).map((value) => (
            <label key={value} className="flex min-h-[44px] cursor-pointer items-center gap-3 text-sm text-white">
              <input type="radio" name="kind" value={value} checked={kind === value} onChange={() => setKind(value)} className={`h-5 w-5 accent-green-signal ${FOCUS}`} />
              {t(value)}
            </label>
          ))}
        </fieldset>

        <label className="mt-2 block">
          <span className="mb-1 block text-sm font-medium text-white">{t("note")}</span>
          <textarea value={note} onChange={(e) => setNote(e.target.value)} maxLength={500} rows={3} className={`${FIELD} py-2`} />
        </label>
        <p className="mt-2 text-xs text-white/60">{t("warning")}</p>

        <div className="mt-4 flex justify-end gap-2">
          <Button onClick={onClose}>{t("cancel")}</Button>
          <Button tone="danger" onClick={() => onReport(kind, note.trim() || undefined)}>{t("confirm")}</Button>
        </div>
      </motion.div>
    </div>
  );
}
