"use client";
/** One document a service rests on: where it stands, its file, and the review of it. */
import { useEffect, useRef, useState } from "react";
import { useTranslations } from "next-intl";
import { NeonBadge } from "@/components/ui/neon-badge";
import { button } from "@/components/dialog";
import { cn } from "@/lib/design-system/cn";
import { fetchDocumentBlobUrl } from "@/lib/api/compliance";
import { hasEnded, type ServiceDocument } from "@/lib/api/partner-services";
import { DOCUMENT_TONE, FOCUS, OFF, badgeClass, useDay, useDocumentName } from "./shared";

export const documentHeading = (service: string, code: string) => `document-${service}-${code}`;

interface FileView {
  /** The upload this was read for. */
  id?: string | null;
  url?: string;
  loading?: boolean;
  failed?: boolean;
  notImage?: boolean;
}

/** What may be shown under this upload: never another one's file. */
export const fileFor = (view: FileView, documentId: string | null): FileView =>
  view.id === documentId ? view : {};

export function DocumentRow({ id, doc, today, canReview, busy, onApprove, onReject }: {
  id: string;
  doc: ServiceDocument;
  today: Date;
  /** compliance:review: to see the file and decide on it. */
  canReview: boolean;
  busy: boolean;
  onApprove: () => void;
  onReject: () => void;
}) {
  const t = useTranslations("partnerServices");
  const day = useDay();
  const name = useDocumentName()(doc);
  const [held, setView] = useState<FileView>({});
  const view = fileFor(held, doc.document_id);
  const current = useRef(doc.document_id);
  current.current = doc.document_id;
  const mounted = useRef(true);
  const opener = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  // Released when it is closed, replaced or the row goes away.
  useEffect(() => {
    const url = held.url;
    return url ? () => URL.revokeObjectURL(url) : undefined;
  }, [held.url]);

  // A new upload is another document: the one shown is no longer it.
  useEffect(() => setView({}), [doc.document_id]);

  // On a press only: the server records every time a file is read.
  async function open() {
    const id = doc.document_id;
    if (view.loading || !id) return;
    setView({ id, loading: true });
    try {
      const url = await fetchDocumentBlobUrl(id);
      // Another upload may have taken its place while this one was being read.
      if (mounted.current && current.current === id) setView({ id, url });
      else URL.revokeObjectURL(url);
    } catch {
      if (mounted.current && current.current === id) setView({ id, failed: true });
    }
  }

  function close() {
    setView({});
    opener.current?.focus();
  }

  const label = (action: string) => t("actionFor", { action, service: name });
  const reviewable = doc.state === "waiting" || doc.state === "approved";

  return (
    <li className="rounded-lg border border-glass-border bg-glass-100 p-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h5 id={id} tabIndex={-1} className={cn("min-w-0 flex-1 break-words text-sm font-medium text-white", FOCUS)}>{name}</h5>
        <NeonBadge variant={DOCUMENT_TONE[doc.state]} className={badgeClass(DOCUMENT_TONE[doc.state])}>
          {t(`docState.${doc.state}`)}
        </NeonBadge>
      </div>
      {doc.expiry_date && <p className="mt-1 text-xs text-white/60">{t(hasEnded(doc.expiry_date, today) ? "document.ended" : "document.ends", { date: day(doc.expiry_date) })}</p>}
      {doc.needs_end_date && !doc.expiry_date && doc.document_id && (
        <p className="mt-1 text-xs text-amber-signal">{t("document.noEnd")}</p>
      )}
      {doc.rejection_reason && (
        <p className="mt-1 break-words text-xs text-red-signal">
          {t("document.refused")} <bdi>{doc.rejection_reason}</bdi>
        </p>
      )}

      {canReview && doc.document_id && (
        <div className="mt-2 flex flex-wrap gap-2">
          <button ref={opener} type="button" className={cn(button.plain, OFF)} aria-disabled={view.loading}
            aria-label={label(t("document.open"))} onClick={() => void open()}>
            {view.loading ? t("document.loading") : t("document.open")}
          </button>
          {doc.state === "waiting" && (
            <button type="button" className={cn(button.primary, OFF)} aria-disabled={busy}
              aria-label={label(t("document.approve"))} onClick={() => { if (!busy) onApprove(); }}>
              {t("document.approve")}
            </button>
          )}
          {reviewable && (
            <button type="button" className={cn(button.danger, OFF)} aria-disabled={busy}
              aria-label={label(t("document.reject"))} onClick={() => { if (!busy) onReject(); }}>
              {t("document.reject")}
            </button>
          )}
        </div>
      )}

      {view.failed && <p role="alert" className="mt-2 text-xs text-red-signal">{t("document.openFailed")}</p>}
      {view.url && (
        <div className="mt-3 space-y-2">
          {view.notImage ? (
            // A PDF, most likely: found by trying, there is no type to read first.
            <a href={view.url} target="_blank" rel="noreferrer" className={cn(button.plain, "inline-flex")}>
              {t("document.openFile")}
            </a>
          ) : (
            /* eslint-disable-next-line @next/next/no-img-element */
            <img src={view.url} alt={name} onError={() => setView((v) => ({ ...v, notImage: true }))}
              className="max-h-96 w-full rounded-lg border border-glass-border bg-black/30 object-contain" />
          )}
          <button type="button" className={button.plain} aria-label={label(t("document.close"))} onClick={close}>
            {t("document.close")}
          </button>
        </div>
      )}
    </li>
  );
}
