"use client";

import { useState } from "react";
import { GlassCard } from "@/components/ui/glass-card";
import { identityApi, type Me } from "@/lib/api/identity";
import { phoneStep, plainError } from "@/lib/profile-phone";

const FIELDS = [
  { key: "first_name", label: "First name", type: "text", autoComplete: "given-name" },
  { key: "last_name", label: "Last name", type: "text", autoComplete: "family-name" },
  { key: "phone_number", label: "Phone", type: "tel", autoComplete: "tel" },
] as const;

const INPUT =
  "w-full min-h-[44px] rounded-lg border border-white/10 bg-white/[0.03] px-3 py-2 text-sm text-white placeholder-white/25 outline-none focus:border-cyan-neon/40";
const PRIMARY =
  "min-h-[44px] px-4 py-2 text-sm font-semibold text-black bg-[#00FF88] rounded-lg disabled:opacity-40";
const SECONDARY =
  "min-h-[44px] px-4 py-2 text-sm text-white/60 border border-white/10 rounded-lg disabled:opacity-40";
const LABEL = "text-xs text-white/60 uppercase tracking-widest font-mono";

const formOf = (me: Me) => ({
  first_name: me.first_name,
  last_name: me.last_name,
  phone_number: me.phone_number ?? "",
});

/** The signed-in user's own details. A new phone number is saved with the code texted to it. */
export function ProfileCard({ me, onChange }: { me: Me; onChange: (me: Me) => void }) {
  const [step, setStep] = useState<"view" | "edit" | "code">("view");
  const [form, setForm] = useState(formOf(me));
  const [sentTo, setSentTo] = useState("");
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  function leave(next: Me = me) {
    setForm(formOf(next));
    setCode("");
    setError(null);
    setNotice(null);
    setStep("view");
  }

  async function run(work: () => Promise<void>, fallback: string) {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await work();
    } catch (e) {
      setError(plainError(e, fallback));
    } finally {
      setBusy(false);
    }
  }

  async function save(phone: { phone_number?: string; phone_code?: string }) {
    const updated = await identityApi.updateMe({
      first_name: form.first_name || undefined,
      last_name: form.last_name || undefined,
      ...phone,
    });
    onChange(updated);
    leave(updated);
  }

  async function sendCode(phone: string) {
    setSentTo(await identityApi.sendPhoneCode(phone));
    setCode("");
    setStep("code");
  }

  function submitEdit() {
    void run(async () => {
      const next = phoneStep(me.phone_number, form.phone_number);
      if (next === "code") return sendCode(form.phone_number);
      return save(next === "remove" ? { phone_number: "" } : {});
    }, "Save failed");
  }

  const rows = [
    { label: "Name", value: `${me.first_name} ${me.last_name}` },
    { label: "Email", value: me.email },
    { label: "Phone", value: me.phone_number ?? "—" },
    { label: "Roles", value: me.roles.join(", ") },
    { label: "User ID", value: me.id, mono: true },
  ];
  const unconfirmed = me.phone_number !== null && me.phone_confirmed === false;

  return (
    <GlassCard title="Your Profile">
      {error && <p role="alert" className="text-xs text-red-400 font-mono mb-4">{error}</p>}

      {step === "edit" && (
        <form className="space-y-4" onSubmit={(e) => { e.preventDefault(); submitEdit(); }}>
          {FIELDS.map(({ key, label, type, autoComplete }) => (
            <div key={key} className="space-y-1">
              <label htmlFor={`profile-${key}`} className={LABEL}>{label}</label>
              <input
                id={`profile-${key}`}
                type={type}
                autoComplete={autoComplete}
                value={form[key]}
                onChange={(e) => setForm((f) => ({ ...f, [key]: e.target.value }))}
                aria-describedby={key === "phone_number" ? "profile-phone-hint" : undefined}
                className={INPUT}
              />
            </div>
          ))}
          <p id="profile-phone-hint" className="text-xs text-white/60">
            Include the country code. We text a code to a new number. Leave it empty to remove your number.
          </p>
          <div className="flex flex-wrap gap-3 pt-2">
            <button type="submit" disabled={busy} className={PRIMARY}>{busy ? "Saving…" : "Save"}</button>
            <button type="button" disabled={busy} onClick={() => leave()} className={SECONDARY}>Cancel</button>
          </div>
        </form>
      )}

      {step === "code" && (
        <form
          className="space-y-4"
          onSubmit={(e) => {
            e.preventDefault();
            void run(() => save({ phone_number: sentTo, phone_code: code }), "Save failed");
          }}
        >
          <p className="text-sm text-white/80">
            We sent a code to <span className="font-mono whitespace-nowrap">{sentTo}</span>. If it does not arrive in a
            few minutes, check the number or try again later. Your profile stays as it is until you enter the code.
          </p>
          <div className="space-y-1">
            <label htmlFor="profile-code" className={LABEL}>6-digit code</label>
            <input
              id="profile-code"
              inputMode="numeric"
              autoComplete="one-time-code"
              maxLength={6}
              autoFocus
              value={code}
              onChange={(e) => setCode(e.target.value.replace(/\D/g, ""))}
              className={`${INPUT} font-mono tracking-[0.4em]`}
            />
          </div>
          {notice && <p role="status" className="text-xs text-[#00FF88]">{notice}</p>}
          <div className="flex flex-wrap gap-3 pt-2">
            <button type="submit" disabled={busy || code.length !== 6} className={PRIMARY}>Confirm</button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void run(async () => { await sendCode(sentTo); setNotice("New code sent."); }, "Could not send a code")}
              className={SECONDARY}
            >
              Send again
            </button>
            <button type="button" disabled={busy} onClick={() => leave()} className={SECONDARY}>Cancel</button>
          </div>
        </form>
      )}

      {step === "view" && (
        <div className="space-y-4">
          {rows.map((row) => (
            <div key={row.label} className="flex justify-between items-center gap-4 py-2 border-b border-white/[0.06]">
              <span className={LABEL}>{row.label}</span>
              <span className={`min-w-0 break-words text-right text-sm font-medium ${row.mono ? "font-mono text-[#00FF88]" : "text-white"}`}>
                {row.value}
              </span>
            </div>
          ))}
          {unconfirmed && <p className="text-xs text-[#FFAB00]">Your phone number is not confirmed yet.</p>}
          <div className="flex flex-wrap gap-3 pt-2">
            <button
              type="button"
              onClick={() => setStep("edit")}
              className="min-h-[44px] px-4 py-2 text-sm font-medium text-[#00E5FF] border border-[#00E5FF]/20 rounded-lg hover:bg-[#00E5FF]/5"
            >
              Edit Profile
            </button>
            {unconfirmed && (
              <button
                type="button"
                disabled={busy}
                onClick={() => void run(() => sendCode(me.phone_number ?? ""), "Could not send a code")}
                className={SECONDARY}
              >
                Confirm number
              </button>
            )}
          </div>
        </div>
      )}
    </GlassCard>
  );
}
