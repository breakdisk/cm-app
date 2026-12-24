/**
 * Choose a dish's options and quantity before it goes in the basket.
 *
 * A native modal `<dialog>`: the browser supplies the focus trap, Escape, the
 * inert page behind it and the return of focus to the button that opened it.
 */
import { useLayoutEffect, useRef, useState } from "react";
import { Loader2, Minus, Plus, X } from "lucide-react";

import type { MenuItem } from "@/components/menu-list";
import { money } from "@/lib/money";
import {
  chosenIn,
  clashingLine,
  groupRule,
  toggleOption,
  unitCents,
  unmetGroups,
  type SelectedModifier,
} from "@/lib/modifiers";

const signed = (cents: number, currency: string) =>
  `${cents > 0 ? "+" : "−"}${money(Math.abs(cents), currency)}`;

const STEP =
  "flex h-11 w-11 items-center justify-center rounded-lg border border-white/15 bg-white/5 text-white disabled:opacity-30";

export function ChoiceSheet({
  item,
  currency,
  lines,
  vendorId,
  busy,
  error,
  onAdd,
  onClose,
}: {
  item: MenuItem;
  currency: string;
  /** What the basket holds, to catch a clash before it is sent. */
  lines: { item_id: string; vendor_id: string; modifiers: SelectedModifier[] }[];
  vendorId: string;
  busy: boolean;
  error: string | null;
  onAdd: (qty: number, optionIds: string[]) => void;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [chosen, setChosen] = useState<string[]>([]);
  const [qty, setQty] = useState(1);

  // A layout effect, so close() runs while the dialog is still in the document:
  // that is what hands focus back to the button that opened it.
  useLayoutEffect(() => {
    const dialog = ref.current;
    dialog?.showModal();
    return () => dialog?.close();
  }, []);

  const groups = item.modifiers ?? [];
  const unmet = unmetGroups(groups, chosen);
  const clash =
    unmet.length === 0 ? clashingLine(lines, vendorId, item.item_id, chosen) : undefined;
  const hint = clash
    ? "Your basket already has this dish with different choices. Order or remove that one first."
    : unmet.length > 0
      ? `Still to choose: ${unmet.map((g) => g.name).join(", ")}`
      : null;

  return (
    <dialog
      ref={ref}
      aria-labelledby="choice-title"
      // Escape: let React unmount it, rather than leave state saying it is open.
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      className="mx-auto mb-0 !mt-auto w-full max-w-lg rounded-t-2xl border border-white/10 bg-[#0b1020] p-0 text-white backdrop:bg-black/70"
    >
      <div className="flex max-h-[85vh] flex-col">
        <header className="flex items-start gap-3 border-b border-white/10 p-4">
          <div className="min-w-0 flex-1">
            <h2 id="choice-title" className="break-words font-heading text-lg font-semibold">
              {item.name}
            </h2>
            <p className="text-sm text-white/60">{money(item.price_cents, currency)}</p>
          </div>
          <button type="button" onClick={onClose} aria-label="Close" className={STEP}>
            <X className="h-5 w-5" aria-hidden />
          </button>
        </header>

        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-4">
          {groups.map((g) => {
            const radio = g.min_select === 1 && g.max_select === 1;
            const full = g.max_select > 1 && chosenIn(g, chosen) >= g.max_select;
            return (
              <fieldset key={g.id} className="space-y-2">
                <legend className="mb-2">
                  <span className="block break-words text-sm font-semibold">{g.name}</span>
                  <span className="block text-xs text-white/60">{groupRule(g)}</span>
                </legend>
                {g.options.map((o) => {
                  const on = chosen.includes(o.id);
                  return (
                    <label
                      key={o.id}
                      className={`flex min-h-11 items-center gap-3 rounded-xl border px-3 py-2 text-sm ${
                        on ? "border-cyan-400/60 bg-cyan-400/10" : "border-white/10 bg-white/[0.03]"
                      } ${full && !on ? "opacity-40" : ""}`}
                    >
                      <input
                        type={radio ? "radio" : "checkbox"}
                        name={g.id}
                        checked={on}
                        disabled={full && !on}
                        onChange={() => setChosen((prev) => toggleOption(g, prev, o.id))}
                        className="h-5 w-5 shrink-0 accent-cyan-400"
                      />
                      <span className="min-w-0 flex-1 break-words">{o.name}</span>
                      {o.price_delta_cents !== 0 && (
                        <span className="shrink-0 text-white/60">{signed(o.price_delta_cents, currency)}</span>
                      )}
                    </label>
                  );
                })}
              </fieldset>
            );
          })}
        </div>

        <footer className="space-y-3 border-t border-white/10 p-4">
          {error && (
            <p role="alert" className="text-sm text-amber-300">
              {error}
            </p>
          )}
          {/* Always present: it keeps the options from jumping under a finger
              when the last required choice is made, and is announced on change. */}
          <p id="choice-hint" role="status" className="min-h-4 break-words text-xs text-white/60">
            {hint}
          </p>
          <div className="flex items-center gap-3">
            <div role="group" aria-label="Quantity" className="flex items-center gap-2">
              <button
                type="button"
                onClick={() => setQty(qty - 1)}
                disabled={qty <= 1}
                aria-label="One fewer"
                className={STEP}
              >
                <Minus className="h-4 w-4" aria-hidden />
              </button>
              <span aria-live="polite" className="w-6 text-center text-sm font-semibold">
                {qty}
              </span>
              <button
                type="button"
                onClick={() => setQty(qty + 1)}
                aria-label="One more"
                className={STEP}
              >
                <Plus className="h-4 w-4" aria-hidden />
              </button>
            </div>
            <button
              type="button"
              onClick={() => onAdd(qty, chosen)}
              disabled={busy || hint !== null}
              aria-describedby={hint ? "choice-hint" : undefined}
              className="flex min-h-11 min-w-0 flex-1 items-center justify-center gap-2 rounded-xl bg-cyan-400 px-3 font-semibold text-[#050810] disabled:opacity-40"
            >
              {busy && <Loader2 className="h-4 w-4 animate-spin" aria-hidden />}
              Add · {money(unitCents(item, chosen) * qty, currency)}
            </button>
          </div>
        </footer>
      </div>
    </dialog>
  );
}
