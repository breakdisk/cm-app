"use client";
/** One document a service asks for: where it stands, and its upload. */
import { useId, useRef, useState } from "react";
import { useLocale, useTranslations } from "next-intl";
import { NeonBadge, type BadgeVariant } from "@/components/ui/neon-badge";
import { Button, FIELD, FOCUS } from "@/components/store/ui";
import { cn } from "@/lib/design-system/cn";
import {
  ACCEPTED_TYPES, fileProblem, hasEnded, type DocumentState, type ServiceDocument, type UploadInput,
} from "@/lib/api/partner-services";
import type { Outcome } from "./ServiceForm";

/** Codes with a name in the messages; any other uses the server's name. */
const KNOWN = [
  "UAE_PARTNER_TRADE_LICENSE", "UAE_PARTNER_GOODS_INSURANCE", "UAE_PARTNER_TRANSPORT_LICENSE",
  "PH_PARTNER_BUSINESS_REGISTRATION", "PH_PARTNER_GOODS_INSURANCE", "PH_PARTNER_TRANSPORT_LICENSE",
  "PH_PARTNER_FORWARDER_ACCREDITATION",
];

const TONE: Record<DocumentState, BadgeVariant> = {
  missing: "amber", waiting: "cyan", approved: "green", rejected: "red", expired: "red", unknown: "muted",
};

/** Letter spacing and a mono face break the joined letters of Arabic. */
export const BADGE = "rtl:font-sans rtl:text-xs rtl:tracking-normal";

const pad = (n: number) => String(n).padStart(2, "0");
const isoDay = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;

export function useDay() {
  const locale = useLocale();
  const format = new Intl.DateTimeFormat(locale, { day: "numeric", month: "short", year: "numeric", timeZone: "UTC" });
  return (value: string) => {
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : format.format(date);
  };
}

export function useDocumentName() {
  const t = useTranslations("services.documents");
  return (doc: Pick<ServiceDocument, "code" | "name">) => (KNOWN.includes(doc.code) ? t(doc.code) : doc.name);
}

/** The file arrived, but the list that would show it could not be read. */
export function NotRefreshed({ onRetry }: { onRetry: () => void }) {
  const t = useTranslations("services");
  return (
    <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-amber-signal">
      <span className="min-w-0 flex-1">{t("upload.notRefreshed")}</span>
      <Button onClick={onRetry}>{t("retry")}</Button>
    </div>
  );
}

