"use client";
/** All services of a partner, sold and done, with the form of one at a time. */
import { useState } from "react";
import { Check, Clock } from "lucide-react";
import { useTranslations } from "next-intl";
import { NeonBadge, type BadgeVariant } from "@/components/ui/neon-badge";
import { Button, FOCUS, Panel } from "@/components/store/ui";
import { BADGE, useDay } from "./DocumentField";
import { cn } from "@/lib/design-system/cn";
import { ServiceForm } from "./ServiceForm";
import {
  endsSoon, groups,
  type Details, type Problem, type ServiceList, type ServiceName, type ServiceState, type ServiceView, type UploadInput,
} from "@/lib/api/partner-services";

const TONE: Record<ServiceState, BadgeVariant> = {
  not_offered: "muted", draft: "muted", waiting: "cyan", open: "green",
  sent_back: "amber", paused: "muted", stopped: "red", expired: "red",
};

export interface ServiceActions {
  onSave: (view: ServiceView, details: Details, submit: boolean) => Promise<Problem | null>;
  onSwitch: (view: ServiceView, to: "pause" | "resume") => Promise<Problem | null>;
  onUpload: (input: UploadInput) => Promise<Problem | null>;
}

type Said = Problem | { kind: "sent" | "saved" };

const heading = (service: ServiceName) => `service-${service}`;

