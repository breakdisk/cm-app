"use client";
/**
 * Basket, phone, address: the three steps of an order, in one native modal
 * `<dialog>` for the same reasons as `choice-sheet.tsx`.
 */
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ChevronLeft, Minus, Plus, X } from "lucide-react";

import { AddressStep, type Delivery } from "@/components/address-step";
import { ICON, NOTICE, PRIMARY } from "@/components/order-styles";
import { PhoneStep } from "@/components/phone-step";
import { cartCents, setQty, type CartLine } from "@/lib/cart";
import { isSignedIn } from "@/lib/customer-session";
import type { Point } from "@/lib/distance";
import { money } from "@/lib/money";
import { placeOrder } from "@/lib/place-order";
import { rememberStore } from "@/lib/store-memo";

export interface OrderStore {
  vendor_id: string;
  tenant_slug: string;
  /** The slug or domain this page was opened by. */
  handle: string;
  point: Point | null;
}

type Step = "basket" | "phone" | "address";

const TITLES: Record<Step, string> = { basket: "Your order", phone: "Your phone", address: "Delivery address" };

export function CheckoutSheet({
  store,
  currency,
  feeCents,
  maxKm,
  cart,
  onCart,
  delivery,
  onDelivery,
  onClose,
}: {
  store: OrderStore;
  currency: string;
  feeCents: number;
  maxKm: number | null;
  cart: CartLine[];
  onCart: (lines: CartLine[]) => void;
  delivery: Delivery;
  onDelivery: (next: (held: Delivery) => Delivery) => void;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const [step, setStep] = useState<Step>("basket");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  /** The server's own total, once it has differed from ours. */
  const [quote, setQuote] = useState<{ totalCents: number; feeCents: number } | null>(null);

  useLayoutEffect(() => {
    const dialog = ref.current;
    dialog?.showModal();
    return () => dialog?.close();
  }, []);

  useEffect(() => title.current?.focus(), [step]);

  const fee = quote?.feeCents ?? feeCents;
  const total = quote?.totalCents ?? cartCents(cart) + fee;

  const go = (next: Step, said: string | null = null) => {
    setStep(next);
    setNotice(said);
  };

  const change = (lines: CartLine[]) => {
    setQuote(null);
    setNotice(null);
    onCart(lines);
  };

  const order = async (point: Point, note: string) => {
    setBusy(true);
    setNotice(null);
    const result = await placeOrder({
      store: { vendor_id: store.vendor_id, tenant_slug: store.tenant_slug, handle: store.handle },
      cart,
      feeCents: fee,
      shownTotalCents: total,
      point,
      note,
    });
    if (result.kind === "placed") {
      rememberStore(store.handle, { tenant_slug: store.tenant_slug, currency });
      // Emptied and closed, so coming back with the browser shows no old basket.
      onCart([]);
      onClose();
      window.location.assign(`/s/${encodeURIComponent(store.handle)}/order/${result.orderId}`);
      return;
    }
    setBusy(false);
    switch (result.kind) {
      case "total_changed":
        setQuote(result);
        setNotice(`Prices changed. New total ${money(result.totalCents, currency)}.`);
        break;
      case "dish_gone":
        change(cart.filter((l) => l.name !== result.name));
        go("basket", `${result.name} is no longer available. We took it out of your basket.`);
        break;
      case "signed_out":
        go("phone", "Please sign in again to finish your order.");
        break;
      case "no_courier":
        setNotice("No courier is free right now. Nothing was ordered, try again shortly.");
        break;
      case "refused":
        setNotice(result.message);
        break;
    }
  };

  // Nothing closes while an order is on its way: its answer has to be shown.
  const close = () => {
    if (!busy) onClose();
  };

  return (
    <dialog
      ref={ref}
      aria-labelledby="checkout-title"
      onCancel={(e) => {
        e.preventDefault();
        close();
      }}
      // A browser may close it on a second Escape regardless; keep our state true.
      onClose={() => {
        if (!ref.current?.open) onClose();
      }}
      className="mx-auto mb-0 !mt-auto w-full max-w-lg rounded-t-2xl border border-white/10 bg-[#0b1020] p-0 text-white backdrop:bg-black/70"
    >
      <div className="flex max-h-[90vh] flex-col">
        <header className="flex items-center gap-3 border-b border-white/10 p-4">
          {step !== "basket" && (
            <button type="button" onClick={() => go("basket")} disabled={busy} aria-label="Back to your order" className={ICON}>
              <ChevronLeft className="h-5 w-5" aria-hidden />
            </button>
          )}
          <h2
            ref={title}
            tabIndex={-1}
            id="checkout-title"
            className="min-w-0 flex-1 font-heading text-lg font-semibold focus:outline-none"
          >
            {TITLES[step]}
          </h2>
          <button type="button" onClick={close} disabled={busy} aria-label="Close" className={ICON}>
            <X className="h-5 w-5" aria-hidden />
          </button>
        </header>

        <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-4">
          {step !== "address" && notice && (
            <p role="alert" className={NOTICE}>
              {notice}
            </p>
          )}

          {step === "basket" &&
            (cart.length === 0 ? (
              <p className="py-6 text-center text-sm text-white/60">Your basket is empty.</p>
            ) : (
              <>
                <ul className="space-y-3">
                  {cart.map((l) => (
                    <li key={l.item_id} className="space-y-1">
                      <div className="flex items-start gap-3 text-sm">
                        <span className="min-w-0 flex-1">
                          <span className="block break-words font-medium">{l.name}</span>
                          {l.option_names.length > 0 && (
                            <span className="block break-words text-xs text-white/60">{l.option_names.join(", ")}</span>
                          )}
                        </span>
                        <span className="shrink-0">{money(l.unit_cents * l.qty, currency)}</span>
                      </div>
                      <div role="group" aria-label={`Amount of ${l.name}`} className="flex items-center gap-2">
                        <button
                          type="button"
                          onClick={() => change(setQty(cart, l.item_id, l.qty - 1))}
                          aria-label={`One fewer ${l.name}`}
                          className={ICON}
                        >
                          <Minus className="h-4 w-4" aria-hidden />
                        </button>
                        <span aria-live="polite" className="w-8 text-center text-sm font-semibold">
                          {l.qty}
                        </span>
                        <button
                          type="button"
                          onClick={() => change(setQty(cart, l.item_id, l.qty + 1))}
                          aria-label={`One more ${l.name}`}
                          className={ICON}
                        >
                          <Plus className="h-4 w-4" aria-hidden />
                        </button>
                      </div>
                    </li>
                  ))}
                </ul>
                <Totals currency={currency} fee={fee} total={total} />
                <button
                  type="button"
                  onClick={() => go(isSignedIn(store.tenant_slug) ? "address" : "phone")}
                  className={PRIMARY}
                >
                  Continue
                </button>
                <p className="text-center text-xs text-white/50">Cash on delivery. Nothing is ordered yet.</p>
              </>
            ))}

          {step === "phone" && (
            <PhoneStep tenantSlug={store.tenant_slug} currency={currency} onDone={() => go("address")} />
          )}

          {step === "address" && (
            <>
              <Totals currency={currency} fee={fee} total={total} />
              <AddressStep
                storePoint={store.point}
                maxKm={maxKm}
                currency={currency}
                totalCents={total}
                delivery={delivery}
                onDelivery={onDelivery}
                busy={busy}
                notice={notice}
                onOrder={(point, note) => void order(point, note)}
              />
            </>
          )}
        </div>
      </div>
    </dialog>
  );
}

function Totals({ currency, fee, total }: { currency: string; fee: number; total: number }) {
  return (
    <dl className="space-y-1 border-t border-white/10 pt-3 text-sm">
      <div className="flex justify-between gap-3 text-white/70">
        <dt>Food</dt>
        <dd>{money(total - fee, currency)}</dd>
      </div>
      <div className="flex justify-between gap-3 text-white/70">
        <dt>Delivery</dt>
        <dd>{money(fee, currency)}</dd>
      </div>
      <div className="flex justify-between gap-3 text-base font-semibold">
        <dt>Total to pay</dt>
        <dd>{money(total, currency)}</dd>
      </div>
    </dl>
  );
}
