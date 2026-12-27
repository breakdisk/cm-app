"use client";

import { useEffect, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { Alert } from "@/components/auth-card";

export type Area = "company" | "platform";

const AREAS: { id: Area; label: string; hint: string }[] = [
  { id: "company",  label: "My company", hint: "Your company's portal" },
  { id: "platform", label: "Platform",   hint: "CargoMarket staff" },
];

interface Props {
  /** Sends the same sign-in again. True when the page is being left. */
  onChoose: (area: Area) => Promise<boolean>;
  onCancel: () => void;
}

/** For someone who works in a company and for CargoMarket: asked at every Google sign-in. */
export function ChooseArea({ onChoose, onCancel }: Props) {
  const [busy, setBusy] = useState<Area | null>(null);
  const [failed, setFailed] = useState(false);
  const heading = useRef<HTMLParagraphElement>(null);
  // The sign-in buttons that held focus are gone.
  useEffect(() => heading.current?.focus(), []);

  async function choose(area: Area) {
    setBusy(area);
    setFailed(false);
    try {
      if (await onChoose(area)) return;
    } catch {
      setFailed(true);
    }
    setBusy(null);
  }

  return (
    <div role="group" aria-labelledby="choose-area" className="flex flex-col gap-3">
      <p ref={heading} id="choose-area" tabIndex={-1} className="text-sm text-white/60 focus:outline-none">Where do you want to go?</p>
      {failed && <Alert>Sign-in did not work. Please try again.</Alert>}
      {AREAS.map((a) => (
        <button
          key={a.id}
          type="button"
          onClick={() => void choose(a.id)}
          disabled={busy !== null}
          className="flex w-full items-center justify-between gap-2 rounded-xl border border-cyan-neon/30 bg-cyan-neon/5 px-4 py-3 text-left hover:bg-cyan-neon/10 disabled:opacity-50 focus-visible:outline focus-visible:outline-2 focus-visible:outline-cyan-neon"
        >
          <span className="min-w-0">
            <span className="block text-sm font-semibold text-white">{a.label}</span>
            <span className="block text-xs text-white/50">{a.hint}</span>
          </span>
          {busy === a.id && <Loader2 className="h-4 w-4 shrink-0 animate-spin text-white" aria-label="Signing in" />}
        </button>
      ))}
      <button type="button" onClick={onCancel} disabled={busy !== null} className="min-h-11 text-xs text-white/50 underline hover:text-white focus-visible:outline focus-visible:outline-2 focus-visible:outline-cyan-neon">
        Use a different account
      </button>
    </div>
  );
}
