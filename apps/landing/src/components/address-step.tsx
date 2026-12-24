"use client";
/** Where the courier is going: a point, and words to find the door by. */
import { useEffect, useState, type ComponentProps, type ComponentType, type FormEvent } from "react";
import { Loader2, LocateFixed } from "lucide-react";

import { FIELD, NOTICE, PRIMARY, SECONDARY } from "@/components/order-styles";
import { kmBetween, type Point } from "@/lib/distance";
import { money } from "@/lib/money";
import type PinMap from "@/components/pin-map";

const MAPBOX_TOKEN = process.env.NEXT_PUBLIC_MAPBOX_TOKEN ?? "";

export interface Delivery {
  point: Point | null;
  note: string;
}

export function AddressStep({
  storePoint,
  maxKm,
  currency,
  totalCents,
  delivery,
  onDelivery,
  busy,
  notice,
  onOrder,
}: {
  storePoint: Point | null;
  maxKm: number | null;
  currency: string;
  totalCents: number;
  delivery: Delivery;
  onDelivery: (next: (held: Delivery) => Delivery) => void;
  busy: boolean;
  notice: string | null;
  onOrder: (point: Point, note: string) => void;
}) {
  const [LoadedMap, setLoadedMap] = useState<ComponentType<ComponentProps<typeof PinMap>> | null>(null);
  const [mapFailed, setMapFailed] = useState(false);
  const [locating, setLocating] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const hasMap = Boolean(MAPBOX_TOKEN && storePoint) && !mapFailed;
  const { point, note } = delivery;

  useEffect(() => {
    if (!MAPBOX_TOKEN || !storePoint) return;
    let gone = false;
    import("@/components/pin-map").then(
      (m) => !gone && setLoadedMap(() => m.default),
      () => !gone && setMapFailed(true),
    );
    return () => {
      gone = true;
    };
  }, [storePoint]);

  const pick = (p: Point) => {
    setProblem(null);
    onDelivery((held) => ({ ...held, point: p }));
  };

  const locate = () => {
    const orOnMap = hasMap ? ", or place the pin on the map" : "";
    if (!navigator.geolocation) {
      setProblem(`This browser cannot share your location${hasMap ? ". Place the pin on the map." : "."}`);
      return;
    }
    setLocating(true);
    setProblem(null);
    navigator.geolocation.getCurrentPosition(
      (at) => {
        setLocating(false);
        pick({ lat: at.coords.latitude, lng: at.coords.longitude });
      },
      (e) => {
        setLocating(false);
        setProblem(
          e.code === e.PERMISSION_DENIED
            ? `Allow location for this page in your browser${orOnMap}.`
            : `We could not find your location. Try again${orOnMap}.`,
        );
      },
      { enableHighAccuracy: true, timeout: 15_000, maximumAge: 60_000 },
    );
  };

  const tooFar = point && storePoint && maxKm !== null && kmBetween(storePoint, point) > maxKm;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!point) {
      setProblem(hasMap ? "Set your location or place the pin first." : "Set your location first.");
    } else if (!note.trim()) {
      setProblem("Add your building, flat or a landmark so the courier can find you.");
    } else {
      setProblem(null);
      onOrder(point, note.trim());
    }
  };

  return (
    <form onSubmit={submit} noValidate className="space-y-3">
      <button type="button" onClick={locate} disabled={locating || busy} className={`${SECONDARY} w-full`}>
        {locating ? (
          <Loader2 className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden />
        ) : (
          <LocateFixed className="h-4 w-4" aria-hidden />
        )}
        Use my location
      </button>

      {hasMap && storePoint && LoadedMap && (
        <LoadedMap token={MAPBOX_TOKEN} centre={storePoint} point={point} onPick={pick} onFail={() => setMapFailed(true)} />
      )}

      <p role="status" className="text-xs text-white/60">
        {point
          ? hasMap
            ? "Delivery point set. Drag the pin if it is not right."
            : "Delivery point set."
          : hasMap
            ? "Use your location, or tap the map where we should deliver."
            : "We need your location to deliver."}
      </p>
      {tooFar && (
        <p role="alert" className={NOTICE}>
          That is more than {maxKm} km from the store, which is too far to deliver.
        </p>
      )}

      <label className="block space-y-2">
        <span className="block text-sm text-white/70">Building, flat, landmark (required)</span>
        <textarea
          value={note}
          onChange={(e) => {
            const next = e.target.value;
            onDelivery((held) => ({ ...held, note: next }));
          }}
          maxLength={200}
          rows={2}
          required
          autoComplete="street-address"
          className={FIELD}
        />
      </label>

      {(problem ?? notice) && (
        <p role="alert" className={NOTICE}>
          {problem ?? notice}
        </p>
      )}

      <button type="submit" disabled={busy} className={PRIMARY}>
        {busy && <Loader2 className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden />}
        Order, pay {money(totalCents, currency)} in cash
      </button>
    </form>
  );
}
