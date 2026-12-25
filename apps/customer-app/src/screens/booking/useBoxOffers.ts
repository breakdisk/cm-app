import { useEffect, useRef, useState } from 'react';
import { getBoxOffers, type BoxOffer, type BoxOfferRequest, type BoxOffers } from '../../services/api/boxOffers';

export type OfferStatus =
  /** Not asked: not a box to the Philippines, or offline. */
  | 'off'
  | 'checking'
  | 'failed'
  /** No partner rates: the usual price applies. */
  | 'none'
  | 'reason'
  | 'offers';

export const offerKey = (o: BoxOffer) => `${o.carrier_id}|${o.origin_name}|${o.currency}`;

/**
 * Partners' offers for the box as it is now, asked after a short pause, and the
 * one the customer chose. Null request: nothing to ask. An answer for an earlier
 * form is dropped.
 */
export function useBoxOffers(request: BoxOfferRequest | null) {
  const key = request && JSON.stringify(request);
  const [answer, setAnswer] = useState<{ key: string; data?: BoxOffers; refused?: boolean } | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [picked, setPicked] = useState<BoxOffer | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [askProvince, setAskProvince] = useState(false);
  const pickedRef = useRef<BoxOffer | null>(null);
  const noRates = useRef(false);

  const choose = (offer: BoxOffer | null) => { pickedRef.current = offer; setPicked(offer); };

  useEffect(() => {
    if (!key) { setAnswer(null); return; }
    let stale = false;
    const settle = (data: BoxOffers) => {
      noRates.current = !data.has_rates;
      const before = pickedRef.current;
      const still = before && data.offers.find(o => offerKey(o) === offerKey(before));
      const only = data.offers.length === 1 ? data.offers[0] : null;
      const next = (data.has_rates && (still || only)) || null;
      if (before && !still && data.has_rates) {
        setNotice(`${before.carrier_name} is no longer offered for this booking.`
          + (only ? ` ${only.carrier_name} is selected now.` : data.offers.length ? ' Please choose again.' : ''));
      } else if (next || !data.has_rates) {
        setNotice(null);
      }
      if (data.reason === 'zone') setAskProvince(true);
      choose(next);
      setAnswer({ key, data });
    };
    const timer = setTimeout(() => {
      getBoxOffers(JSON.parse(key))
        .then(data => { if (!stale) settle(data); })
        .catch(e => { if (!stale) setAnswer({ key, refused: e?.status === 403 }); });
    }, 400);
    return () => { stale = true; clearTimeout(timer); };
  }, [key, attempt]);

  const current = key && answer?.key === key ? answer : null;
  const data = current?.data;
  const status: OfferStatus =
    !key ? 'off'
    : !current ? (noRates.current ? 'none' : 'checking')
    : !data ? 'failed'
    : !data.has_rates ? 'none'
    : data.offers.length ? 'offers'
    : 'reason';
  const offers = data?.has_rates ? data.offers : [];
  const chosen = status === 'offers' && picked
    ? offers.find(o => offerKey(o) === offerKey(picked)) ?? null
    : null;

  return {
    status,
    offers,
    reason: data?.reason ?? null,
    /** Failed because of who is signed in: asking again does not help. */
    refused: !!current?.refused,
    chosen,
    notice,
    askProvince,
    /** A partner is needed and there is none yet: no price, no next step. */
    blocked: status === 'checking' || status === 'failed' || status === 'reason'
      || (status === 'offers' && !chosen),
    choose: (offer: BoxOffer) => { setNotice(null); choose(offer); },
    retry: () => { setAnswer(null); setAttempt(a => a + 1); },
    reset: () => {
      choose(null); setNotice(null); setAskProvince(false); setAnswer(null); noRates.current = false;
    },
  };
}
