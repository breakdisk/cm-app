"use client";
/** What happened to one service, closed until asked for. */
import { useEffect, useState } from "react";
import { useLocale, useTranslations } from "next-intl";
import { ChevronDown } from "lucide-react";
import { cn } from "@/lib/design-system/cn";
import { partnerServicesApi, type ServiceEvent, type ServiceName } from "@/lib/api/partner-services";
import { FOCUS } from "./shared";

/** Every action the carrier service writes. */
export const HISTORY_ACTIONS = [
  "saved", "submitted", "approved", "sent_back", "stopped", "paused", "resumed",
  "renewed", "proof_rejected", "carried_over",
];

export function History({ carrierId, service, version, label }: {
  carrierId: string;
  service: ServiceName;
  /** A new version has a new entry. */
  version: number;
  label: string;
}) {
  const t = useTranslations("partnerServices.history");
  const locale = useLocale();
  const [open, setOpen] = useState(false);
  const [events, setEvents] = useState<ServiceEvent[] | null | "failed">(null);

  useEffect(() => {
    if (!open) return;
    let stale = false;
    setEvents(null);
    partnerServicesApi.events(carrierId, service)
      .then((all) => { if (!stale) setEvents(all); })
      .catch(() => { if (!stale) setEvents("failed"); });
    return () => { stale = true; };
  }, [open, carrierId, service, version]);

  const time = (value: string) => new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "short" }).format(new Date(value));

  return (
    <div>
      <button type="button" aria-expanded={open} aria-label={label} onClick={() => setOpen((o) => !o)}
        className={cn("inline-flex min-h-11 items-center gap-1 text-sm text-white/60 hover:text-white", FOCUS)}>
        <ChevronDown aria-hidden className={cn("h-4 w-4 transition-transform", open && "rotate-180")} />
        {t("title")}
      </button>
      {open && (
        events === null ? <p role="status" className="text-xs text-white/60">{t("loading")}</p>
        : events === "failed" ? <p role="alert" className="text-xs text-red-signal">{t("failed")}</p>
        : events.length === 0 ? <p className="text-xs text-white/60">{t("empty")}</p>
        : (
          <ol className="space-y-2 border-s border-glass-border ps-3">
            {events.map((e, i) => (
              <li key={`${e.version}-${i}`} className="text-xs text-white/60">
                <p className="text-sm text-white">{t(`action.${HISTORY_ACTIONS.includes(e.action) ? e.action : "other"}`)}</p>
                <p>{time(e.created_at)} · {t(`actor.${e.actor}`)}</p>
                {e.reason && <p className="break-words text-white/70" dir="auto">{e.reason}</p>}
              </li>
            ))}
          </ol>
        )
      )}
    </div>
  );
}