export function ServicesView({ list, today, onSave, onSwitch, onUpload, onRetry }: ServiceActions & {
  list: ServiceList;
  today: Date;
  onRetry: () => void;
}) {
  const t = useTranslations("services");
  const day = useDay();
  const [opened, setOpened] = useState<ServiceName | null>(null);
  const [said, setSaid] = useState<Partial<Record<ServiceName, Said>>>({});
  const [switching, setSwitching] = useState(false);

  const say = (service: ServiceName, what: Said | undefined) => setSaid((all) => ({ ...all, [service]: what }));
  const open = (service: ServiceName) => { say(service, undefined); setOpened(service); };
  const close = (service: ServiceName) => {
    setOpened(null);
    document.getElementById(heading(service))?.focus();
  };

  async function flip(view: ServiceView, to: "pause" | "resume") {
    if (switching) return;
    setSwitching(true);
    say(view.service, undefined);
    const problem = await onSwitch(view, to);
    setSwitching(false);
    say(view.service, problem ?? undefined);
  }

  function row(view: ServiceView) {
    const { service, state } = view;
    const name = t(`name.${service}`);
    const formOpen = opened === service && state !== "stopped";
    const words = said[service];
    const action = (label: string, onClick: () => void, extra?: { disabled: boolean }) => (
      <Button
        onClick={onClick}
        aria-label={t("actionFor", { action: label, service: name })}
        aria-disabled={extra?.disabled}
        className="aria-disabled:opacity-40"
      >
        {label}
      </Button>
    );
    const approved = state === "open" || state === "paused" || state === "expired";
    const edit = state === "draft" ? t("action.continue")
      : state === "waiting" ? t("action.view")
      : state === "sent_back" ? t("action.fix")
      : approved ? t(view.carried_over || state === "expired" ? "action.addDocuments" : "action.change")
      : null;
    const ending = state !== "expired" && endsSoon(view.valid_until, today);

    return (
      <li key={service}>
        <Panel className="space-y-3">
          <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
            <div className="flex min-w-0 flex-1 items-center gap-2">
              <span className="flex h-11 w-8 shrink-0 items-center justify-center">
                {!view.can_apply ? (
                  <Clock aria-hidden className="h-4 w-4 text-white/40" />
                ) : state === "not_offered" ? (
                  <label className="flex h-11 w-11 cursor-pointer items-center justify-center">
                    <input
                      type="checkbox"
                      className={`h-5 w-5 cursor-pointer accent-green-signal ${FOCUS}`}
                      checked={formOpen}
                      aria-label={t("offer", { service: name })}
                      onChange={() => (formOpen ? setOpened(null) : open(service))}
                    />
                  </label>
                ) : (
                  <Check aria-hidden className="h-5 w-5 text-green-signal" />
                )}
              </span>
              <h3 id={heading(service)} tabIndex={-1} className={`min-w-0 text-base font-medium text-white ${FOCUS}`}>{name}</h3>
            </div>
            {!view.can_apply ? (
              <span className="text-sm text-white/60">{t("notOpenYet")}</span>
            ) : (
              state !== "not_offered" && (
                <NeonBadge variant={TONE[state]} className={cn(BADGE, TONE[state] === "muted" && "text-white/70")}>
                  {t(`state.${state}`)}
                </NeonBadge>
              )
            )}
          </div>

          {view.carried_over && <p className="text-sm text-white/70">{t("carriedOver")}</p>}
          {state === "expired" && view.valid_until && (
            <p className="text-sm text-red-signal">{t("ranOut", { date: day(view.valid_until) })}</p>
          )}
          {ending && view.valid_until && <p className="text-sm text-amber-signal">{t("endsSoon", { date: day(view.valid_until) })}</p>}
          {!ending && state !== "expired" && view.valid_until && (
            <p className="text-sm text-white/60">{t("endsOn", { date: day(view.valid_until) })}</p>
          )}
          {view.pending_details && <p className="text-sm text-cyan-neon">{t("changeWaiting")}</p>}
          {view.reason && (
            <div className="rounded-lg border border-amber-signal/30 bg-amber-surface p-3 text-sm">
              <p className="text-white/60">{t("reason")}</p>
              <p className="break-words text-white" dir="auto">{view.reason}</p>
            </div>
          )}
          {state === "stopped" && <p className="text-sm text-white/70">{t("stoppedHelp")}</p>}
          {view.closed_because === "pickup_not_open" && <p className="text-sm text-white/70">{t("needsPickup")}</p>}
          {view.closed_because === "no_price_card" && <p className="text-sm text-white/70">{t("needsPrices")}</p>}

          {!formOpen && (edit || state === "open" || state === "paused") && (
            <div className="flex flex-wrap gap-2">
              {edit && action(edit, () => open(service))}
              {state === "open" && action(t("action.pause"), () => void flip(view, "pause"), { disabled: switching })}
              {state === "paused" && action(t("action.resume"), () => void flip(view, "resume"), { disabled: switching })}
            </div>
          )}

          <p role="status" className={words?.kind === "sent" || words?.kind === "saved" ? "text-sm text-green-signal" : "sr-only"}>
            {words?.kind === "sent" || words?.kind === "saved" ? t(`form.${words.kind}`) : ""}
          </p>
          {(words?.kind === "changed" || words?.kind === "failed") && (
            <p role="alert" className="text-sm text-red-signal">
              {t(`problem.${words.kind}`)} {words.kind === "failed" && <bdi>{words.detail}</bdi>}
            </p>
          )}

          {formOpen && (
            <ServiceForm
              view={view}
              today={today}
              onUpload={onUpload}
              onClose={() => close(service)}
              onSave={async (details, submit) => {
                const problem = await onSave(view, details, submit);
                if (!problem) {
                  say(service, { kind: submit ? "sent" : "saved" });
                  close(service);
                }
                return problem;
              }}
            />
          )}
        </Panel>
      </li>
    );
  }

  const { sell, do: work } = groups(list.services);

  return (
    <div className="mx-auto w-full max-w-3xl min-w-0 space-y-5">
      <p className="text-sm text-white/70">{t("intro")}</p>
      {!list.partner_active && (
        <p className="rounded-lg border border-amber-signal/30 bg-amber-surface p-3 text-sm text-white">{t("beforeActivation")}</p>
      )}
      {!list.documents_available && (
        <div role="alert" className="flex flex-wrap items-center gap-3 rounded-lg border border-amber-signal/30 bg-amber-surface p-3 text-sm text-white">
          <span className="min-w-0 flex-1">{t("documentsUnavailable")}</span>
          <Button onClick={onRetry}>{t("retry")}</Button>
        </div>
      )}
      {([["sell", sell], ["do", work]] as const).map(([group, views]) => (
        <section key={group} aria-labelledby={`services-${group}`} className="space-y-2">
          <h2 id={`services-${group}`} className="font-heading text-sm font-semibold uppercase tracking-wider text-white/60">
            {t(group)}
          </h2>
          <ul className="space-y-2">{views.map(row)}</ul>
        </section>
      ))}
    </div>
  );
}
