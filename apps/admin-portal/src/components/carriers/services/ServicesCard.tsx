"use client";
/** The partner page's card: what the partner applied for, and the company's answer. */
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslations } from "next-intl";
import { ClipboardCheck } from "lucide-react";
import { GlassCard } from "@/components/ui/glass-card";
import { button } from "@/components/dialog";
import { usePermissions } from "@/hooks/usePermissions";
import { approveDocument, rejectDocument } from "@/lib/api/compliance";
import {
  announceDecision, partnerServicesApi, problemFrom,
  type Problem, type ServiceDocument, type ServiceList, type ServiceName, type ServiceView,
} from "@/lib/api/partner-services";
import { DecisionDialog, type Asking } from "./DecisionDialog";
import { documentHeading } from "./DocumentRow";
import { ServiceRow, serviceHeading, type RowProps } from "./ServiceRow";

export function ServicesList({ list, onRetry, problems = {}, ...row }: Omit<RowProps, "enforced"> & {
  list: ServiceList;
  onRetry?: () => void;
  /** What went wrong with a document review, by service. */
  problems?: Partial<Record<ServiceName, Problem>>;
}) {
  const t = useTranslations("partnerServices");
  const offered = list.services.filter((s) => s.state !== "not_offered");
  const rest = list.services.filter((s) => s.state === "not_offered").map((s) => t(`name.${s.service}`));

  return (
    <>
      <div className="space-y-2 px-4 py-3 sm:px-5">
        <p className="text-sm text-white/70">
          {row.drivers === null ? t("driversUnknown") : t("drivers", { count: row.drivers })}
        </p>
        {!list.enforced && <p className="text-sm text-amber-signal">{t("notEnforced")}</p>}
        {!list.partner_active && <p className="text-sm text-amber-signal">{t("partnerNotActive")}</p>}
        {!list.documents_available && (
          <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-red-signal">
            <span className="min-w-0 flex-1">{t("documentsUnavailable")}</span>
            <button type="button" className={button.plain} onClick={onRetry}>{t("retry")}</button>
          </div>
        )}
        {offered.length === 0 && <p className="text-sm text-white/70">{t("none")}</p>}
      </div>
      {offered.length > 0 && (
        <ul className="divide-y divide-glass-border border-t border-glass-border">
          {offered.map((view) => (
            <ServiceRow key={view.service} view={view} problem={problems[view.service]} enforced={list.enforced} {...row} />
          ))}
        </ul>
      )}
      {rest.length > 0 && (
        <p className="border-t border-glass-border px-4 py-3 text-xs text-white/60 sm:px-5">
          {t("notOffered", { names: rest.join(t("listJoin")) })}
        </p>
      )}
    </>
  );
}

export function ServicesCard({ carrierId }: { carrierId: string }) {
  const t = useTranslations("partnerServices");
  const { hasPermission } = usePermissions();
  const [list, setList] = useState<ServiceList | null>(null);
  const [failed, setFailed] = useState(false);
  const [drivers, setDrivers] = useState<number | null>(null);
  const [asking, setAsking] = useState<Asking | null>(null);
  const [problems, setProblems] = useState<Partial<Record<ServiceName, Problem>>>({});
  const [busy, setBusy] = useState(false);
  // Read and written at once, so that two quick presses cannot both send.
  const sending = useRef(false);
  const focusNext = useRef<string | null>(null);

  const load = useCallback(async () => {
    try {
      setList(await partnerServicesApi.list(carrierId));
      setFailed(false);
    } catch {
      setFailed(true);
    }
  }, [carrierId]);

  useEffect(() => { void load(); }, [load]);
  useEffect(() => {
    partnerServicesApi.activeDrivers(carrierId).then(setDrivers).catch(() => setDrivers(null));
  }, [carrierId]);

  // After the render that shows the newer list: the pressed button may be gone.
  useEffect(() => {
    if (!focusNext.current) return;
    document.getElementById(focusNext.current)?.focus();
    focusNext.current = null;
  });

  /** One decision or review at a time. "busy" = another is still being sent. */
  async function send(action: () => Promise<void>): Promise<Problem | null | "busy"> {
    if (sending.current) return "busy";
    sending.current = true;
    setBusy(true);
    let problem: Problem | null = null;
    try {
      await action();
    } catch (e) {
      problem = problemFrom(e);
    }
    // An old version reads the list again, so that the next try names the new one.
    if (!problem || problem.kind === "changed") await load();
    if (!problem) announceDecision();
    sending.current = false;
    setBusy(false);
    return problem;
  }

  async function approveOne(view: ServiceView, doc: ServiceDocument) {
    const { service } = view;
    const id = doc.document_id;
    if (!id) return;
    setProblems((p) => ({ ...p, [service]: undefined }));
    const problem = await send(() => approveDocument(id));
    if (problem === "busy") return;
    if (problem) setProblems((p) => ({ ...p, [service]: problem }));
    else focusNext.current = documentHeading(service, doc.code);
  }

  async function confirm(reason: string): Promise<Problem | null | "busy"> {
    if (!asking) return null;
    const view = list?.services.find((s) => s.service === asking.service);
    if (!view) return null;
    const { kind, doc } = asking;
    const problem = await send(() =>
      kind === "rejectDocument"
        ? rejectDocument(doc!.document_id!, reason.trim())
        : partnerServicesApi.decide(carrierId, view.service, kind, view.version, reason));
    if (problem === null) {
      focusNext.current = kind === "rejectDocument" ? documentHeading(view.service, doc!.code) : serviceHeading(view.service);
      setAsking(null);
    }
    return problem;
  }

  const asked = asking && list?.services.find((s) => s.service === asking.service);

  return (
    <GlassCard padding="none">
      <div className="flex items-center gap-3 border-b border-glass-border px-4 py-4 sm:px-5">
        <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border border-cyan-neon/20 bg-cyan-neon/10">
          <ClipboardCheck size={15} className="text-cyan-neon" aria-hidden />
        </div>
        <div className="min-w-0">
          <h3 className="font-heading text-sm font-semibold text-white">{t("title")}</h3>
          <p className="text-xs text-white/60">{t("subtitle")}</p>
        </div>
      </div>

      {failed && (
        <div role="alert" className="flex flex-wrap items-center gap-3 px-4 py-3 text-sm text-red-signal sm:px-5">
          <span className="min-w-0 flex-1">{t("loadFailed")}</span>
          <button type="button" className={button.plain} onClick={() => void load()}>{t("retry")}</button>
        </div>
      )}
      {!list ? (
        !failed && <p role="status" className="px-5 py-4 text-sm text-white/60">{t("loading")}</p>
      ) : (
        <ServicesList
          carrierId={carrierId}
          list={list}
          drivers={drivers}
          canManage={hasPermission("carriers:manage")}
          canReview={hasPermission("compliance:review")}
          busy={busy}
          today={new Date()}
          problems={problems}
          onRetry={() => void load()}
          onDecide={(kind, view) => setAsking({ kind, service: view.service })}
          onApproveDocument={(view, doc) => void approveOne(view, doc)}
          onRejectDocument={(view, doc) => setAsking({ kind: "rejectDocument", service: view.service, doc })}
        />
      )}

      {asking && asked && list && (
        <DecisionDialog
          asking={asking}
          view={asked}
          carrierId={carrierId}
          partnerActive={list.partner_active}
          enforced={list.enforced}
          drivers={drivers}
          onConfirm={confirm}
          onClose={() => { if (!sending.current) setAsking(null); }}
        />
      )}
    </GlassCard>
  );
}
