"use client";
/**
 * `/t/:token` — what a printed table QR actually opens.
 *
 * This route is the reason the rest of QR table ordering existed but did not
 * work. The codes encoded `{TABLE_SCAN_BASE_URL}/t/{token}` and **nothing
 * served that path**: a diner scanning a sticker got a 404 from a feature that
 * was otherwise complete and deployed.
 *
 * It lives in the landing app because that app owns the public routes on the
 * public host — the same reason `/track` is here — and because the whole point
 * of table ordering is that a diner needs no app install. The native app has
 * scheme `omnideliv`; a stranger at a restaurant does not have it.
 *
 * ## Trust
 *
 * The scan mints a **table-session** principal: no roles, no permissions, and
 * bounded at the gateway by a deny-by-default allowlist. Everything this page
 * calls — catalog search, baskets, checkout, track — is on that allowlist by
 * design, and nothing else is reachable with the token even if this code asked.
 *
 * The token is held in `sessionStorage`, not `localStorage`: it is a bearer
 * credential for a table someone is currently sitting at, and it should die
 * with the tab rather than linger on a phone that has left the building.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { useParams } from "next/navigation";
import {
  AlertCircle,
  CheckCircle2,
  ChefHat,
  Loader2,
  Minus,
  ShoppingBag,
  UtensilsCrossed,
} from "lucide-react";

import { API_BASE } from "@/lib/api-base";
import { ChoiceSheet } from "@/components/choice-sheet";
import { MenuList, type MenuItem } from "@/components/menu-list";
import { DEFAULT_CURRENCY, money } from "@/lib/money";
import {
  SESSION_ENDED_COPY,
  billCents,
  billNotes,
  isFinished,
  kitchenLine,
  type OrderListItem,
  type TableTrack,
} from "@/lib/table-tracking";
import {
  addErrorText,
  addLineBody,
  clashingLine,
  needsChoices,
  type SelectedModifier,
} from "@/lib/modifiers";

/** Thrown by `call()` on a session-ended 401; the tracking loop keys off it. */
const SESSION_ENDED_ERROR = "This table session has ended. Scan the code again.";

/** A refusal the page can act on, rather than only show. */
class HttpError extends Error {
  constructor(public status: number, message: string) {
    super(message);
    this.name = "HttpError";
  }
}
const POLL_MS = 10_000;
const MAX_BACKOFF_MS = 30_000;

/** One order this table session has placed, with its latest known kitchen state. */
interface TrackedOrder {
  order_id: string;
  placed_at: string;
  /** Null until the first `track` response lands. */
  track: TableTrack | null;
}

const fmtTime = (iso: string) => {
  const d = new Date(iso);
  return Number.isNaN(d.getTime())
    ? ""
    : d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
};

interface VendorBrief {
  vendor_id: string;
  name: string;
}

interface ScanResponse {
  session_id: string;
  access_token: string;
  expires_at: string;
  venue_id: string;
  venue_name: string;
  table_label: string;
  /** False when this deployment has no working payment gateway. */
  online_payment: boolean;
  /** Absent from an older server, and from a session cached before it was sent. */
  currency?: string;
  vendors: VendorBrief[];
}

/** The menu fields plus what only this page needs. */
interface SearchHit extends MenuItem {
  availability: string;
  /** Which tenant to build the public photo URL under. */
  tenant_id: string;
  has_photo: boolean;
}

/**
 * The item photo, or null.
 *
 * Derived from (tenant, item) rather than stored, so a moved backing store
 * cannot strand a URL. Unauthenticated on purpose — an `<img>` tag cannot send
 * an Authorization header, which is why this route is public.
 */
function photoUrl(hit: SearchHit): string | null {
  return hit.has_photo
    ? `${API_BASE}/v1/omnideliv/public/catalog/${hit.tenant_id}/items/${hit.item_id}/photo`
    : null;
}

