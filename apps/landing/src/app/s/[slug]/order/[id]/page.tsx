"use client";
/** `/s/:slug/order/:id` — follow one delivery order. */
import { useCallback, useEffect, useState } from "react";
import { useParams } from "next/navigation";
import { CheckCircle2, Circle, CircleDot, Loader2 } from "lucide-react";

import { NOTICE, SECONDARY } from "@/components/order-styles";
import { PhoneStep } from "@/components/phone-step";
import { API_BASE } from "@/lib/api-base";
import { isSignedIn } from "@/lib/customer-session";
import { etaText, trackView, type Step } from "@/lib/delivery-tracking";
import { DEFAULT_CURRENCY, money } from "@/lib/money";
import { recallStore, type StoreMemo } from "@/lib/store-memo";
import { useDeliveryTrack } from "@/lib/use-delivery-track";

const NOT_FOUND = "We can't find this order.";

export default function OrderPage() {
  const { slug, id } = useParams<{ slug: string; id: string }>();
  /** undefined while looking, null when nothing says which company this is. */
  const [store, setStore] = useState<(StoreMemo & { name?: string }) | null | undefined>(undefined);
  const [signedIn, setSignedIn] = useState(false);
  const signedOut = useCallback(() => setSignedIn(false), []);

  useEffect(() => {
    let gone = false;
    const memo = recallStore(slug);
    const found = (s: typeof store) => {
      if (gone) return;
      setStore(s);
      setSignedIn(Boolean(s && isSignedIn(s.tenant_slug)));
    };
    fetch(`${API_BASE}/v1/omnideliv/public/storefront/${encodeURIComponent(slug)}`)
      .then((res) => (res.ok ? res.json() : null))
      .then((s) => {
        const tenant_slug = s?.tenant_slug ?? memo?.tenant_slug;
        found(
          tenant_slug
            ? { tenant_slug, currency: s?.currency ?? memo?.currency ?? DEFAULT_CURRENCY, name: s?.name }
            : null,
        );
      })
      .catch(() => found(memo));
    return () => {
      gone = true;
    };
  }, [slug]);

  const { track, missing, reconnecting } = useDeliveryTrack(
    signedIn && store ? store.tenant_slug : null,
    id,
    signedOut,
  );
  const view = track && trackView(track);
  const eta = track && !view?.finished ? etaText(track) : null;

  return (
    <main className="min-h-screen bg-[#050810] text-white">
      <div className="mx-auto max-w-lg space-y-4 px-4 py-6">
        {store?.name && <p className="break-words text-sm text-white/60">{store.name}</p>}

        {store === null || missing ? (
          <p className="py-12 text-center text-sm text-white/70">{NOT_FOUND}</p>
        ) : store && !signedIn ? (
          <>
            <h1 className="font-heading text-xl font-semibold">Sign in to see your order</h1>
            <PhoneStep tenantSlug={store.tenant_slug} currency={store.currency} onDone={() => setSignedIn(true)} />
          </>
        ) : view && store ? (
          <>
            <h1 aria-live="polite" className="font-heading text-2xl font-semibold">
              {view.headline}
            </h1>
            {eta && <p className="text-sm text-white/70">About {eta}</p>}
            <ol className="space-y-3 rounded-2xl border border-white/10 bg-white/5 p-4">
              {view.steps.map((s) => (
                <StepRow key={s.label} step={s} />
              ))}
            </ol>
            {view.cashCents > 0 && (
              <p className="text-lg font-semibold">
                {view.finished ? "Cash" : "Cash to pay"} {money(view.cashCents, store.currency)}
              </p>
            )}
            {reconnecting && (
              <p role="status" className="text-xs text-white/50">
                Reconnecting…
              </p>
            )}
          </>
        ) : (
          <div className="flex flex-col items-center gap-3 py-16">
            <Loader2 className="h-7 w-7 animate-spin text-cyan-400 motion-reduce:animate-none" aria-hidden />
            {reconnecting ? (
              <p role="status" className={NOTICE}>
                We could not reach the store. Trying again…
              </p>
            ) : (
              <p className="sr-only" role="status">
                Looking up your order
              </p>
            )}
          </div>
        )}

        <a href={`/s/${encodeURIComponent(slug)}`} className={SECONDARY}>
          Back to the store
        </a>
      </div>
    </main>
  );
}

function StepRow({ step }: { step: Step }) {
  const Icon = step.state === "done" ? CheckCircle2 : step.state === "now" ? CircleDot : Circle;
  return (
    <li aria-current={step.state === "now" ? "step" : undefined} className="flex items-start gap-3 text-sm">
      <Icon
        aria-hidden
        className={`h-5 w-5 shrink-0 ${
          step.state === "done" ? "text-emerald-400" : step.state === "now" ? "text-cyan-400" : "text-white/30"
        }`}
      />
      <span className={`min-w-0 break-words ${step.state === "next" ? "text-white/50" : ""}`}>
        {step.label}
        <span className="sr-only">
          {step.state === "done" ? ", done" : step.state === "now" ? ", in progress" : ", not yet"}
        </span>
      </span>
    </li>
  );
}
