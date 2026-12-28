"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { Alert } from "@/components/auth-card";
import {
  applicationView,
  readCompany,
  sendApplication,
  signInPath,
  type ApplicationFields,
  type ApplicationView,
  type Company,
} from "@/lib/application";
import { signInSentence } from "@/lib/invitations";
import type { Portal } from "@/lib/return-path";

export interface Application {
  company: Company | null;
  /** Null until the company has been read. */
  view: ApplicationView | null;
  busy: boolean;
  failed: boolean;
  /** A check has been answered, and nothing changed. */
  checked: boolean;
  /** The application went in from this page. */
  sent: boolean;
  /** Sends the form. Answers the sentence to show under it, if it was not sent. */
  send: (fields: ApplicationFields) => Promise<string | null>;
  read: (renew: boolean) => Promise<void>;
}

/** The company's application as stored. An open company is sent to its portal. */
export function useApplication(portal: Portal): Application {
  const [company, setCompany] = useState<Company | null>(null);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const [checked, setChecked] = useState(false);
  const [sent, setSent] = useState(false);
  // State alone lets two quick clicks both through.
  const running = useRef(false);

  const read = useCallback(async (renew: boolean) => {
    if (running.current) return;
    running.current = true;
    setBusy(true);
    setFailed(false);
    setChecked(false);
    const out = await readCompany(renew);
    // A full load, and stay busy: the page is being left.
    if (out.kind === "signed_out") return window.location.assign(signInPath(portal, out.ended));
    if (out.kind === "company" && applicationView(out.company.standing) === "open") {
      return window.location.assign(`/${portal}`);
    }
    if (out.kind === "company") {
      setCompany(out.company);
      setChecked(renew);
    } else {
      setFailed(true);
    }
    running.current = false;
    setBusy(false);
  }, [portal]);

  useEffect(() => { void read(false); }, [read]);

  // Back can restore this page as it was left: busy, with nothing running.
  useEffect(() => {
    const restored = (event: PageTransitionEvent) => {
      if (!event.persisted) return;
      running.current = false;
      setBusy(false);
      void read(false);
    };
    window.addEventListener("pageshow", restored);
    return () => window.removeEventListener("pageshow", restored);
  }, [read]);

  const send = useCallback(async (fields: ApplicationFields) => {
    const out = await sendApplication(fields);
    if (out.kind === "refused") return out.sentence;
    if (out.kind === "signed_out") {
      window.location.assign(signInPath(portal, out.ended));
    } else if (out.kind === "portal" || (out.kind === "company" && applicationView(out.company.standing) === "open")) {
      window.location.assign(`/${portal}`);
    } else {
      setSent(true);
      setChecked(false);
      setFailed(out.kind === "unread");
      if (out.kind === "company") setCompany(out.company);
      else if (out.kind === "unread") setCompany(null);
      else setCompany({ name: fields.business_name, currency: fields.currency, region: fields.region, standing: { state: "under_review" } });
    }
    return null;
  }, [portal]);

  const view = company && applicationView(company.standing);
  useHeadingFocus(view ?? (failed ? "failed" : null));

  return { company, view, busy, failed, checked, sent, send, read };
}

export const HEADING_ID = "application-heading";

/** When one view replaces another, the new heading takes focus. Not on first load. */
function useHeadingFocus(shown: string | null) {
  const last = useRef<string | null>(null);
  useEffect(() => {
    if (!shown) return;
    if (last.current && last.current !== shown) document.getElementById(HEADING_ID)?.focus();
    last.current = shown;
  }, [shown]);
}

const heading = "text-2xl font-bold text-white mb-2 font-heading focus:outline-none";

const button =
  "flex w-full min-h-11 items-center justify-center gap-2 rounded-xl bg-cyan-neon px-4 py-3 text-sm font-semibold text-[#050810] hover:shadow-glow-cyan transition-all duration-200 disabled:opacity-50 focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-cyan-neon";

/** Shown in place of the form: loading, waiting for an answer, or closed. */
export function ApplicationState({ view, busy, failed, checked, sent, read }: Application) {
  const waiting = view === "waiting";
  return (
    <div className="rounded-2xl border border-white/[0.08] bg-white/[0.03] backdrop-blur-xl p-6 sm:p-8 shadow-glass-lg break-words">
      {view === null && !failed && (
        <p role="status" className="flex items-center justify-center gap-2 text-sm text-white/60">
          <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" /> Loading your application
        </p>
      )}
      {view === null && failed && <h1 id={HEADING_ID} tabIndex={-1} className={heading}>Your application</h1>}
      {failed && (
        <Alert>
          {waiting ? "We could not check. Please try again."
            : sent ? "Your application was sent, but we could not load its state."
            : "We could not load your application."}
        </Alert>
      )}

      {waiting && (
        <>
          <h1 id={HEADING_ID} tabIndex={-1} className={heading}>Under review</h1>
          <p className="text-sm text-white/60 mb-6">
            Your application is being reviewed. You can sign in here at any time to see the answer.
          </p>
        </>
      )}
      {view === "closed" && (
        <>
          <h1 id={HEADING_ID} tabIndex={-1} className={heading}>Account closed</h1>
          <p className="text-sm text-white/70">{signInSentence(403, "COMPANY_CLOSED")}</p>
        </>
      )}

      {(waiting || (view === null && failed)) && (
        <button type="button" onClick={() => void read(waiting)} disabled={busy} className={button}>
          {busy && <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />}
          {waiting ? "Check again" : "Try again"}
        </button>
      )}
      <p role="status" className="mt-3 text-center text-xs text-white/50">
        {waiting && checked ? "Checked just now. No answer yet." : ""}
      </p>

      <button type="submit" form="signout-form" className="mt-2 block w-full min-h-10 text-xs text-white/50 underline hover:text-white">
        Sign out
      </button>
    </div>
  );
}
