"use client";
/**
 * Import CSV: choose a file, then either see what is wrong with it (nothing is
 * changed) or what it would change. "Review rates" hands the result to the
 * page's edit copy; nothing is saved here.
 */
import { useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Download, Upload, X } from "lucide-react";
import { useDialogA11y } from "@/lib/hooks/use-dialog-a11y";
import type { Problem } from "@/lib/rates/csv";

type Parsed<T> =
  | { ok: true; rates: T; summary: string[] }
  | { ok: false; problems: Problem[] };

interface Props<T> {
  parse: (text: string) => Parsed<T>;
  onTemplate: () => void;
  onReview: (rates: T) => void;
  onClose: () => void;
}

const MAX_BYTES = 2 * 1024 * 1024;
const SHOWN = 50;

const refusal = (message: string) => ({ ok: false as const, problems: [{ line: 1, message }] });

export function ImportRatesDialog<T>({ parse, onTemplate, onReview, onClose }: Props<T>) {
  const ref = useDialogA11y<HTMLDivElement>(true, onClose);
  const [result, setResult] = useState<Parsed<T> | null>(null);
  const [fileName, setFileName] = useState("");
  const latest = useRef(0);

  async function read(file: File) {
    const n = ++latest.current;
    setFileName(file.name);
    setResult(null);
    let next: Parsed<T>;
    if (file.size > MAX_BYTES) {
      next = refusal("This file is over 2 MB.");
    } else {
      try {
        const text = new TextDecoder("utf-8", { fatal: true }).decode(await file.arrayBuffer());
        next = parse(text);
      } catch {
        next = refusal('Could not read the file. Save it as "CSV UTF-8" and try again.');
      }
    }
    if (n === latest.current) setResult(next);
  }

  const button = "flex min-h-11 items-center justify-center gap-1.5 rounded-lg border px-4 text-xs font-medium transition-colors";

  return createPortal(
    <div className="fixed inset-0 z-50 flex items-end justify-center bg-black/70 p-3 backdrop-blur-sm sm:items-center">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby="import-rates-title"
        tabIndex={-1}
        className="glass flex max-h-[90vh] w-full max-w-lg flex-col gap-4 overflow-y-auto bg-[#0d1422] p-5"
      >
        <div className="flex items-center justify-between gap-3">
          <h2 id="import-rates-title" className="font-heading text-base font-bold text-white">Import CSV</h2>
          <button onClick={onClose} aria-label="Close" className="flex h-11 w-11 items-center justify-center text-white/60 hover:text-white">
            <X size={16} />
          </button>
        </div>

        <label className={`${button} cursor-pointer border-cyan-neon/30 bg-cyan-neon/10 text-cyan-neon focus-within:border-cyan-neon`}>
          <Upload size={12} /> Choose file
          <input
            type="file"
            accept=".csv,text/csv"
            className="sr-only"
            onChange={(e) => {
              const file = e.target.files?.[0];
              e.target.value = ""; // so the same file can be chosen again
              if (file) read(file);
            }}
          />
        </label>
        {fileName && <p className="break-all text-xs font-mono text-white/40">{fileName}</p>}

        <div aria-live="polite">
          {result && result.ok === false && (
            <div className="flex flex-col gap-2">
              <p className="text-sm font-semibold text-red-signal">Fix these, then choose the file again. Nothing changed.</p>
              <ul className="max-h-60 overflow-y-auto text-xs font-mono text-white/70">
                {result.problems.slice(0, SHOWN).map((p, i) => (
                  <li key={i} className="break-words py-1">Line {p.line}: {p.message}</li>
                ))}
              </ul>
              {result.problems.length > SHOWN && (
                <p className="text-xs text-white/40">And {result.problems.length - SHOWN} more.</p>
              )}
            </div>
          )}
          {result?.ok && (
            <div className="flex flex-col gap-2">
              <p className="text-sm font-semibold text-white">What will change</p>
              <ul className="text-xs font-mono text-white/70">
                {result.summary.map((line) => <li key={line} className="py-0.5">{line}</li>)}
              </ul>
              <p className="text-xs text-white/50">Nothing is saved until you tap Save.</p>
            </div>
          )}
        </div>

        <div className="flex flex-wrap justify-between gap-2">
          <button onClick={onTemplate} className={`${button} border-glass-border text-white/60 hover:text-white`}>
            <Download size={12} /> Download template
          </button>
          {result?.ok && (
            <button
              onClick={() => { onReview(result.rates); onClose(); }}
              className={`${button} border-green-signal/30 bg-green-surface text-green-signal hover:border-green-signal/60`}
            >
              Review rates
            </button>
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
}
