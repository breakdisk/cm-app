"use client";
/** One applied-for service: state, details, documents and what the company may do. */
import { useId } from "react";
import { useTranslations } from "next-intl";
import { NeonBadge } from "@/components/ui/neon-badge";
import { button } from "@/components/dialog";
import { cn } from "@/lib/design-system/cn";
import {
  blockers, canApprove, hasEnded, countryOf, decisions, driverWarning, endsSoon,
  type Decision, type Details, type Problem, type ServiceDocument, type ServiceView,
} from "@/lib/api/partner-services";
import { DocumentRow, documentHeading } from "./DocumentRow";
import { History } from "./History";
import { FOCUS, OFF, STATE_TONE, badgeClass, useDay, useDocumentName } from "./shared";

export const serviceHeading = (service: string) => `service-${service}`;

export interface RowProps {
  carrierId: string;
  enforced: boolean;
  /** Undefined while being read, null when it cannot be. */
  drivers: number | null | undefined;
  canManage: boolean;
  canReview: boolean;
  busy: boolean;
  today: Date;
  onDecide: (decision: Decision, view: ServiceView) => void;
  onApproveDocument: (view: ServiceView, doc: ServiceDocument) => void;
  onRejectDocument: (view: ServiceView, doc: ServiceDocument) => void;
}

function DetailList({ view, details, title }: { view: ServiceView; details: Details; title?: string }) {
  const t = useTranslations("partnerServices");
  const rows: [string, string][] = [];
  if (details.country) rows.push([t("detail.country"), t(`country.${details.country}`)]);
  if (details.cities.length) rows.push([t("detail.cities"), details.cities.join(t("listJoin"))]);
  if (view.service === "freight" && details.modes.length) {
    rows.push([t("detail.modes"), details.modes.map((m) => t(`mode.${m}`)).join(t("listJoin"))]);
  }
  if (view.service === "freight" && details.routes) rows.push([t("detail.routes"), details.routes]);

  return (
    <div className={cn("min-w-0", title && "rounded-lg border border-glass-border p-3")}>
      {title && <p className="mb-1 text-xs font-semibold text-white/70">{title}</p>}
      {rows.length === 0 ? <p className="text-sm text-white/60">{t("noDetails")}</p> : (
        <dl className="space-y-1 text-sm">
          {rows.map(([label, value]) => (
            <div key={label} className="flex flex-wrap gap-x-2">
              <dt className="text-white/60">{label}</dt>
              <dd className="min-w-0 break-words text-white" dir="auto">{value}</dd>
            </div>
          ))}
        </dl>
      )}
    </div>
  );
}

/** The old details, and beside them the ones a change asks for. */
export function Comparison({ view }: { view: ServiceView }) {
  const t = useTranslations("partnerServices");
  if (!view.pending_details) return <DetailList view={view} details={view.details} />;
  return (
    <div className="grid gap-2 sm:grid-cols-2">
      <DetailList view={view} details={view.details} title={t("approvedNow")} />
      <DetailList view={view} details={view.pending_details} title={t("asked")} />
    </div>
  );
}

/** What went wrong, in the reader's language, with the server's sentence when it says more. */
export function ProblemNote({ problem }: { problem: Problem }) {
  const t = useTranslations("partnerServices.problem");
  const detail = problem.detail && <p><bdi>{problem.detail}</bdi></p>;
  return (
    <div role="alert" className="break-words text-sm text-red-signal">
      {problem.kind === "changed" ? <><p>{t("changed")}</p>{detail}</> : detail || <p>{t("failed")}</p>}
    </div>
  );
}

