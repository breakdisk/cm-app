"use client";
import { useId, useState } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type Settlement } from "@/lib/api/stores";
import { formatMoney } from "@/lib/stores/money";
import { PayDialog } from "./PayDialog";
import { SettlementEntries } from "./SettlementEntries";
import { ConfirmDialog, StateTag, btn, useDates } from "./ui";

const TONE = { draft: "waiting", approved: "warn", paid: "good", cancelled: "quiet" } as const;

export function SettlementItem({
  settlement: s, storeName, draftedByMe, onChanged,
}: {
  settlement: Settlement;
  storeName: string;
  draftedByMe: boolean;
  onChanged: () => void;
}) {
  const t = useTranslations("stores");
  const date = useDates();
  const [asking, setAsking] = useState<"approve" | "pay" | "cancel" | null>(null);
  const [open, setOpen] = useState(false);
  // Always the settlement's own total: a draft can hold less than is unsettled.
  const amount = formatMoney(s.total_cents, s.currency);
  const named = { store: storeName, amount };
  const secondApproverId = useId();
  const needsOther = draftedByMe && s.status === "draft";

  // A refusal can mean someone else moved it, so look again either way.
  async function act(request: Promise<unknown>) {
    try {
      await request;
    } finally {
      onChanged();
    }
  }

  return (
    <li className="space-y-2 py-3">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0">
          <p className="break-words text-sm font-semibold text-white">{storeName}</p>
          <p className="text-xs text-white/40">{t("period", { from: date(s.period_start), to: date(s.period_end) })}</p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <bdi className="font-mono text-base font-semibold text-white">{amount}</bdi>
          <StateTag tone={TONE[s.status]}>{t(`settlementStatus.${s.status}`)}</StateTag>
        </div>
      </div>
      <p className="text-xs text-white/50">
        {t("entryCount", { count: s.entry_count })}
        {draftedByMe && <> · {t("draftedByYou")}</>}
        {s.approved_at && <> · {t("approvedOn", { date: date(s.approved_at) })}</>}
        {s.paid_at && <> · {t("paidOn", { date: date(s.paid_at) })}</>}
        {s.bank_reference && <> · {t("bankReferenceShown", { reference: s.bank_reference })}</>}
      </p>
      {s.status === "draft" && s.total_cents <= 0 && <p className="text-xs text-amber-signal">{t("cannotApproveZero")}</p>}

      {needsOther && <p id={secondApproverId} className="text-xs text-amber-signal">{t("secondApprover")}</p>}

      <div className="flex flex-wrap gap-2">
        <button type="button" className={btn.secondary} aria-expanded={open} onClick={() => setOpen((o) => !o)}>
          {open ? t("hideEntries") : t("showEntries")}
        </button>
        {s.status === "draft" && (
          <>
            <button
              type="button"
              className={btn.primary}
              disabled={needsOther || s.total_cents <= 0}
              aria-describedby={needsOther ? secondApproverId : undefined}
              onClick={() => setAsking("approve")}
            >
              {t("approve")}
            </button>
            <button type="button" className={btn.danger} onClick={() => setAsking("cancel")}>{t("cancelDraft")}</button>
          </>
        )}
        {s.status === "approved" && (
          <button type="button" className={btn.primary} onClick={() => setAsking("pay")}>{t("recordPayment")}</button>
        )}
      </div>

      {open && <SettlementEntries id={s.id} />}

      {asking === "approve" && (
        <ConfirmDialog
          title={t("approve")}
          body={<p>{t("confirmApprove", named)}</p>}
          confirmLabel={t("approveAmount", { amount })}
          onConfirm={() => act(createStoresApi().approve(s.id))}
          onClose={() => setAsking(null)}
        />
      )}
      {asking === "cancel" && (
        <ConfirmDialog
          danger
          title={t("cancelDraft")}
          body={<p>{t("confirmCancel", named)}</p>}
          confirmLabel={t("cancelDraft")}
          onConfirm={() => act(createStoresApi().cancel(s.id))}
          onClose={() => setAsking(null)}
        />
      )}
      {asking === "pay" && (
        <PayDialog
          {...named}
          onPay={(reference) => act(createStoresApi().pay(s.id, reference))}
          onClose={() => setAsking(null)}
        />
      )}
    </li>
  );
}
