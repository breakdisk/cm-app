"use client";
/** A map to tap or drag a delivery pin on. Loaded only when the address step opens. */
import { useEffect, useRef } from "react";
import mapboxgl from "mapbox-gl";
import "mapbox-gl/dist/mapbox-gl.css";

import type { Point } from "@/lib/distance";

export default function PinMap({
  token,
  centre,
  point,
  onPick,
  onFail,
}: {
  token: string;
  centre: Point;
  point: Point | null;
  onPick: (p: Point) => void;
  onFail: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const map = useRef<mapboxgl.Map | null>(null);
  const marker = useRef<mapboxgl.Marker | null>(null);
  // The map is made once; these keep its handlers current.
  const latest = useRef({ onPick, onFail });
  latest.current = { onPick, onFail };
  const start = useRef(point ?? centre);

  useEffect(() => {
    let loaded = false;
    try {
      mapboxgl.accessToken = token;
      const m = new mapboxgl.Map({
        container: box.current!,
        style: "mapbox://styles/mapbox/dark-v11",
        center: [start.current.lng, start.current.lat],
        zoom: 14,
      });
      map.current = m;
      marker.current = new mapboxgl.Marker({ color: "#00E5FF", draggable: true });
      marker.current.on("dragend", () => {
        const at = marker.current!.getLngLat();
        latest.current.onPick({ lat: at.lat, lng: at.lng });
      });
      m.on("click", (e) => latest.current.onPick({ lat: e.lngLat.lat, lng: e.lngLat.lng }));
      m.on("load", () => {
        loaded = true;
        m.resize();
      });
      // A refused key or an unreachable style; a missed tile later is not a failure.
      m.on("error", () => {
        if (!loaded) latest.current.onFail();
      });
    } catch {
      // No WebGL.
      latest.current.onFail();
    }
    return () => {
      map.current?.remove();
      map.current = null;
      marker.current = null;
    };
  }, [token]);

  useEffect(() => {
    const m = map.current;
    if (!m || !marker.current || !point) return;
    marker.current.setLngLat([point.lng, point.lat]).addTo(m);
    if (!m.getBounds()?.contains([point.lng, point.lat])) m.easeTo({ center: [point.lng, point.lat] });
  }, [point]);

  return (
    <div
      ref={box}
      aria-label="Map. Tap to place the delivery pin."
      className="h-56 w-full overflow-hidden rounded-xl border border-white/10"
    />
  );
}
