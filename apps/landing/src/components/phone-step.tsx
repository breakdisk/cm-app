"use client";
/** Sign in with a phone number and the code sent to it. */
import { useEffect, useState, type FormEvent } from "react";
import { Loader2 } from "lucide-react";

import { FIELD, NOTICE, PRIMARY, SECONDARY } from "@/components/order-styles";
import { normalisePhone, sendCode, verifyCode } from "@/lib/customer-session";

const RESEND_SECONDS = 30;

export function PhoneStep({
  tenantSlug,
  currency,
  onDone,
}: {
  tenantSlug: string;
  currency: string;
  onDone: () => void;
}) {
  const [phone, setPhone] = useState("");
  /** The number a code was sent to; null while it is still being typed. */
  const [sentTo, setSentTo] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [wait, setWait] = useState(0);

  useEffect(() => {
    if (wait <= 0) return;
    const t = setTimeout(() => setWait(wait - 1), 1000);
    return () => clearTimeout(t);
  }, [wait]);

  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await work();
    } catch (e) {
      setError(e instanceof Error ? e.message : "That did not work. Please try again.");
    } finally {
      setBusy(false);
    }
  };

  const send = (number: string) =>
    run(async () => {
      await sendCode(number, tenantSlug);
      setSentTo(number);
      setCode("");
      setWait(RESEND_SECONDS);
    });

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!sentTo) {
      const number = normalisePhone(phone, currency);
      if (number) void send(number);
      else setError(`Enter your mobile number, for example ${currency === "PHP" ? "0917 123 4567" : "050 123 4567"}.`);
      return;
    }
    void run(async () => {
      await verifyCode(sentTo, code, tenantSlug);
      onDone();
    });
  };

  return (
    <form onSubmit={submit} noValidate className="space-y-3">
      {sentTo ? (
        <label className="block space-y-2">
          <span className="block text-sm text-white/70">Enter the 6-digit code sent to {sentTo}</span>
          <input
            key="code"
            autoFocus
            value={code}
            onChange={(e) => setCode(e.target.value.replace(/\D/g, "").slice(0, 6))}
            inputMode="numeric"
            autoComplete="one-time-code"
            className={`${FIELD} font-mono tracking-[0.4em]`}
          />
        </label>
      ) : (
        <label className="block space-y-2">
          <span className="block text-sm text-white/70">
            Your mobile number. We text you a code, and the courier can call you.
          </span>
          <input
            key="phone"
            type="tel"
            value={phone}
            onChange={(e) => setPhone(e.target.value)}
            autoComplete="tel"
            className={FIELD}
          />
        </label>
      )}

      {error && (
        <p role="alert" className={NOTICE}>
          {error}
        </p>
      )}

      <button type="submit" disabled={busy || (sentTo !== null && code.length !== 6)} className={PRIMARY}>
        {busy && <Loader2 className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden />}
        {sentTo ? "Confirm code" : "Send me a code"}
      </button>

      {sentTo && (
        <div className="flex flex-wrap gap-2">
          <button type="button" onClick={() => void send(sentTo)} disabled={busy || wait > 0} className={`${SECONDARY} flex-1`}>
            {wait > 0 ? `Send again in ${wait} s` : "Send again"}
          </button>
          <button
            type="button"
            onClick={() => {
              setSentTo(null);
              setError(null);
            }}
            disabled={busy}
            className={`${SECONDARY} flex-1`}
          >
            Change number
          </button>
        </div>
      )}
    </form>
  );
}
