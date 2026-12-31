"use client";
/** Why something was refused, and which shipments to fix. */
import { useTranslations } from "next-intl";
import type { Refusal } from "@/lib/api/container-loading";

export function RefusalNote({ refusal }: { refusal: unknown }) {
  const t = useTranslations("containers");
  if (!refusal) return null;
  const { status, message, awbs } = refusal as Refusal;
  return (
    <div role="alert" className="rounded-lg border border-red-signal/30 bg-red-surface p-3 text-sm text-red-signal">
      <p dir="auto">{status === undefined ? t("noAnswer") : message}</p>
      {awbs && awbs.length > 0 && (
        <ul className="mt-2 flex flex-wrap gap-2" dir="ltr">
          {awbs.map((awb) => (
            <li key={awb} className="rounded border border-red-signal/30 px-2 py-1 font-mono text-xs text-white">{awb}</li>
          ))}
        </ul>
      )}
    </div>
  );
}
