"use client";
/** All services of a partner, sold and done, with the form of one at a time. */
import { useEffect, useRef, useState } from "react";
import { Check, Clock } from "lucide-react";
import { useTranslations } from "next-intl";
import { NeonBadge, type BadgeVariant } from "@/components/ui/neon-badge";
import { Button, FOCUS, Panel } from "@/components/store/ui";
import { BADGE, ProofList, useDay } from "./DocumentField";
import { cn } from "@/lib/design-system/cn";
import { ServiceForm, type Outcome } from "./ServiceForm";
import { begin, closeForm, finish, hasForm, openForm, saved, stoppedProof, type Desk } from "@/lib/services/desk";
import {
  beingChecked, endsSoon, groups, hasEnded,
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

const INACTIVE = "aria-disabled:cursor-not-allowed aria-disabled:opacity-40";

const heading = (service: ServiceName) => `service-${service}`;

export function ServicesView({ list, today, reloadFailed, onSave, onSwitch, onUpload, onRetry }: ServiceActions & {
  list: ServiceList;
  today: Date;
  /** Reading the list again did not work; the one shown is the last one read. */
  reloadFailed?: boolean;
  onRetry: () => void;
}) {
  const t = useTranslations("services");
  const day = useDay();
  const [desk, setDesk] = useState<Desk>({ opened: null, busy: null });
  // Read and written at once, so that two quick presses cannot both start.
  const now = useRef(desk);
  const [said, setSaid] = useState<Partial<Record<ServiceName, Said>>>({});
  const busy = desk.busy !== null;
  // A save that met a newer version: its form may be gone once the list is shown.
  const conflicted = useRef<ServiceName | null>(null);

  const move = (next: Desk) => { now.current = next; setDesk(next); };
  const say = (service: ServiceName, what: Said | undefined) => setSaid((all) => ({ ...all, [service]: what }));
  const focusOn = (service: ServiceName) => document.getElementById(heading(service))?.focus();

  function open(service: ServiceName) {
    const next = openForm(now.current, service);
    if (next === now.current) return;
    say(service, undefined);
    move(next);
  }

  // After the render that shows the newer list: the pressed button went with the form.
  useEffect(() => {
    const service = conflicted.current;
    if (!service) return;
    conflicted.current = null;
    const view = list.services.find((s) => s.service === service);
    if (view && !hasForm(view.state)) focusOn(service);
  });

  /** False = something is running and the form stays. */
  function close(service: ServiceName): boolean {
    const next = closeForm(now.current);
    if (next === now.current) return false;
    say(service, undefined);
    move(next);
    return true;
  }

  /** Runs one change of a service; "busy" means another is still running. */
  async function run(service: ServiceName, action: () => Promise<Problem | null>): Promise<Outcome> {
    const started = begin(now.current, service);
    if (!started) return "busy";
    move(started);
    try {
      return await action();
    } finally {
      move(finish(now.current));
    }
  }

  async function flip(view: ServiceView, to: "pause" | "resume") {
    if (now.current.busy) return;
    say(view.service, undefined);
    const problem = await run(view.service, () => onSwitch(view, to));
    if (problem === "busy") return;
    say(view.service, problem ?? undefined);
    // The pressed button is replaced by the other one.
    if (!problem || problem.kind === "changed") focusOn(view.service);
  }

  async function save(view: ServiceView, details: Details, submit: boolean): Promise<Outcome> {
    const { service } = view;
    const problem = await run(service, () => onSave(view, details, submit));
    if (problem === null) {
      const closed = now.current.opened === service;
      move(saved(now.current, service));
      say(service, { kind: submit ? "sent" : "saved" });
      if (closed) focusOn(service);
    } else if (problem !== "busy" && problem.kind === "changed") {
      // The newer service may have no form, so the row says it too.
      conflicted.current = service;
      say(service, problem);
    }
    return problem;
  }

  function row(view: ServiceView) {
    const { service, state } = view;
    const name = t(`name.${service}`);
    const formOpen = desk.opened === service && hasForm(state);
    const words = said[service];
    const action = (label: string, onClick: () => void) => (
      <Button
        onClick={onClick}
        aria-label={t("actionFor", { action: label, service: name })}
        aria-disabled={busy}
        className={INACTIVE}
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
    // A stopped service keeps its old date until the company reopens it; the document rows say how things are.
    const dated = state !== "expired" && state !== "stopped";
    const ending = dated && endsSoon(view.valid_until, today);
    const checked = beingChecked(view);
    const proof = stoppedProof(view);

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
                      aria-disabled={busy}
                      onChange={() => (formOpen ? close(service) : open(service))}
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
            <p className="text-sm text-red-signal">{t(checked ? "ranOutChecked" : "ranOut", { date: day(view.valid_until) })}</p>
          )}
          {ending && view.valid_until && (
            <p className="text-sm text-amber-signal">{t(checked ? "endsSoonChecked" : "endsSoon", { date: day(view.valid_until) })}</p>
          )}
          {!ending && dated && view.valid_until && (
            <p className="text-sm text-white/60">{t(hasEnded(view.valid_until, today) ? "endedOn" : "endsOn", { date: day(view.valid_until) })}</p>
          )}
          {view.pending_details && <p className="text-sm text-cyan-neon">{t("changeWaiting")}</p>}
          {view.reason && (
            <div className="rounded-lg border border-amber-signal/30 bg-amber-surface p-3 text-sm">
              <p className="text-white/60">{t("reason")}</p>
              <p className="break-words text-white" dir="auto">{view.reason}</p>
            </div>
          )}
          {state === "stopped" && (
            <p className="text-sm text-white/70">{t(proof.length ? "stoppedProofHelp" : "stoppedHelp")}</p>
          )}
          {view.closed_because === "pickup_not_open" && <p className="text-sm text-white/70">{t("needsPickup")}</p>}
          {view.closed_because === "no_price_card" && <p className="text-sm text-white/70">{t("needsPrices")}</p>}

          {!formOpen && (edit || state === "open" || state === "paused") && (
            <div className="flex flex-wrap gap-2">
              {edit && action(edit, () => open(service))}
              {state === "open" && action(t("action.pause"), () => void flip(view, "pause"))}
              {state === "paused" && action(t("action.resume"), () => void flip(view, "resume"))}
            </div>
          )}

          <p role="status" className={words?.kind === "sent" || words?.kind === "saved" ? "text-sm text-green-signal" : "sr-only"}>
            {words?.kind === "sent" || words?.kind === "saved" ? t(`form.${words.kind}`) : ""}
          </p>
          {!formOpen && (words?.kind === "changed" || words?.kind === "failed") && (
            <p role="alert" className="text-sm text-red-signal">
              {t(`problem.${words.kind}`)} {words.kind === "failed" && <bdi>{words.detail}</bdi>}
            </p>
          )}

          {proof.length > 0 && (
            <div className="space-y-2">
              <h4 className="text-xs uppercase tracking-wider text-white/60">{t("form.documents")}</h4>
              <ProofList docs={proof} today={today} busy={busy} stale={reloadFailed} onRetry={onRetry}
                next={t("stoppedNext")} onUpload={(input) => run(service, () => onUpload(input))} />
            </div>
          )}

          {formOpen && (
            <ServiceForm
              view={view}
              today={today}
              busy={busy}
              stale={reloadFailed}
              onRetry={onRetry}
              onUpload={(input) => run(service, () => onUpload(input))}
              onClose={() => { if (close(service)) focusOn(service); }}
              onSave={(details, submit) => save(view, details, submit)}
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
      {reloadFailed && (
        <div role="alert" className="flex flex-wrap items-center gap-3 rounded-lg border border-red-signal/30 bg-red-surface p-3 text-sm text-white">
          <span className="min-w-0 flex-1">{t("loadFailed")}</span>
          <Button onClick={onRetry}>{t("retry")}</Button>
        </div>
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
