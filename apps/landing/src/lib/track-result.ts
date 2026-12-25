/** What `GET /v1/tracking/public/:number` shows on the public tracking page. */

export interface TrackLine {
  status: string;
  description: string;
  time: string | null;
  place: string | null;
}

export interface TrackView {
  trackingNumber: string;
  status: string;
  statusLabel: string;
  origin: string | null;
  destination: string | null;
  eta: string | null;
  /** Newest first. */
  lines: TrackLine[];
}

type Fields = Record<string, unknown>;

const fields = (v: unknown): Fields | null =>
  v && typeof v === "object" && !Array.isArray(v) ? (v as Fields) : null;

const text = (v: unknown): string | null => (typeof v === "string" && v.trim() ? v : null);

const words = (status: string): string =>
  status.split("_").map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join(" ");

export function readableTime(value: unknown): string | null {
  const raw = text(value);
  if (!raw) return null;
  const date = new Date(raw);
  if (Number.isNaN(date.getTime())) return null;
  return date.toLocaleString(undefined, {
    month: "short", day: "numeric", year: "numeric", hour: "numeric", minute: "2-digit",
  });
}

/** Null when the body holds no shipment. */
export function trackResult(body: unknown, searched: string): TrackView | null {
  const data = fields(fields(body)?.data);
  const status = text(data?.status);
  if (!data || !status) return null;

  const raw = data.events ?? data.history;
  const lines = (Array.isArray(raw) ? raw : [])
    .map(fields)
    .filter((e): e is Fields => e !== null)
    .map((e) => {
      const lineStatus = text(e.status) ?? "";
      return {
        status: lineStatus,
        description: text(e.description) ?? (words(lineStatus) || "Shipment update"),
        time: readableTime(e.occurred_at),
        place: text(e.location),
      };
    })
    .reverse();

  return {
    trackingNumber: text(data.tracking_number) ?? searched,
    status,
    statusLabel: text(data.status_label) ?? words(status),
    origin: text(data.origin_city) ?? text(data.origin),
    destination: text(data.destination_city) ?? text(data.destination),
    eta: readableTime(data.eta ?? data.estimated_delivery),
    lines,
  };
}
