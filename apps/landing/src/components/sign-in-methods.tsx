"use client";

import { useEffect, useRef, useState } from "react";
import { getAuth, GoogleAuthProvider, isSignInWithEmailLink, sendSignInLinkToEmail, signInWithEmailLink, signInWithPopup } from "firebase/auth";
import { Loader2, Mail } from "lucide-react";
import { getFirebaseApp } from "@/lib/firebase/client";
import { Alert } from "@/components/auth-card";

const EMAIL_KEY = "emailForSignIn";
const BUTTON = "flex w-full items-center justify-center gap-3 rounded-xl border border-white/[0.08] bg-white/[0.04] px-4 py-3 text-sm font-medium text-white/80 hover:bg-white/[0.08] hover:text-white transition-all duration-200 disabled:opacity-50 focus-visible:outline focus-visible:outline-2 focus-visible:outline-cyan-neon";
const PRIMARY = "rounded-xl bg-cyan-neon px-4 py-3 text-sm font-semibold text-[#050810] disabled:opacity-50 focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-cyan-neon";

interface Props {
  /** The page an emailed link comes back to. It carries the token or company, for another browser. */
  callbackPath: string;
  onIdToken: (idToken: string) => void | Promise<void>;
  busy: boolean;
  /** First word of the buttons. */
  verb?: string;
}

export function SignInMethods({ callbackPath, onIdToken, busy, verb = "Continue" }: Props) {
  const [working, setWorking] = useState(false);
  const [email, setEmail] = useState("");
  const [showEmail, setShowEmail] = useState(false);
  const [sent, setSent] = useState(false);
  const [linkHref, setLinkHref] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const started = useRef(false);
  const disabled = busy || working;

  async function finishLink(address: string, href: string) {
    setWorking(true);
    setError(null);
    try {
      const result = await signInWithEmailLink(getAuth(getFirebaseApp()), address, href);
      window.localStorage.removeItem(EMAIL_KEY);
      // The used link leaves the address bar, so a reload does not try it again.
      window.history.replaceState(null, "", callbackPath);
      setLinkHref(null);
      await onIdToken(await result.user.getIdToken());
    } catch {
      setError("Sign-in did not work. Use the email address the link was sent to, or ask for a new link.");
    } finally {
      setWorking(false);
    }
  }

  useEffect(() => {
    const href = window.location.href;
    if (started.current || !isSignInWithEmailLink(getAuth(getFirebaseApp()), href)) return;
    started.current = true;
    const saved = window.localStorage.getItem(EMAIL_KEY);
    setLinkHref(href);
    if (saved) void finishLink(saved, href);
  // eslint-disable-next-line react-hooks/exhaustive-deps -- once, on arrival
  }, []);

  async function google() {
    setWorking(true);
    setError(null);
    try {
      const provider = new GoogleAuthProvider();
      provider.setCustomParameters({ prompt: "select_account" });
      const result = await signInWithPopup(getAuth(getFirebaseApp()), provider);
      await onIdToken(await result.user.getIdToken());
    } catch (err) {
      const code = (err as { code?: string })?.code;
      if (code !== "auth/popup-closed-by-user" && code !== "auth/cancelled-popup-request") {
        setError("Google sign-in did not work. Try the email link instead.");
      }
    } finally {
      setWorking(false);
    }
  }

  async function sendLink() {
    setWorking(true);
    setError(null);
    try {
      window.localStorage.setItem(EMAIL_KEY, email);
      await sendSignInLinkToEmail(getAuth(getFirebaseApp()), email, {
        url: new URL(callbackPath, window.location.origin).toString(),
        handleCodeInApp: true,
      });
      setSent(true);
    } catch {
      setError("We could not send the link. Check the address and try again.");
    } finally {
      setWorking(false);
    }
  }

  const emailForm = (label: string, action: string, submit: () => void) => (
    <form className="flex flex-col gap-2" onSubmit={(e) => { e.preventDefault(); submit(); }}>
      <label htmlFor="sign-in-email" className="text-sm text-white/60">{label}</label>
      <div className="flex flex-col gap-2 sm:flex-row">
        <input
          id="sign-in-email"
          type="email"
          required
          autoComplete="email"
          value={email}
          onChange={(e) => setEmail(e.target.value)}
          placeholder="you@example.com"
          className="min-w-0 flex-1 rounded-xl border border-white/[0.08] bg-white/[0.04] px-4 py-3 text-sm text-white placeholder:text-white/30 outline-none focus:border-cyan-neon focus-visible:ring-2 focus-visible:ring-cyan-neon/50"
        />
        <button type="submit" disabled={disabled || !email} className={PRIMARY}>
          {working ? <Loader2 className="mx-auto h-4 w-4 animate-spin" aria-label="Working" /> : action}
        </button>
      </div>
    </form>
  );

  return (
    <div className="flex flex-col gap-3">
      {error && <Alert>{error}</Alert>}
      {linkHref ? (
        disabled ? (
          <p role="status" className="text-center text-sm text-white/60">Signing you in...</p>
        ) : (
          <>
            {emailForm("Type the email address the link was sent to.", "Continue", () => void finishLink(email, linkHref))}
            <button type="button" onClick={() => { setLinkHref(null); setError(null); window.history.replaceState(null, "", callbackPath); }} className={BUTTON}>
              Sign in another way
            </button>
          </>
        )
      ) : (
        <>
          <button type="button" onClick={google} disabled={disabled} className={BUTTON}>
            {disabled && <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />}
            {verb} with Google
          </button>
          {sent ? (
            <p role="status" className="rounded-xl border border-green-signal/20 bg-green-signal/5 px-4 py-3 text-center text-sm text-green-signal">
              Check your email and open the link we sent.
            </p>
          ) : showEmail ? (
            emailForm("Your email address", "Send link", () => void sendLink())
          ) : (
            <button type="button" onClick={() => setShowEmail(true)} disabled={disabled} className={BUTTON}>
              <Mail className="h-4 w-4" aria-hidden="true" />
              {verb} with an email link
            </button>
          )}
        </>
      )}
    </div>
  );
}
