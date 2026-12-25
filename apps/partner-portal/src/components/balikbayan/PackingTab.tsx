"use client";
import { GlassCard } from "@/components/ui/glass-card";
import { CurrencySelect } from "@/components/balikbayan/CurrencySelect";
import { fmtCurrency } from "@/lib/data/currencies";
import { seaPrice, withPrice } from "@/lib/rates/prices";
import type { BoxSize, PackingSettings } from "@/lib/api/balikbayan-rates";

interface Props {
  /** Null = no packing is sold. */
  packing: PackingSettings | null;
  boxSizes: BoxSize[];
  defaultCurrency: string;
  editing: boolean;
  onChange: (packing: PackingSettings | null) => void;
}

type Choice = "separate" | "refund" | "taken";

const CHOICES: { value: Choice; label: string; help: string }[] = [
  { value: "separate", label: "Separate price", help: "The customer pays for packing, and later pays the full shipping price." },
  { value: "refund", label: "Part refunded at pickup", help: "An amount per box comes off what the customer pays when the box is collected." },
  { value: "taken", label: "Taken off the shipping price", help: "What the customer paid for the boxes and extras is subtracted when they ship." },
];

/** A saved card says it through its refunds: all zero reads as a separate price. */
function choiceOf(p: PackingSettings): Choice {
  if (p.taken_off_shipping) return "taken";
  const refunding = p.refund_chosen ?? Object.values(p.refunds ?? {}).some((v) => v > 0);
  return refunding ? "refund" : "separate";
}

const input = "w-full min-w-0 rounded-md border border-glass-border bg-glass-100 px-2 py-1.5 text-xs text-white outline-none focus:border-green-signal/40";

export function PackingTab({ packing, boxSizes, defaultCurrency, editing, onChange }: Props) {
  const patch = (next: Partial<PackingSettings>) => packing && onChange({ ...packing, ...next });

  const choice = packing ? choiceOf(packing) : "separate";
  const sold = packing ? boxSizes.filter((s) => seaPrice(packing.box_prices, s.id) !== null) : [];

  return (
    <GlassCard>
      <div className="flex flex-col gap-4">
        <div>
          <h3 className="font-heading text-sm font-semibold text-white">Packing</h3>
          <p className="mt-0.5 text-xs text-white/40">
            Deliver empty boxes first and collect them when the customer is ready. Extras such as tape or bubble wrap
            come from Add-Ons with category Packing, a fixed price and the same currency.
          </p>
        </div>

        {editing ? (
          <label className="flex min-h-11 items-center gap-2 text-sm text-white/80">
            <input
              type="checkbox"
              checked={packing !== null}
              onChange={(e) => onChange(e.target.checked
                ? { currency: defaultCurrency, box_prices: {}, delivery_fee: 0, taken_off_shipping: false }
                : null)}
            />
            Sell packing
          </label>
        ) : (
          <p className="text-sm text-white/80">{packing ? "Packing is sold." : "Packing is not sold."}</p>
        )}

        {packing && (
          <>
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              <label className="block text-xs text-white/60">
                Currency
                {editing ? (
                  <CurrencySelect value={packing.currency} onChange={(currency) => patch({ currency })} className={`${input} mt-1`} />
                ) : (
                  <span className="mt-1 block font-mono text-white">{packing.currency}</span>
                )}
              </label>
              <label className="block text-xs text-white/60">
                Delivery fee
                {editing ? (
                  <input
                    type="number" min={0} step="any"
                    value={packing.delivery_fee || ""}
                    placeholder="0"
                    onChange={(e) => patch({ delivery_fee: Number(e.target.value) || 0 })}
                    className={`${input} mt-1`}
                  />
                ) : (
                  <span className="mt-1 block font-mono text-white">{fmtCurrency(packing.delivery_fee, packing.currency)}</span>
                )}
              </label>
            </div>

            <fieldset>
              <legend className="mb-2 text-xs text-white/60">Price of an empty box (blank = not sold)</legend>
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                {boxSizes.map((s) => {
                  const price = seaPrice(packing.box_prices, s.id);
                  return (
                    <label key={s.id} className="block min-w-0 text-xs text-white/60">
                      {s.name}
                      {editing ? (
                        <input
                          type="number" min={0} step="any"
                          value={packing.box_prices[s.id] ?? ""}
                          onChange={(e) => patch({ box_prices: withPrice(packing.box_prices, s.id, e.target.value) })}
                          className={`${input} mt-1`}
                        />
                      ) : (
                        <span className="mt-1 block font-mono text-white">
                          {price === null ? "Not sold" : fmtCurrency(price, packing.currency)}
                        </span>
                      )}
                    </label>
                  );
                })}
              </div>
            </fieldset>

            <fieldset className="space-y-2" disabled={!editing}>
              <legend className="text-xs text-white/60">How packing is priced</legend>
              {CHOICES.map((c) => (
                <label key={c.label} className="flex min-h-11 items-start gap-2 text-sm text-white/80">
                  <input
                    type="radio"
                    name="packing-pricing"
                    className="mt-0.5 h-4 w-4 shrink-0 !min-h-0"
                    checked={choice === c.value}
                    onChange={() => patch({ taken_off_shipping: c.value === "taken", refund_chosen: c.value === "refund" })}
                  />
                  <span>{c.label}<span className="block text-xs text-white/40">{c.help}</span></span>
                </label>
              ))}
            </fieldset>

            {choice === "refund" && (
              <fieldset>
                <legend className="mb-2 text-xs text-white/60">Refund per box at pickup (blank = no refund)</legend>
                {sold.length === 0 && <p className="text-xs text-white/40">Set a box price first.</p>}
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                  {sold.map((s) => {
                    const refund = packing.refunds?.[s.id];
                    const problem = refund === undefined ? null
                      : refund < 0 ? "Cannot be less than 0."
                      : refund > packing.box_prices[s.id] ? "More than the box price."
                      : null;
                    return (
                      <label key={s.id} className="block min-w-0 text-xs text-white/60">
                        {s.name}
                        {editing ? (
                          <input
                            type="number" min={0} step="any"
                            aria-label={`Refund for ${s.name}`}
                            aria-invalid={problem !== null}
                            value={refund ?? ""}
                            onChange={(e) => patch({ refunds: withPrice(packing.refunds ?? {}, s.id, e.target.value) })}
                            className={`${input} mt-1 ${problem ? "!border-red-400" : ""}`}
                          />
                        ) : (
                          <span className="mt-1 block font-mono text-white">
                            {refund ? fmtCurrency(refund, packing.currency) : "No refund"}
                          </span>
                        )}
                        {problem && <span role="alert" className="mt-1 block text-red-300">{problem}</span>}
                      </label>
                    );
                  })}
                </div>
              </fieldset>
            )}
          </>
        )}
      </div>
    </GlassCard>
  );
}
