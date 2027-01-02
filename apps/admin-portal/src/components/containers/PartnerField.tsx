"use client";
/** The partner of a hub's zone rule, and why an opened container did not reach one. */
import { useId } from "react";
import { useTranslations } from "next-intl";
import { AlertTriangle, X } from "lucide-react";
import { button, field } from "@/components/dialog";
import type { OpenPartner } from "@/lib/api/partner-services";

/**
 * The partners open for last mile, and before them a stored one that is not
 * among them, so that editing a rule does not change its partner unseen.
 * `open` is null while the list is not there; nothing is then known to be closed.
 */
export function partnerChoices(
  open: OpenPartner[] | null,
  stored: string,
  names: Map<string, string>,
  unknown: string,
): { id: string; name: string; open: boolean }[] {
  const choices = (open ?? []).map((p) => ({ id: p.carrier_id, name: p.name, open: true }));
  if (!stored || choices.some((c) => c.id === stored)) return choices;
  return [{ id: stored, name: names.get(stored) ?? unknown, open: open === null }, ...choices];
}

/** What a stored rule says about its partner; null when there is nothing to say. */
export function rulePartner(
  rule: { routing_type: string; carrier_id: string | null },
  open: OpenPartner[] | null,
  names: Map<string, string>,
  t: (key: "noPartnerChosen" | "unknownName" | "notOpen", values?: { name: string }) => string,
): string | null {
  const id = rule.carrier_id;
  if (rule.routing_type === "own_driver") return null;
  if (!id) return rule.routing_type === "carrier" ? t("noPartnerChosen") : null;
  const name = names.get(id) ?? t("unknownName");
  return open && !open.some((p) => p.carrier_id === id) ? t("notOpen", { name }) : name;
}

export function PartnerField({ open, loading, names, required, value, onChange, onRetry }: {
  open: OpenPartner[] | null;
  loading?: boolean;
  names: Map<string, string>;
  required: boolean;
  value: string;
  onChange: (carrierId: string) => void;
  onRetry: () => void;
}) {
  const t = useTranslations("hubRouting");
  const id = useId();

  return (
    <div>
      <label htmlFor={id} className="mb-1 block text-xs text-white/60">{t("partner")}</label>
      <select id={id} value={value} required={required} onChange={(e) => onChange(e.target.value)} className={field}>
        <option value="">{t(required ? "choose" : "none")}</option>
        {partnerChoices(open, value, names, t("unknownName")).map((c) => (
          <option key={c.id} value={c.id}>{c.open ? c.name : t("notOpen", { name: c.name })}</option>
        ))}
      </select>
      {loading ? (
        <p role="status" className="mt-1 text-xs text-white/60">{t("loadingList")}</p>
      ) : open === null ? (
        <div role="alert" className="mt-2 space-y-2 text-xs text-red-signal">
          <p>{t("listFailed")}</p>
          <button type="button" className={button.plain} onClick={onRetry}>{t("retry")}</button>
        </div>
      ) : open.length === 0 && (
        <p className="mt-1 text-xs text-amber-signal">{t("noneOpen")}</p>
      )}
    </div>
  );
}

/** The server's sentence: it names what is wrong with the partner. */
export function NotSentNotice({ text, onClose }: { text: string; onClose: () => void }) {
  const t = useTranslations("hubRouting");
  return (
    <div role="alert" className="mb-3 flex items-start gap-3 rounded-lg border border-amber-signal/30 bg-amber-surface p-3 text-sm text-white">
      <AlertTriangle size={16} className="mt-1 shrink-0 text-amber-signal" aria-hidden />
      <p className="min-w-0 flex-1 break-words" dir="auto">{text}</p>
      <button type="button" onClick={onClose} aria-label={t("dismiss")}
        className="-m-2 flex h-11 w-11 shrink-0 items-center justify-center rounded-md text-white/60 hover:text-white focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon">
        <X size={14} aria-hidden />
      </button>
    </div>
  );
}
