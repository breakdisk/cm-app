"use client";
/** What can be done to a company in its state, at this person's level. */
import { useEffect, useRef, useState } from "react";
import { useTranslations } from "next-intl";
import { button, field } from "@/components/dialog";
import { CopyButton } from "@/components/invite-link";
import { ReasonDialog } from "@/components/platform/reason-dialog";
import { usePlatform, useRefusalText } from "@/components/platform/session";
import { GlassCard } from "@/components/ui/glass-card";
import { PlatformRefusal, platformApi, type Changed, type Company } from "@/lib/api/platform";
import {
  PLANS, actionsFor, afterDone, approveChoices, approvedText, badCurrency, nameMatches, pastTrialDay, rejectedText, storedDay,
  type Action, type Plan,
} from "@/lib/platform/view";

const DANGER: Action[] = ["reject", "restrict", "close"];
const label = "block text-xs font-medium text-white/60";

export function CompanyActions({ company, onReload }: { company: Company; onReload: () => Promise<Company> }) {
  const t = useTranslations("platform");
  const { me } = usePlatform();
  const [open, setOpen] = useState<Action | null>(null);
  const [applied, setApplied] = useState<boolean | null>(null);
  const [ready, setReady] = useState<string | null>(null);
  const actions = actionsFor(company.state, me.level);
  const saved = useRef<HTMLParagraphElement>(null);
  // The button that opened the dialog may be gone after the change.
  useEffect(() => { if (applied !== null) saved.current?.focus(); }, [applied]);

  return (
    <div className="space-y-3">
      {actions.length > 0 && (
        <GlassCard>
          <h2 className="mb-3 font-heading text-base font-semibold text-white">{t("actions.title")}</h2>
          <div className="flex flex-col gap-2 sm:flex-row sm:flex-wrap">
            {actions.map((action) => (
              <button
                key={action}
                type="button"
                className={DANGER.includes(action) ? button.danger : button.primary}
                onClick={() => { setApplied(null); setOpen(action); }}
              >
                {t(`actions.${action}`)}
              </button>
            ))}
          </div>
        </GlassCard>
      )}

      {applied !== null && (
        <p ref={saved} tabIndex={-1} role="status" className={`text-sm ${applied ? "text-green-signal" : "text-amber-signal"}`}>
          {t(applied ? "actions.saved" : "actions.pending")}
        </p>
      )}

      {ready && (
        <GlassCard>
          <label className={label}>
            {t("actions.readyTitle")}
            <textarea className={`${field} py-2`} readOnly rows={5} dir="ltr" value={ready} onFocus={(e) => e.target.select()} />
          </label>
          <div className="mt-2 flex flex-wrap items-center gap-2">
            <CopyButton
              key={ready}
              text={ready}
              label={t("actions.copy")}
              copiedLabel={t("copied")}
              failedLabel={t("copyFailed")}
            />
          </div>
        </GlassCard>
      )}

      {open && (
        <ActionDialog
          key={open}
          action={open}
          company={company}
          onReload={onReload}
          onClose={() => setOpen(null)}
          onDone={(result, text) => {
            setOpen((current) => afterDone(current, open));
            setApplied(result.in_effect);
            setReady(text);
          }}
        />
      )}
    </div>
  );
}

function ActionDialog({
  action, company, onReload, onClose, onDone,
}: {
  action: Action;
  company: Company;
  onReload: () => Promise<Company>;
  onClose: () => void;
  onDone: (result: Changed, readyText: string | null) => void;
}) {
  const t = useTranslations("platform");
  const { me, reloadMe } = usePlatform();
  const refusal = useRefusalText();
  const owner = me.level === "owner";
  const stored = storedDay(company.trial_ends_at);
  // Starter for a new company, unless it was already given another.
  const [plan, setPlan] = useState<Plan>(company.plan);
  const [day, setDay] = useState(action === "plan" ? stored : "");
  const [currency, setCurrency] = useState("");
  const [name, setName] = useState("");

  const past = pastTrialDay(day, action === "plan" ? stored : "");
  const valid =
    action === "close" ? nameMatches(name, company.name)
    : action === "approve" ? !past && !badCurrency(currency)
    : action === "plan" ? !past
    : true;

  function send(reason: string): Promise<Changed> {
    switch (action) {
      case "approve":
        return platformApi.approve(company.id, approveChoices(me.level, { plan, day, currency }));
      case "reject": return platformApi.reject(company.id, reason);
      case "restrict": return platformApi.restrict(company.id, reason);
      case "close": return platformApi.close(company.id, reason, name);
      case "reopen": return platformApi.reopen(company.id, reason);
      case "plan":
        return platformApi.setPlan(company.id, { plan, trial_ends_on: day || null, reason });
    }
  }

  async function submit(reason: string) {
    let result: Changed;
    try {
      result = await send(reason);
    } catch (e) {
      const kind = e instanceof PlatformRefusal ? e.kind : "general";
      if (kind === "owner_only") reloadMe();
      if (kind === "conflict") {
        const fresh = await onReload().catch(() => null);
        if (fresh) throw new Error(t("errors.companyChanged", { state: t(`state.${fresh.state}`) }));
      }
      throw new Error(refusal(e));
    }
    onDone(
      result,
      action === "approve" ? approvedText(company.name)
      : action === "reject" ? rejectedText(company.name, reason)
      : null,
    );
    // The change is saved; a failed reload only leaves the page behind.
    await onReload().catch(() => {});
  }

  const hints: Partial<Record<Action, string>> = {
    approve: t("actions.approveHint"),
    reopen: t("actions.reopenHint"),
    close: t("actions.closeHint"),
  };

  const planAndTrial = (
    <>
      <label className={label}>
        {t("company.plan")}
        <select className={field} value={plan} onChange={(e) => setPlan(e.target.value as Plan)}>
          {PLANS.map((p) => <option key={p} value={p}>{t(`plans.${p}`)}</option>)}
        </select>
      </label>
      <div>
        <label className={label}>
          {t("actions.trialDate")}
          <input className={field} type="date" value={day} onChange={(e) => setDay(e.target.value)} />
        </label>
        <p className="mt-1 text-xs text-white/50">{t(action === "approve" ? "actions.trialDefault" : "actions.trialNone")}</p>
        {past && <p role="alert" className="mt-1 text-xs text-red-signal">{t("actions.pastDate")}</p>}
      </div>
    </>
  );

  return (
    <ReasonDialog
      title={t("actions.heading", { action: t(`actions.${action}`), name: company.name })}
      hint={hints[action]}
      reasonNote={
        action === "approve" ? undefined
        : action === "reject" || action === "restrict" ? t("actions.seen")
        : t("actions.internal")
      }
      submitLabel={t(`actions.${action}`)}
      danger={DANGER.includes(action)}
      valid={valid}
      onSubmit={submit}
      onClose={onClose}
    >
      {action === "plan" && planAndTrial}
      {action === "approve" && owner && (
        <>
          {planAndTrial}
          <div>
            <label className={label}>
              {t("actions.currency")}
              <input className={field} maxLength={3} dir="ltr" value={currency} onChange={(e) => setCurrency(e.target.value.trim().toUpperCase())} />
            </label>
            {badCurrency(currency) && <p role="alert" className="mt-1 text-xs text-red-signal">{t("actions.badCurrency")}</p>}
          </div>
        </>
      )}
      {action === "close" && (
        <label className={label}>
          <span className="break-words">{t("actions.confirmName", { name: company.name })}</span>
          <input className={field} autoComplete="off" value={name} onChange={(e) => setName(e.target.value)} />
        </label>
      )}
    </ReasonDialog>
  );
}