export function DocumentField({ doc, today, busy, uploading, stale, next, onRetry, onUpload }: {
  doc: ServiceDocument;
  today: Date;
  /** Something is running on the page: one change goes at a time. */
  busy: boolean;
  /** The code of the document being uploaded. */
  uploading: string | null;
  /** The list could not be read again, so the state shown may be old. */
  stale?: boolean;
  /** What the person does after an upload, said with "Received". */
  next?: string;
  onRetry?: () => void;
  onUpload: (input: UploadInput) => Promise<Outcome>;
}) {
  const t = useTranslations("services");
  const day = useDay();
  const name = useDocumentName()(doc);
  const id = useId();
  // Takes the keyboard focus when the button that had it goes away.
  const title = useRef<HTMLHeadingElement>(null);
  const [another, setAnother] = useState(false);
  const [file, setFile] = useState<File | null>(null);
  const [number, setNumber] = useState("");
  const [expiry, setExpiry] = useState("");
  const [error, setError] = useState<{ text: string; detail?: string } | null>(null);
  const [received, setReceived] = useState(false);

  const needed = doc.state === "missing" || doc.state === "rejected" || doc.state === "expired";
  const replaceable = doc.state === "waiting" || doc.state === "approved";

  async function upload() {
    if (busy) return;
    const wrong = !file ? "noFile"
      : fileProblem(file) ?? (!number.trim() ? "noNumber"
        : doc.needs_end_date && !(expiry >= isoDay(today)) ? "noEndDate" : null);
    if (wrong || !file) {
      setError({ text: t(`upload.${wrong ?? "noFile"}`) });
      return;
    }
    setError(null);
    setReceived(false);
    const problem = await onUpload({ code: doc.code, number, expiry: doc.needs_end_date ? expiry : null, file });
    if (problem === "busy") return;
    if (problem) {
      setError({ text: t("upload.failed"), detail: problem.kind === "failed" ? problem.detail : undefined });
      return;
    }
    setFile(null);
    setNumber("");
    setExpiry("");
    setAnother(false);
    setReceived(true);
    title.current?.focus();
  }

  return (
    <li className="space-y-3 rounded-lg border border-glass-border p-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h5 ref={title} tabIndex={-1} className={`min-w-0 text-sm font-medium text-white ${FOCUS}`}>{name}</h5>
        <NeonBadge variant={TONE[doc.state]} className={cn(BADGE, doc.state === "unknown" && "text-white/70")}>
          {t(`docState.${doc.state}`)}
        </NeonBadge>
      </div>
      {doc.state === "approved" && doc.expiry_date && (
        <p className="text-xs text-white/60">{t(hasEnded(doc.expiry_date, today) ? "endedOn" : "endsOn", { date: day(doc.expiry_date) })}</p>
      )}
      {doc.state === "rejected" && doc.rejection_reason && (
        <p className="text-sm text-red-signal"><bdi>{doc.rejection_reason}</bdi></p>
      )}
      <p role="status" className={received ? "text-sm text-green-signal" : "sr-only"}>
        {received ? `${t("upload.received")}${next ? ` ${next}` : ""}` : ""}
      </p>
      {received && stale && onRetry && (
        // The button goes while the list is read, so the heading takes the focus first.
        <NotRefreshed onRetry={() => { title.current?.focus(); onRetry(); }} />
      )}

      {replaceable && !another && (
        <Button onClick={() => { setAnother(true); title.current?.focus(); }} aria-label={t("actionFor", { action: t("action.replace"), service: name })}>
          {t("action.replace")}
        </Button>
      )}

      {(needed || (replaceable && another)) && (
        <div className="grid gap-3 sm:grid-cols-2">
          <div className="min-w-0 space-y-1 sm:col-span-2">
            <p id={`${id}-help`} className="text-xs text-white/60">{t("upload.file")}</p>
            <input
              id={`${id}-file`}
              type="file"
              accept={ACCEPTED_TYPES.join(",")}
              aria-describedby={`${id}-help`}
              className="peer sr-only"
              onChange={(e) => { setFile(e.target.files?.[0] ?? null); setError(null); setReceived(false); }}
            />
            <label
              htmlFor={`${id}-file`}
              className="flex min-h-[48px] cursor-pointer items-center rounded-lg border border-dashed border-glass-border-bright bg-canvas-100 px-3 text-sm text-white/80 hover:bg-glass-200 peer-focus-visible:outline peer-focus-visible:outline-2 peer-focus-visible:outline-offset-2 peer-focus-visible:outline-green-signal"
            >
              <span className="min-w-0 break-all">{file ? <bdi>{file.name}</bdi> : t("upload.chooseFile")}</span>
            </label>
          </div>
          <label className="block min-w-0 space-y-1">
            <span className="text-xs text-white/60">{t("upload.number")}</span>
            <input className={FIELD} dir="auto" maxLength={100} value={number} onChange={(e) => setNumber(e.target.value)} />
          </label>
          {doc.needs_end_date && (
            <label className="block min-w-0 space-y-1">
              <span className="text-xs text-white/60">{t("upload.endDate")}</span>
              <input type="date" className={FIELD} min={isoDay(today)} max="9999-12-31" value={expiry} onChange={(e) => setExpiry(e.target.value)} />
            </label>
          )}
          <div className="sm:col-span-2">
            <Button
              onClick={upload}
              aria-disabled={busy}
              className="w-full aria-disabled:cursor-not-allowed aria-disabled:opacity-40 sm:w-auto"
              aria-label={t("actionFor", { action: t(uploading === doc.code ? "upload.uploading" : "action.upload"), service: name })}
            >
              {t(uploading === doc.code ? "upload.uploading" : "action.upload")}
            </Button>
          </div>
        </div>
      )}
      {error && (
        <p role="alert" className="text-sm text-red-signal">
          {error.text} {error.detail && <bdi>{error.detail}</bdi>}
        </p>
      )}
    </li>
  );
}

/** The documents of one country, each with its upload; one upload at a time. */
export function ProofList({ docs, onUpload, ...rest }: Omit<Parameters<typeof DocumentField>[0], "doc" | "uploading"> & {
  docs: ServiceDocument[];
}) {
  const [uploading, setUploading] = useState<string | null>(null);

  async function upload(input: UploadInput) {
    setUploading(input.code);
    const failed = await onUpload(input);
    setUploading(null);
    return failed;
  }

  return (
    <ul className="space-y-2">
      {docs.map((doc) => (
        <DocumentField key={doc.code} doc={doc} uploading={uploading} onUpload={upload} {...rest} />
      ))}
    </ul>
  );
}
