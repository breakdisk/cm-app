"use client";
/** A new invitation's link and a ready message, with copy buttons. */
import { useState } from "react";
import { button, field } from "@/components/dialog";

export function CopyButton({
  text, label, className, autoFocus,
  copiedLabel = "Copied", failedLabel = "Could not copy. Select the text and copy it.",
}: {
  text: string;
  label: string;
  className?: string;
  autoFocus?: boolean;
  copiedLabel?: string;
  failedLabel?: string;
}) {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
      setState("copied");
    } catch {
      setState("failed");
    }
  }
  return (
    <>
      <button type="button" autoFocus={autoFocus} className={className ?? button.primary} onClick={() => void copy()}>
        {label}
      </button>
      <span role="status" className="text-xs text-white/60">
        {state === "copied" ? copiedLabel : state === "failed" ? failedLabel : ""}
      </span>
    </>
  );
}

export function InviteLink({ link, message, onDone }: { link: string; message: string; onDone: () => void }) {
  return (
    <div className="space-y-4 text-sm text-white/70">
      <p>
        This link is shown only now. Copy it and send it. If you lose it, press &ldquo;Send again&rdquo; to make a
        new one. The old link then stops working.
      </p>
      <label className="block text-xs font-medium text-white/60">
        Link
        <input className={field} readOnly value={link} dir="ltr" onFocus={(e) => e.target.select()} />
      </label>
      <div className="flex flex-wrap items-center gap-2">
        <CopyButton text={link} label="Copy link" autoFocus />
      </div>
      <label className="block text-xs font-medium text-white/60">
        Message for WhatsApp
        <textarea className={`${field} py-2`} readOnly rows={5} value={message} onFocus={(e) => e.target.select()} />
      </label>
      <div className="flex flex-wrap items-center gap-2">
        <CopyButton text={message} label="Copy message" />
      </div>
      <div className="flex justify-end">
        <button type="button" className={button.plain} onClick={onDone}>Done</button>
      </div>
    </div>
  );
}
