"use client";
/** "Customer is ready": the box's weight, the pickup day and the receiver, then the price. */
import { useEffect, useRef, useState } from "react";
import { boxOrdersApi } from "@/lib/api/box-orders";
import {
  addressText, buildPriceBody, buildReadyBody, dayProblem, declaredCents, emptyAddress, errorCode, errorText, keyFor,
  latestDay, localDay, money, type BoxOrder, type Price, type ReadyForm,
} from "@/lib/box-orders/view";
import { AddressFields, Field, Modal, Notice, inputClass, primaryClass, quietClass } from "./parts";

export function ReadyDialog({ order, onClose, onSent }: {
  order: BoxOrder;
  onClose: () => void;
  /** The list should be reloaded. */
  onSent: () => void;
}) {
  const [current, setCurrent] = useState(order);
  const open = current.boxes.filter((b) => !b.shipment_id);
  const [form, setForm] = useState<ReadyForm>(() => ({
    boxIds: order.boxes.filter((b) => !b.shipment_id).map((b) => b.id),
    mode: "sea",
    visitOn: "",
    weights: {},
    otherPickup: false,
    pickup: emptyAddress(order.address.country_code),
    recipientName: "",
    recipientPhone: "",
    destination: emptyAddress("PH"),
    description: "",
    declaredValue: "",
  }));
  const set = (patch: Partial<ReadyForm>) => setForm((f) => ({ ...f, ...patch }));
  const originCountry = order.address.country_code;
  const from = form.otherPickup ? form.pickup.country_code : originCountry;

  const priceBody = buildPriceBody(form, originCountry);
  const priceKey = priceBody ? JSON.stringify(priceBody) : "";
  const [quote, setQuote] = useState<{ key: string; price: Price } | null>(null);
  const [priceError, setPriceError] = useState<string | null>(null);
  const [asked, setAsked] = useState(0);
  const price = quote && quote.key === priceKey ? quote.price : null;

  useEffect(() => {
    setPriceError(null);
    if (!priceKey) return;
    let stale = false;
    const timer = setTimeout(async () => {
      try {
        const next = await boxOrdersApi.price(order.id, JSON.parse(priceKey));
        if (!stale) setQuote({ key: priceKey, price: next });
      } catch (e) {
        if (!stale) setPriceError(errorText(e));
      }
    }, 400);
    return () => { stale = true; clearTimeout(timer); };
  }, [priceKey, order.id, asked]);

  const [busy, setBusy] = useState(false);
  const inFlight = useRef(false);
  const key = useRef<{ print: string; key: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [sent, setSent] = useState<string[] | null>(null);
  const complete = !!form.recipientName.trim() && !!form.recipientPhone.trim() && !!form.description.trim();

  async function confirm(e: React.FormEvent) {
    e.preventDefault();
    if (inFlight.current || !priceBody || !price || !complete) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    const request = buildReadyBody(priceBody, form, price.amount_cents);
    try {
      // The price is left out of the key: a repeat of the same booking keeps it.
      const idempotency_key = keyFor(key, { ...request, expected_fee_cents: 0 });
      await boxOrdersApi.ready(order.id, { ...request, idempotency_key });
      onSent();
      const after = await boxOrdersApi.get(order.id).catch(() => null);
      setSent((after?.boxes ?? [])
        .filter((b) => request.box_ids.includes(b.id) && b.tracking_number)
        .map((b) => b.tracking_number as string));
    } catch (err) {
      setError(errorText(err));
      const code = errorCode(err);
      if (code === "PRICE_CHANGED") {
        setQuote(null);
        setAsked((n) => n + 1);
      }
      if (code === "BOX_ALREADY_SENT") {
        onSent();
        const after = await boxOrdersApi.get(order.id).catch(() => null);
        if (after) {
          setCurrent(after);
          set({ boxIds: after.boxes.filter((b) => !b.shipment_id).map((b) => b.id) });
        }
      }
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }

  if (sent) {
    return (
      <Modal title="Shipment created" onClose={onClose}>
        <div role="status" className="space-y-2">
          <Notice tone="green">The pickup is booked.</Notice>
          {sent.length ? (
            <ul className="space-y-1">
              {sent.map((t) => <li key={t} className="break-all font-mono text-sm text-white">Tracking number {t}</li>)}
            </ul>
          ) : (
            <p className="text-xs text-white/60">The tracking number will show on the order.</p>
          )}
        </div>
        <button type="button" onClick={onClose} className={primaryClass}>Done</button>
      </Modal>
    );
  }

  const dayError = form.visitOn ? dayProblem(form.visitOn, from) : null;

  return (
    <Modal title={`Customer is ready: ${current.customer_name}`} onClose={onClose} busy={busy}>
      <form onSubmit={confirm} className="space-y-4">
        <fieldset className="space-y-2" disabled={busy}>
          <legend className="text-sm font-semibold text-white">Boxes to send</legend>
          {open.length === 0 && <p className="text-xs text-white/50">No box is left to send.</p>}
          {open.map((b, i) => (
            <div key={b.id} className="flex flex-wrap items-end gap-3">
              <label className="flex min-h-11 flex-1 items-center gap-2 text-sm text-white/80">
                <input
                  type="checkbox"
                  checked={form.boxIds.includes(b.id)}
                  onChange={(e) => set({
                    boxIds: e.target.checked ? [...form.boxIds, b.id] : form.boxIds.filter((id) => id !== b.id),
                  })}
                />
                Box {i + 1}: {b.size_name}
              </label>
              <div className="w-28">
                <Field
                  label={`Weight of box ${i + 1} (kg)`}
                  inputMode="decimal"
                  value={form.weights[b.id] ?? ""}
                  onChange={(e) => set({ weights: { ...form.weights, [b.id]: e.target.value } })}
                />
              </div>
            </div>
          ))}
        </fieldset>

        <fieldset className="space-y-2" disabled={busy}>
          <legend className="text-sm font-semibold text-white">Pickup</legend>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <label className="block text-xs text-white/60">
              Freight
              <select value={form.mode} onChange={(e) => set({ mode: e.target.value as "sea" | "air" })} className={`${inputClass} mt-1`}>
                <option value="sea" style={{ background: "#0d1422" }}>Sea</option>
                <option value="air" style={{ background: "#0d1422" }}>Air</option>
              </select>
            </label>
            <Field label="Pickup day" type="date" value={form.visitOn} min={localDay(from)} max={latestDay(from)} onChange={(e) => set({ visitOn: e.target.value })} />
          </div>
          {dayError && <Notice>{dayError}</Notice>}
          <p className="break-words text-xs text-white/50">Order address: {addressText(current.address)}</p>
          <label className="flex min-h-11 items-center gap-2 text-sm text-white/80">
            <input type="checkbox" checked={form.otherPickup} onChange={(e) => set({ otherPickup: e.target.checked })} />
            Pick up from another address
          </label>
          {form.otherPickup && <AddressFields value={form.pickup} onChange={(pickup) => set({ pickup })} />}
        </fieldset>

        <fieldset className="space-y-2" disabled={busy}>
          <legend className="text-sm font-semibold text-white">Receiver in the Philippines</legend>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <Field label="Receiver name" value={form.recipientName} onChange={(e) => set({ recipientName: e.target.value })} />
            <Field label="Receiver phone" type="tel" value={form.recipientPhone} onChange={(e) => set({ recipientPhone: e.target.value })} />
          </div>
          <AddressFields value={form.destination} onChange={(destination) => set({ destination })} fixedCountry />
          <Field label="What is inside" value={form.description} maxLength={500} onChange={(e) => set({ description: e.target.value })} />
          <Field
            label="Declared value (PHP), for customs (optional)"
            inputMode="decimal"
            value={form.declaredValue}
            aria-invalid={declaredCents(form.declaredValue) === null}
            onChange={(e) => set({ declaredValue: e.target.value })}
          />
          {declaredCents(form.declaredValue) === null && (
            <Notice>Enter the declared value as a number, for example 1500 or 1500.50.</Notice>
          )}
          <p className="text-xs text-white/50">
            Customs also needs the sender&apos;s passport. If it is not on file, ask the customer to send it in the app.
          </p>
        </fieldset>

        <div aria-live="polite" className="space-y-2">
          <h3 className="text-sm font-semibold text-white">Price</h3>
          {priceError ? (
            <>
              <Notice>{priceError}</Notice>
              <button type="button" onClick={() => setAsked((n) => n + 1)} className={quietClass}>Get the price again</button>
            </>
          ) : price ? (
            <dl className="space-y-1 text-xs text-white/70">
              {price.rows.map((r, i) => (
                <div key={i} className="flex justify-between gap-3">
                  <dt className="min-w-0 break-words">{r.label}{r.note && <span className="text-white/40"> · {r.note}</span>}</dt>
                  <dd className="shrink-0 font-mono">{money(r.amount_cents, price.currency)}</dd>
                </div>
              ))}
              {!!price.tier_discount_cents && (
                <div className="flex justify-between gap-3"><dt>Member discount</dt><dd className="font-mono">{money(-price.tier_discount_cents, price.currency)}</dd></div>
              )}
              <div className="flex justify-between gap-3 border-t border-glass-border pt-1 text-sm font-semibold text-white">
                <dt>Total</dt><dd className="font-mono">{money(price.amount_cents, price.currency)}</dd>
              </div>
              <p className="text-white/40">
                {price.price_held ? "The price from the order still holds." : "Today's price."}
                {price.transit_days ? ` Transit: ${price.transit_days} days.` : ""}
              </p>
            </dl>
          ) : (
            <p className="text-xs text-white/40">
              {priceBody ? "Getting the price…" : "Fill in the weights, pickup day and receiver address to see the price."}
            </p>
          )}
        </div>

        {error && <div role="alert"><Notice>{error}</Notice></div>}

        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" onClick={onClose} disabled={busy} className={quietClass}>Go back</button>
          <button type="submit" disabled={busy || !price || !complete} className={primaryClass}>
            {busy ? "Booking…" : "Confirm and book"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