export function ServiceRow({ view, problem, ...props }: RowProps & {
  view: ServiceView;
  /** What went wrong with a document review here. */
  problem?: Problem;
}) {
  const { carrierId, enforced, drivers, canManage, canReview, busy, today } = props;
  const t = useTranslations("partnerServices");
  const day = useDay();
  const documentName = useDocumentName();
  const whyId = useId();
  const { service, state } = view;
  const name = t(`name.${service}`);
  const offered = canManage ? decisions(view) : [];
  const country = countryOf(view);
  // A carried-over service has no country yet: show what there is.
  const documents = view.documents.filter((d) => (country ? d.country === country : d.document_id !== null));
  const approvable = canApprove(view, today);
  const blocked = offered.includes("approve") && !approvable ? blockers(view, today) : [];
  const ending = state !== "expired" && endsSoon(view.valid_until, today);

  const label = (decision: Decision) =>
    t(`action.${decision === "approve" && state === "stopped" ? "reopen" : decision}`);
  const style = { approve: button.primary, sendBack: button.plain, stop: button.danger };

  return (
    <li className="space-y-3 px-4 py-4 sm:px-5">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h4 id={serviceHeading(service)} tabIndex={-1} className={cn("min-w-0 flex-1 text-base font-semibold text-white", FOCUS)}>
          {name}
        </h4>
        <NeonBadge variant={STATE_TONE[state]} className={badgeClass(STATE_TONE[state])}>{t(`state.${state}`)}</NeonBadge>
      </div>

      {view.carried_over && <p className="text-sm text-white/70">{t("carriedOver")}</p>}
      {state === "expired" && view.valid_until && (
        <p className="text-sm text-red-signal">
          {t("ranOut", { date: day(view.valid_until) })} {enforced && t("noNewWork")}
        </p>
      )}
      {state !== "expired" && view.valid_until && (
        <p className={cn("text-sm", ending ? "text-amber-signal" : "text-white/60")}>
          {t(hasEnded(view.valid_until, today) ? "proofEnded" : "proofEnds", { date: day(view.valid_until) })} {ending && t("renewSoon")}
        </p>
      )}
      {view.closed_because === "pickup_not_open" && <p className="text-sm text-white/70">{t("needsPickup")}</p>}
      {view.closed_because === "no_price_card" && <p className="text-sm text-white/70">{t("needsPrices")}</p>}
      {view.reason && (
        <div className="rounded-lg border border-amber-signal/30 bg-amber-surface p-3 text-sm">
          <p className="text-white/70">{t("reasonGiven")}</p>
          <p className="break-words text-white" dir="auto">{view.reason}</p>
        </div>
      )}

      <Comparison view={view} />

      {documents.length > 0 && (
        <ul aria-label={`${t("document.title")}: ${name}`} className="space-y-2">
          {documents.map((d) => (
            <DocumentRow
              key={`${d.country}-${d.code}`}
              id={documentHeading(service, d.code)}
              doc={d}
              today={today}
              canReview={canReview}
              busy={busy}
              onApprove={() => props.onApproveDocument(view, d)}
              onReject={() => props.onRejectDocument(view, d)}
            />
          ))}
        </ul>
      )}

      {problem && <ProblemNote problem={problem} />}

      {offered.includes("approve") && driverWarning(service, drivers ?? null) && (
        <p className="text-sm text-amber-signal">{t("noDriver")}</p>
      )}
      {offered.includes("approve") && !approvable && (
        <div id={whyId} className="text-sm text-amber-signal">
          {blocked.length === 0 ? <p>{t("noDocuments")}</p> : (
            <>
              <p>{t("blockedTitle")}</p>
              <ul className="list-disc ps-5">
                {blocked.map((b) => <li key={b.code}>{documentName(b)}: {t(`blocker.${b.why}`)}</li>)}
              </ul>
            </>
          )}
        </div>
      )}

      {offered.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {offered.map((decision) => {
            const off = busy || (decision === "approve" && !approvable);
            return (
              <button
                key={decision}
                type="button"
                className={cn(style[decision], OFF)}
                aria-disabled={off}
                aria-describedby={decision === "approve" && !approvable ? whyId : undefined}
                aria-label={t("actionFor", { action: label(decision), service: name })}
                onClick={() => { if (!off) props.onDecide(decision, view); }}
              >
                {label(decision)}
              </button>
            );
          })}
        </div>
      )}

      <History carrierId={carrierId} service={service} version={view.version} label={t("actionFor", { action: t("history.title"), service: name })} />
    </li>
  );
}