interface BasketLine {
  id: string;
  item_id: string;
  vendor_id: string;
  name: string;
  qty: number;
  subtotal_cents: number;
  modifiers: SelectedModifier[];
}

interface Basket {
  id: string;
  goods_total_cents: number;
  lines: BasketLine[];
}

interface PlacedOrder {
  order_id: string;
  grand_total_cents: number;
  /** Present only for `payment_method: "online"` — the hosted payment page. */
  checkout_url?: string | null;
}

/** Pay on the phone now, or settle with staff at the table. */
type PayHow = "online" | "cod";

export default function TableOrderPage() {
  const params = useParams<{ token: string }>();
  const token = params.token;

  const [session, setSession] = useState<ScanResponse | null>(null);
  const [scanError, setScanError] = useState<string | null>(null);
  const [scanning, setScanning] = useState(true);

  const [vendorId, setVendorId] = useState<string | null>(null);
  const [items, setItems] = useState<SearchHit[]>([]);
  const [menuLoading, setMenuLoading] = useState(false);

  const [basket, setBasket] = useState<Basket | null>(null);
  // The polling effect reads the basket without re-subscribing to it.
  const basketRef = useRef<Basket | null>(null);
  basketRef.current = basket;
  const [busyItem, setBusyItem] = useState<string | null>(null);
  /** The dish whose choice sheet is open. */
  const [choosing, setChoosing] = useState<MenuItem | null>(null);
  const [placing, setPlacing] = useState(false);
  const [payHow, setPayHow] = useState<PayHow>("cod");
  const [error, setError] = useState<string | null>(null);

  // Tracking. `entriesRef` mirrors `orders` so the polling loop reads current
  // data without being re-created on every update.
  const [orders, setOrders] = useState<TrackedOrder[]>([]);
  const entriesRef = useRef<TrackedOrder[]>([]);
  const listedRef = useRef(false);
  const stoppedRef = useRef(false);
  const failuresRef = useRef(0);
  const [view, setView] = useState<"menu" | "tracking">("menu");
  const [booting, setBooting] = useState(true);
  const [stopped, setStopped] = useState(false);
  const [reconnecting, setReconnecting] = useState(false);
  /** Bumped to restart the polling loop immediately (a new order was placed). */
  const [kick, setKick] = useState(0);

  const commitOrders = useCallback((next: TrackedOrder[]) => {
    const sorted = [...next].sort(
      (a, b) => Date.parse(b.placed_at) - Date.parse(a.placed_at),
    );
    entriesRef.current = sorted;
    setOrders(sorted);
  }, []);

  const storageKey = `omnideliv.table.${token}`;

  /** Authenticated call as the diner. */
  const call = useCallback(
    async <T,>(path: string, init?: RequestInit): Promise<T> => {
      if (!session) throw new Error("No table session.");
      const res = await fetch(`${API_BASE}${path}`, {
        ...init,
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${session.access_token}`,
          ...(init?.headers ?? {}),
        },
      });
      if (res.status === 401) {
        // The session row is the record, not the JWT — an ended or expired
        // session stops ordering even while the token still verifies.
        sessionStorage.removeItem(storageKey);
        throw new Error(SESSION_ENDED_ERROR);
      }
      if (!res.ok) {
        throw new HttpError(
          res.status,
          (await res.text().catch(() => "")) || "Something went wrong.",
        );
      }
      return res.status === 204 ? (undefined as T) : ((await res.json()) as T);
    },
    [session, storageKey],
  );

  // --- 1. Open the session ------------------------------------------------
  useEffect(() => {
    let cancelled = false;

    const cached = (() => {
      try {
        const raw = sessionStorage.getItem(storageKey);
        if (!raw) return null;
        const parsed = JSON.parse(raw) as ScanResponse;
        // A cached token past its expiry is worse than none: it produces a 401
        // on the first real action instead of a clean rescan.
        return new Date(parsed.expires_at) > new Date() ? parsed : null;
      } catch {
        return null;
      }
    })();

    if (cached) {
      setSession(cached);
      setVendorId(cached.vendors[0]?.vendor_id ?? null);
      setScanning(false);
      return;
    }

    // Not a GET: opening a session writes a row, and the cap that bounds this
    // endpoint counts rows.
    fetch(`${API_BASE}/v1/omnideliv/tables/${encodeURIComponent(token)}/session`, {
      method: "POST",
    })
      .then(async (res) => {
        if (cancelled) return;
        if (res.status === 429) {
          setScanError(
            "This code has been scanned a lot in the last minute. Wait a moment and try again.",
          );
          return;
        }
        if (!res.ok) {
          // Every refusal is one indistinguishable 404 on purpose — unknown
          // code, closed table, paused venue, outside hours. So the message
          // has to cover all of them without guessing which.
          setScanError(
            "This code is not taking orders right now. It may be outside opening hours, or the code may have been replaced. Ask a member of staff.",
          );
          return;
        }
        const s = (await res.json()) as ScanResponse;
        try {
          sessionStorage.setItem(storageKey, JSON.stringify(s));
        } catch {
          // Private browsing. The session still works for this page load.
        }
        setSession(s);
        setVendorId(s.vendors[0]?.vendor_id ?? null);
      })
      .catch(() => {
        if (!cancelled) setScanError("Could not reach the restaurant. Check your signal.");
      })
      .finally(() => {
        if (!cancelled) setScanning(false);
      });

    return () => {
      cancelled = true;
    };
  }, [token, storageKey]);

  // --- 1b. Tracking loop --------------------------------------------------
  // The server is the source of truth: list this session's orders once (this is
  // what makes a refresh land back on the tracking view), then poll `track` for
  // every order that is not finished. A table order's own status stays "placed"
  // forever, so "finished" comes only from the stall statuses.
  useEffect(() => {
    if (!session || stoppedRef.current) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const run = async () => {
      let sessionEnded = false;
      let failed = false;

      try {
        if (!listedRef.current) {
          const list = await call<OrderListItem[]>("/v1/omnideliv/orders");
          if (cancelled) return;
          listedRef.current = true;
          const known = new Set(entriesRef.current.map((e) => e.order_id));
          const added = list
            .filter((o) => !known.has(o.order_id))
            .map((o) => ({ order_id: o.order_id, placed_at: o.placed_at, track: null }));
          commitOrders([...entriesRef.current, ...added]);
          // Never pull a diner off a menu they are filling in.
          if (entriesRef.current.length > 0 && (basketRef.current?.lines.length ?? 0) === 0) {
            setView("tracking");
          }
        }
      } catch (e) {
        if (cancelled) return;
        if (e instanceof Error && e.message === SESSION_ENDED_ERROR) sessionEnded = true;
        else failed = true;
      }
      if (cancelled) return;
      setBooting(false);

      if (listedRef.current) {
        const pending = entriesRef.current.filter(
          (e) => !e.track || !isFinished(e.track.kitchen ?? []),
        );
        const results = await Promise.allSettled(
          pending.map((e) =>
            call<TableTrack>(`/v1/omnideliv/orders/${e.order_id}/track`),
          ),
        );
        if (cancelled) return;
        const fresh = new Map<string, TableTrack>();
        results.forEach((r, i) => {
          if (r.status === "fulfilled") {
            fresh.set(pending[i].order_id, { ...r.value, kitchen: r.value.kitchen ?? [] });
          } else if (
            r.reason instanceof Error &&
            r.reason.message === SESSION_ENDED_ERROR
          ) {
            sessionEnded = true;
          } else {
            failed = true;
          }
        });
        if (fresh.size > 0) {
          commitOrders(
            entriesRef.current.map((e) =>
              fresh.has(e.order_id) ? { ...e, track: fresh.get(e.order_id)! } : e,
            ),
          );
        }
      }

      if (sessionEnded) {
        // Keep the last state on screen; do not poll a dead session.
        stoppedRef.current = true;
        setStopped(true);
        setReconnecting(false);
        return;
      }

      let delay = POLL_MS;
      if (failed) {
        failuresRef.current += 1;
        delay = Math.min(POLL_MS * failuresRef.current, MAX_BACKOFF_MS);
        setReconnecting(true);
      } else {
        failuresRef.current = 0;
        setReconnecting(false);
      }

      const stillPending =
        !listedRef.current ||
        entriesRef.current.some((e) => !e.track || !isFinished(e.track.kitchen));
      if (stillPending) timer = setTimeout(run, delay);
    };

    void run();
    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
    };
  }, [session, call, kick, commitOrders]);

  // --- 2. Menu for the selected vendor ------------------------------------
  useEffect(() => {
    if (!session || !vendorId) return;
    setMenuLoading(true);
    call<SearchHit[]>(
      `/v1/omnideliv/catalog/search?vendor_id=${vendorId}&q=&limit=100`,
    )
      .then((hits) =>
        setItems(
          hits
            .filter((h) => h.availability !== "out_of_stock")
            .map((h) => ({ ...h, photo_url: photoUrl(h) })),
        ),
      )
      .catch((e) => setError(e instanceof Error ? e.message : "Could not load the menu"))
      .finally(() => setMenuLoading(false));
  }, [session, vendorId, call]);

  // --- 3. Basket ----------------------------------------------------------
  // Takes the shared shape, not this page's: that is what `MenuList` hands back.
  const addItem = async (item: MenuItem, qty = 1, modifiers: string[] = []) => {
    if (!vendorId) return;
    setBusyItem(item.item_id);
    setError(null);
    try {
      // Created lazily on the first add, so a diner who only browses never
      // leaves an empty basket behind.
      const open = async () =>
        (await call<Basket>("/v1/omnideliv/baskets", { method: "POST" })).id;
      const add = (id: string) =>
        call<Basket>(`/v1/omnideliv/baskets/${id}/lines`, {
          method: "POST",
          body: JSON.stringify(addLineBody(vendorId, item.item_id, qty, modifiers)),
        });
      const held = basket?.id;
      let updated: Basket;
      try {
        updated = await add(held ?? (await open()));
      } catch (e) {
        // 409: the basket held here was already ordered (a second tab, or a
        // checkout whose answer never arrived). Ordered baskets are closed, so
        // start the next one -- once. A 409 on a basket just opened is real.
        if (!(held && e instanceof HttpError && e.status === 409)) throw e;
        updated = await add(await open());
      }
      setBasket(updated);
      setChoosing(null);
    } catch (e) {
      setError(
        e instanceof HttpError
          ? addErrorText(e.status, e.message)
          : e instanceof Error && e.message === SESSION_ENDED_ERROR
            ? e.message
            : "Could not reach the restaurant. Check your signal.",
      );
    } finally {
      setBusyItem(null);
    }
  };

  const tapAdd = (item: MenuItem) => {
    setError(null);
    if (needsChoices(item)) {
      setChoosing(item);
    } else if (vendorId && clashingLine(basket?.lines ?? [], vendorId, item.item_id, [])) {
      // Only reachable if the dish lost its choices after it was added.
      setError(`${item.name} is already in your basket with choices. Remove it first.`);
    } else {
      void addItem(item);
    }
  };

  const removeLine = async (line: BasketLine) => {
    if (!basket) return;
    setBusyItem(line.item_id);
    setError(null);
    try {
      // The delete returns the updated basket, so re-fetching would be both a
      // wasted round trip and a race against another diner at the same table.
      setBasket(
        await call<Basket>(`/v1/omnideliv/baskets/${basket.id}/lines/${line.id}`, {
          method: "DELETE",
        }),
      );
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not remove that");
    } finally {
      setBusyItem(null);
    }
  };

  // --- 4. Order -----------------------------------------------------------
  const placeOrder = async () => {
    if (!basket) return;
    setPlacing(true);
    setError(null);
    try {
      // No coordinates: a diner has none, and the server derives dine-in from
      // the principal rather than anything sent here. No delivery fee is
      // charged and no courier is dispatched.
      const order = await call<PlacedOrder>("/v1/omnideliv/orders/checkout", {
        method: "POST",
        body: JSON.stringify({
          basket_id: basket.id,
          // Never send `online` where it is unavailable — the choice is
          // hidden, but a stale state must not reach the server either.
          payment_method: session?.online_payment ? payHow : "cod",
        }),
      });

      // Paying online means leaving this page for the hosted payment form.
      // The kitchen is deliberately NOT told until the hold actually lands —
      // until then this is a checkout page the diner might still abandon.
      if (order.checkout_url) {
        setBasket(null);
        window.location.href = order.checkout_url;
        return;
      }

      setBasket(null);
      if (!entriesRef.current.some((e) => e.order_id === order.order_id)) {
        commitOrders([
          ...entriesRef.current,
          { order_id: order.order_id, placed_at: new Date().toISOString(), track: null },
        ]);
      }
      setView("tracking");
      setKick((k) => k + 1); // poll the new order now, not in 10 s
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not place the order");
    } finally {
      setPlacing(false);
    }
  };

  // --- Render -------------------------------------------------------------
  const currency = session?.currency ?? DEFAULT_CURRENCY;

  if (scanning) {
    return (
      <Shell>
        <div className="flex flex-col items-center gap-3 py-24 text-center">
          <Loader2 className="h-7 w-7 animate-spin text-cyan-400" />
          <p className="text-sm text-white/50">Opening your table…</p>
        </div>
      </Shell>
    );
  }

  if (scanError || !session) {
    return (
      <Shell>
        <div className="flex flex-col items-center gap-4 py-20 text-center">
          <AlertCircle className="h-10 w-10 text-amber-400" />
          <h1 className="font-heading text-xl font-semibold text-white">
            Can&apos;t open this table
          </h1>
          <p className="max-w-sm text-sm text-white/50">{scanError}</p>
        </div>
      </Shell>
    );
  }

  if (booting) {
    // Don't flash the menu at a diner who is about to be returned to their orders.
    return (
      <Shell>
        <div className="flex justify-center py-24">
          <Loader2 className="h-7 w-7 animate-spin text-cyan-400" />
        </div>
      </Shell>
    );
  }

  if (view === "tracking" && orders.length > 0) {
    return (
      <Shell>
        <header className="flex items-center gap-3 border-b border-white/10 pb-4">
          <span className="rounded-xl border border-white/10 bg-white/5 p-2.5 text-emerald-400">
            <CheckCircle2 className="h-5 w-5" />
          </span>
          <div className="min-w-0">
            <h1 className="truncate font-heading text-xl font-semibold text-white">
              {session.venue_name}
            </h1>
            <p className="text-sm text-white/50">Table {session.table_label}</p>
          </div>
        </header>

        {stopped && (
          <p
            role="status"
            className="rounded-lg border border-amber-400/30 bg-amber-400/10 px-3 py-2 text-sm text-amber-300"
          >
            {SESSION_ENDED_COPY}
          </p>
        )}
        {reconnecting && !stopped && (
          <p role="status" className="text-xs text-white/40">
            Reconnecting…
          </p>
        )}

        {orders.map((o, i) => {
          const t = o.track;
          const kitchen = t?.kitchen ?? [];
          const notes = t ? billNotes(t) : [];
          return (
            <section
              key={o.order_id}
              className="space-y-3 rounded-2xl border border-white/10 bg-white/5 p-4"
            >
              <h2 className="font-heading text-lg font-semibold text-white">
                {i === 0 ? "Order sent to the kitchen" : "Earlier order"}
              </h2>
              {!t || kitchen.length === 0 ? (
                <p className="text-sm text-white/40">Checking with the kitchen…</p>
              ) : (
                <ul className="space-y-2">
                  {kitchen.map((k, j) => (
                    <li
                      key={j}
                      className="break-words text-sm text-white/80"
                    >
                      {kitchenLine(k, fmtTime)}
                    </li>
                  ))}
                </ul>
              )}
              {t && t.payment_method === "cod" && (
                <div className="space-y-1 border-t border-white/10 pt-3">
                  <p className="text-lg font-semibold text-white">
                    {billCents(t) > 0 ? `Pay staff ${money(billCents(t), currency)}` : "Nothing to pay"}
                  </p>
                  {notes.map((n, j) => (
                    <p key={j} className="break-words text-xs text-white/50">
                      {n}
                    </p>
                  ))}
                </div>
              )}
            </section>
          );
        })}

        <button
          onClick={() => {
            setError(null);
            setView("menu");
          }}
          className="w-full rounded-xl border border-cyan-400/40 bg-cyan-400/10 py-3 font-semibold text-cyan-300 transition active:scale-[0.99]"
        >
          Order more
        </button>
      </Shell>
    );
  }

  const lineCount = basket?.lines.reduce((n, l) => n + l.qty, 0) ?? 0;

  return (
    <Shell>
      <header className="flex items-center gap-3 border-b border-white/10 pb-4">
        <span className="rounded-xl border border-white/10 bg-white/5 p-2.5 text-cyan-400">
          <UtensilsCrossed className="h-5 w-5" />
        </span>
        <div className="min-w-0">
          <h1 className="truncate font-heading text-xl font-semibold text-white">
            {session.venue_name}
          </h1>
          <p className="text-sm text-white/50">Table {session.table_label}</p>
        </div>
        {orders.length > 0 && (
          <button
            onClick={() => setView("tracking")}
            className="ml-auto shrink-0 rounded-full border border-white/10 bg-white/5 px-3 py-1.5 text-xs text-white/70"
          >
            Your orders
          </button>
        )}
      </header>

      {session.vendors.length === 0 ? (
        <div className="flex flex-col items-center gap-3 py-20 text-center">
          <ChefHat className="h-9 w-9 text-white/25" />
          <p className="text-sm text-white/50">
            Nothing is available to order at this venue yet.
          </p>
          <p className="text-xs text-white/30">Please ask a member of staff.</p>
        </div>
      ) : (
        <>
          {session.vendors.length > 1 && (
            <nav className="-mx-4 flex gap-2 overflow-x-auto px-4 pb-1">
              {session.vendors.map((v) => (
                <button
                  key={v.vendor_id}
                  onClick={() => setVendorId(v.vendor_id)}
                  className={`shrink-0 rounded-full border px-4 py-1.5 text-sm transition ${
                    v.vendor_id === vendorId
                      ? "border-cyan-400/50 bg-cyan-400/15 text-cyan-300"
                      : "border-white/10 bg-white/5 text-white/60"
                  }`}
                >
                  {v.name}
                </button>
              ))}
            </nav>
          )}

          {error && (
            <p className="rounded-lg border border-amber-400/30 bg-amber-400/10 px-3 py-2 text-sm text-amber-300">
              {error}
            </p>
          )}

          {menuLoading ? (
            <div className="flex justify-center py-16">
              <Loader2 className="h-6 w-6 animate-spin text-white/30" />
            </div>
          ) : (
            // Same component the public storefront renders, so a menu looks
            // the same whether you reached it from a table or from a link
            // somebody forwarded. `pb-40` clears the fixed basket bar, which
            // only exists on this page.
            <div className="pb-40">
              {/* The sheet covers the menu, and a disabled opener could not
                  take focus back when the sheet closes. */}
              <MenuList items={items} currency={currency} onAdd={tapAdd} busyItemId={choosing ? null : busyItem} />
            </div>
          )}
        </>
      )}

      {basket && basket.lines.length > 0 && (
        // Fixed to the bottom: a phone held at a table is the only viewport
        // this page ever gets, and the order button must never be scrolled off.
        <div className="fixed inset-x-0 bottom-0 border-t border-white/10 bg-[#050810]/95 backdrop-blur-xl">
          <div className="mx-auto max-w-lg space-y-2 p-4">
            <ul className="max-h-40 space-y-1 overflow-y-auto">
              {basket.lines.map((l) => (
                <li
                  key={l.id}
                  className="flex items-center gap-2 text-sm text-white/70"
                >
                  <span className="text-white/40">{l.qty}×</span>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate">{l.name}</span>
                    {l.modifiers.length > 0 && (
                      <span className="block break-words text-xs text-white/50">
                        {l.modifiers.map((m) => m.option_name).join(", ")}
                      </span>
                    )}
                  </span>
                  <span>{money(l.subtotal_cents, currency)}</span>
                  <button
                    onClick={() => removeLine(l)}
                    disabled={busyItem === l.item_id}
                    aria-label={`Remove ${l.name}`}
                    className="flex h-11 w-11 shrink-0 items-center justify-center rounded text-white/60 transition hover:text-red-400 disabled:opacity-40"
                  >
                    <Minus className="h-3.5 w-3.5" />
                  </button>
                </li>
              ))}
            </ul>
            {/* Offered only where online payment actually works. A payment
                option that fails every time is worse than no option: the
                customer cannot tell "this is broken" from "I did something
                wrong". */}
            {session.online_payment && (
            <div className="flex gap-2">
              {(
                [
                  ["cod", "Pay at the table"],
                  ["online", "Pay now"],
                ] as [PayHow, string][]
              ).map(([how, label]) => (
                <button
                  key={how}
                  onClick={() => setPayHow(how)}
                  className={`flex-1 rounded-lg border px-3 py-2 text-xs font-medium transition ${
                    payHow === how
                      ? "border-cyan-400/50 bg-cyan-400/15 text-cyan-300"
                      : "border-white/10 bg-white/5 text-white/50"
                  }`}
                >
                  {label}
                </button>
              ))}
            </div>
            )}
            <button
              onClick={placeOrder}
              disabled={placing}
              className="flex w-full items-center justify-center gap-2 rounded-xl bg-cyan-400 py-3 font-semibold text-[#050810] transition active:scale-[0.99] disabled:opacity-50"
            >
              {placing ? (
                <Loader2 className="h-5 w-5 animate-spin" />
              ) : (
                <ShoppingBag className="h-5 w-5" />
              )}
              Order {lineCount} {lineCount === 1 ? "item" : "items"} ·{" "}
              {money(basket.goods_total_cents, currency)}
            </button>
            <p className="text-center text-xs text-white/30">
              {payHow === "online"
                ? "You will be taken to a secure payment page."
                : "Pay staff at the table when your food arrives."}{" "}
              No delivery fee.
            </p>
          </div>
        </div>
      )}

      {choosing && vendorId && (
        <ChoiceSheet
          key={choosing.item_id}
          item={choosing}
          currency={currency}
          vendorId={vendorId}
          lines={basket?.lines ?? []}
          busy={busyItem === choosing.item_id}
          error={error}
          onAdd={(qty, ids) => void addItem(choosing, qty, ids)}
          onClose={() => {
            setError(null);
            setChoosing(null);
          }}
        />
      )}
    </Shell>
  );
}

/** Phone-first: this page is only ever opened by a camera at a table. */
function Shell({ children }: { children: React.ReactNode }) {
  return (
    <main className="min-h-screen bg-[#050810]">
      <div className="mx-auto max-w-lg space-y-4 px-4 py-6">{children}</div>
    </main>
  );
}
