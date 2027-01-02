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
  announceDecision, closesBoxes, partnerServicesApi, restingOn,
  type Problem, type ServiceDocument, type ServiceList, type ServiceName, type ServiceView,
} from "@/lib/api/partner-services";
import { DecisionDialog, type Asking } from "./DecisionDialog";
import { documentHeading } from "./DocumentRow";
import { confirmDecision, latestOnly, readAgainLater, sendOnce, type Sender } from "./send";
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
          {row.drivers === undefined ? t("driversLoading")
            : row.drivers === null ? t("driversUnknown")
            : t("drivers", { count: row.drivers })}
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
  const [drivers, setDrivers] = useState<number | null | undefined>(undefined);
  const [asking, setAsking] = useState<Asking | null>(null);
  const [problems, setProblems] = useState<Partial<Record<ServiceName, Problem>>>({});
  const [busy, setBusy] = useState(false);
  // Documents were refused, and the services follow by an event.
  const [settling, setSettling] = useState(false);
  const cancelReread = useRef<() => void>();
  const sending = useRef(false);
  const [startRead] = useState(latestOnly);
  const mounted = useRef(true);
  const focusNext = useRef<string | null>(null);

  // Reads can answer out of order: only the latest one is shown.
  const load = useCallback(async () => {
    const latest = startRead();
    try {
      const next = await partnerServicesApi.list(carrierId);
      if (latest() && mounted.current) {
        setList(next);
        setFailed(false);
      }
      return true;
    } catch {
      if (latest() && mounted.current) setFailed(true);
      return false;
    }
  }, [carrierId, startRead]);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useEffect(() => { void load(); }, [load]);
  useEffect(() => () => cancelReread.current?.(), [carrierId]);
  useEffect(() => {
    partnerServicesApi.activeDrivers(carrierId).then(setDrivers).catch(() => setDrivers(null));
  }, [carrierId]);

  // After the render that shows the newer list: the pressed button may be gone.
  useEffect(() => {
    if (!focusNext.current) return;
    document.getElementById(focusNext.current)?.focus();
    focusNext.current = null;
  });

  const sender: Sender = { lock: sending, setBusy, reload: load, announce: announceDecision };

  async function approveOne(view: ServiceView, doc: ServiceDocument) {
    const { service } = view;
    const id = doc.document_id;
    if (!id) return;
    setProblems((p) => ({ ...p, [service]: undefined }));
    const problem = await sendOnce(sender, () => approveDocument(id));
    if (problem === "busy") return;
    if (problem) setProblems((p) => ({ ...p, [service]: problem }));
    else focusNext.current = documentHeading(service, doc.code);
  }

  async function confirm(reason: string): Promise<Problem | null | "busy"> {
    if (!asking) return null;
    const view = list?.services.find((s) => s.service === asking.service);
    if (!view) return null;
    const { kind, doc } = asking;
    const sendsBack = doc?.state === "approved" && restingOn(list!.services, doc).length > 0;
    const api = { decide: partnerServicesApi.decide, rejectDocument };
    const problem = await confirmDecision(sender, api, {
      carrierId, view, kind, documentId: doc?.document_id, reason,
    });
    if (problem === null) {
      if (sendsBack && mounted.current) {
        setSettling(true);
        cancelReread.current?.();
        cancelReread.current = readAgainLater(() => {
          void load().then(() => {
            if (mounted.current) setSettling(false);
            // The menu count is outside this card.
            announceDecision();
          });
        });
      }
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
      <p role="status" className={settling ? "px-4 py-3 text-sm text-amber-signal sm:px-5" : "sr-only"}>
        {settling ? t("settling") : ""}
      </p>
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
          drivers={drivers ?? null}
          affected={asking.doc ? restingOn(list.services, asking.doc) : []}
          closesBoxes={closesBoxes(list.services, asking.kind, asking.service, asking.doc)}
          onConfirm={confirm}
          onClose={() => { if (!sending.current) setAsking(null); }}
        />
      )}
    </GlassCard>
  );
}
