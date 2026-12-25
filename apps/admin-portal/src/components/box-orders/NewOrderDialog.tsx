"use client";
/** An order for a customer who calls: with packing first, or their own box. */
import { useCallback, useEffect, useRef, useState } from "react";
import { boxOrdersApi } from "@/lib/api/box-orders";
import {
  MAX_BOXES, addressProblem, boxTotal, buildCreate, dayProblem, emptyAddress, errorText, keyFor,
  latestDay, localDay, money, originsIn, packingTotalCents, refundLines, backAtPickup,
  type BoxOrder, type OrderSource, type PackingPartner, type PackingSize, type RateCardLike,
} from "@/lib/box-orders/view";
import { AddressFields, Field, Modal, Notice, inputClass, primaryClass, quietClass } from "./parts";

export interface PartnerChoice { id: string; name: string }

const option = { background: "#0d1422" };

export function NewOrderDialog({ currency, loadPartners, onClose, onCreated }: {
  currency: string;
  /** The partners this login may book for. One means it is fixed. */
  loadPartners: () => Promise<PartnerChoice[]>;
  onClose: () => void;
  onCreated: (order: BoxOrder, needsReady: boolean) => void;
}) {
  const [name, setName] = useState("");
  const [phone, setPhone] = useState("");
  const [email, setEmail] = useState("");
  const [address, setAddress] = useState(() => emptyAddress(currency === "AED" ? "AE" : "PH"));
  const [needsBox, setNeedsBox] = useState<boolean | null>(null);
  const [counts, setCounts] = useState<Record<string, number>>({});
  const [qty, setQty] = useState<Record<string, number>>({});
  const [visitOn, setVisitOn] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const inFlight = useRef(false);
  const key = useRef<{ print: string; key: string } | null>(null);

  // With packing: offers for the address.
  const [offers, setOffers] = useState<{ from: string; list: PackingPartner[] } | null>(null);
  const [offerIndex, setOfferIndex] = useState(0);
  // Own box: a partner's saved rates.
  const [partners, setPartners] = useState<PartnerChoice[] | null>(null);
  const [partnerId, setPartnerId] = useState("");
  const [card, setCard] = useState<{ id: string; rates: RateCardLike | null } | null>(null);
  const [originIndex, setOriginIndex] = useState(0);

  const country = address.country_code.trim().toUpperCase();
  const from = `${country}|${address.city.trim()}`;
  const offer = offers && offers.from === from ? offers.list[offerIndex] : undefined;

  const reset = () => { setCounts({}); setQty({}); };

  useEffect(() => {
    if (needsBox !== false) return;
    let stale = false;
    loadPartners()
      .then((list) => {
        if (stale) return;
        setPartners(list);
        if (list.length === 1) setPartnerId(list[0].id);
      })
      .catch((e) => { if (!stale) setError(errorText(e)); });
    return () => { stale = true; };
  }, [needsBox, loadPartners]);

  useEffect(() => {
    setCard(null);
    setOriginIndex(0);
    setCounts({});
    if (needsBox !== false || !partnerId) return;
    let stale = false;
    boxOrdersApi.rateCard(partnerId)
      .then((rates) => { if (!stale) setCard({ id: partnerId, rates }); })
      .catch((e) => { if (!stale) setError(errorText(e)); });
    return () => { stale = true; };
  }, [needsBox, partnerId]);

  const origins = card?.rates ? originsIn(card.rates, currency) : [];
  const origin = origins[originIndex];
  const own: OrderSource | undefined = origin && card?.rates
    ? { carrier_id: card.id, origin_name: origin.origin_name, currency, rate_version: card.rates.version ?? 0 }
    : undefined;
  const source = needsBox ? offer : own;
  const sizes: (PackingSize | { id: string; name: string })[] = (needsBox ? offer?.sizes : origin?.sizes) ?? [];

  const showOffers = useCallback(async () => {
    setError(null);
    setBusy(true);
    try {
      const list = await boxOrdersApi.packingOffers(address);
      setOffers({ from, list });
      setOfferIndex(0);
      setCounts({});
      setQty({});
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  }, [address, from]);

  const total = boxTotal(counts);
  const problem =
    !name.trim() ? "Enter the customer's name."
    : !phone.trim() ? "Enter the customer's phone."
    : addressProblem(address, false)
    ?? (needsBox === null ? "Say whether the customer needs a box."
      : !source ? "Choose the partner and prices."
      : total < 1 ? "Choose at least one box."
      : total > MAX_BOXES ? `At most ${MAX_BOXES} boxes in one order.`
      : needsBox ? dayProblem(visitOn, country)
      : null);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (inFlight.current || problem || !source || needsBox === null) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      const body = buildCreate({ offer: source, hasPacking: needsBox, counts, qty, visitOn, name, phone, email, address });
      let order = await boxOrdersApi.create({ ...body, idempotency_key: keyFor(key, body) });
      if (!order.boxes) order = await boxOrdersApi.get(order.id);
      onCreated(order, !needsBox);
    } catch (err) {
      setError(errorText(err));
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }

  const count = (
    label: string, value: number | undefined, set: (n: number) => void, max: number,
  ) => (
    <input
      type="number" min={0} max={max} step={1} inputMode="numeric" aria-label={label}
      value={value || ""} placeholder="0"
      onChange={(e) => set(Math.min(max, Math.max(0, Math.floor(Number(e.target.value) || 0))))}
      className={`${inputClass} !w-20 shrink-0`}
    />
  );

  return (
    <Modal title="New order for a caller" onClose={onClose} busy={busy}>
      <form onSubmit={submit} className="space-y-4">
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          <Field label="Customer name" value={name} onChange={(e) => setName(e.target.value)} />
          <Field label="Customer phone" type="tel" value={phone} onChange={(e) => setPhone(e.target.value)} />
          <div className="sm:col-span-2"><Field label="Email (optional)" type="email" value={email} onChange={(e) => setEmail(e.target.value)} /></div>
        </div>
        <AddressFields value={address} onChange={setAddress} />

        <fieldset className="space-y-1">
          <legend className="text-sm font-semibold text-white">Do they need a box?</legend>
          {[
            { value: true, label: "Yes, bring them packing" },
            { value: false, label: "No, their box is ready" },
          ].map((o) => (
            <label key={o.label} className="flex min-h-11 items-center gap-2 text-sm text-white/80">
              <input type="radio" name="needs-box" checked={needsBox === o.value} onChange={() => { setNeedsBox(o.value); setError(null); reset(); }} />
              {o.label}
            </label>
          ))}
        </fieldset>

        {needsBox && (
          <>
            <button type="button" onClick={() => void showOffers()} disabled={busy || !!addressProblem(address, false)} className={quietClass}>
              Show packing prices
            </button>
            {offers && offers.from === from && offers.list.length === 0 && (
              <Notice>No partner sells packing for this address.</Notice>
            )}
            {offer && (
              <label className="block text-xs text-white/60">
                Partner and origin
                <select value={offerIndex} onChange={(e) => { setOfferIndex(Number(e.target.value)); reset(); }} className={`${inputClass} mt-1`}>
                  {offers!.list.map((p, i) => (
                    <option key={`${p.carrier_id}|${p.origin_name}`} value={i} style={option}>{p.carrier_name} from {p.origin_name}</option>
                  ))}
                </select>
              </label>
            )}
          </>
        )}

        {needsBox === false && (
          <>
            {partners && partners.length > 1 && (
              <label className="block text-xs text-white/60">
                Partner
                <select value={partnerId} onChange={(e) => setPartnerId(e.target.value)} className={`${inputClass} mt-1`}>
                  <option value="" style={option}>Choose a partner</option>
                  {partners.map((p) => <option key={p.id} value={p.id} style={option}>{p.name}</option>)}
                </select>
              </label>
            )}
            {partners?.length === 0 && <Notice>There is no partner to book with.</Notice>}
            {card && !origins.length && <Notice>This partner has no saved box prices in {currency}.</Notice>}
            {origins.length > 0 && (
              <label className="block text-xs text-white/60">
                Shipping from
                <select value={originIndex} onChange={(e) => { setOriginIndex(Number(e.target.value)); reset(); }} className={`${inputClass} mt-1`}>
                  {origins.map((o, i) => <option key={o.origin_name} value={i} style={option}>{o.origin_name}</option>)}
                </select>
              </label>
            )}
          </>
        )}

        {source && needsBox !== null && (
          <fieldset className="space-y-2">
            <legend className="text-sm font-semibold text-white">Boxes</legend>
            {sizes.map((s) => (
              <div key={s.id} className="flex items-center justify-between gap-3">
                <span className="min-w-0 break-words text-sm text-white/80">
                  {s.name}
                  {"box_cents" in s && (
                    <span className="block text-xs text-white/40">
                      Empty box {money(s.box_cents, currency)}, shipping from {money(s.shipping_from_cents, currency)}
                      {!offer?.taken_off_shipping && !!s.refund_cents && `, ${backAtPickup(s.refund_cents, currency)}`}
                    </span>
                  )}
                </span>
                {count(`Number of ${s.name} boxes`, counts[s.id], (n) => setCounts((c) => ({ ...c, [s.id]: n })), MAX_BOXES)}
              </div>
            ))}
          </fieldset>
        )}

        {needsBox && offer && offer.extras.length > 0 && (
          <fieldset className="space-y-2">
            <legend className="text-sm font-semibold text-white">Extras</legend>
            {offer.extras.map((x) => (
              <div key={x.id} className="flex items-center justify-between gap-3">
                <span className="min-w-0 break-words text-sm text-white/80">
                  {x.name}<span className="block text-xs text-white/40">{money(x.unit_cents, offer.currency)} each</span>
                </span>
                {count(`Number of ${x.name}`, qty[x.id], (n) => setQty((q) => ({ ...q, [x.id]: n })), 100)}
              </div>
            ))}
          </fieldset>
        )}

        {needsBox && offer && (
          <>
            <Field label="Delivery day for the packing" type="date" value={visitOn} min={localDay(country)} max={latestDay(country)} onChange={(e) => setVisitOn(e.target.value)} />
            <div className="space-y-1">
              <div className="flex justify-between gap-3 text-xs text-white/60">
                <span>Delivery fee</span><span className="font-mono">{money(offer.delivery_fee_cents, offer.currency)}</span>
              </div>
              <div className="flex justify-between gap-3 text-sm font-semibold text-white">
                <span>To pay for packing</span>
                <span className="font-mono">{money(total ? packingTotalCents(offer, counts, qty) : 0, offer.currency)}</span>
              </div>
              {refundLines(offer, counts).length ? (
                refundLines(offer, counts).map((line) => <p key={line} className="text-xs text-white/40">{line}</p>)
              ) : (
                <p className="text-xs text-white/40">
                  {offer.taken_off_shipping ? "This amount is taken off the shipping price." : "Shipping is paid separately, when the box is collected."}
                </p>
              )}
            </div>
          </>
        )}

        {needsBox === false && own && (
          <p className="text-xs text-white/50">Next you choose the pickup day and the receiver, and see the price.</p>
        )}

        {error && <div role="alert"><Notice>{error}</Notice></div>}
        {problem && <p className="text-xs text-white/50">{problem}</p>}

        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" onClick={onClose} disabled={busy} className={quietClass}>Go back</button>
          <button type="submit" disabled={busy || !!problem} className={primaryClass}>
            {busy ? "Working…" : needsBox === false ? "Continue" : "Create order"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
