import { useEffect, useState } from 'react';
import { getPrice, type Price, type PriceRequest } from '../../services/api/price';

/**
 * The server's price of the form as it is now, asked after a short pause.
 * Null request: nothing to price. An answer for an earlier form is dropped.
 */
export function usePrice(request: PriceRequest | null) {
  const key = request && JSON.stringify(request);
  const [answer, setAnswer] = useState<{ key: string; price?: Price } | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!key) { setAnswer(null); return; }
    let stale = false;
    const timer = setTimeout(() => {
      getPrice(JSON.parse(key))
        .then(price => { if (!stale) setAnswer({ key, price }); })
        .catch(() => { if (!stale) setAnswer({ key }); });
    }, 400);
    return () => { stale = true; clearTimeout(timer); };
  }, [key, attempt]);

  const current = key && answer?.key === key ? answer : null;
  return {
    key,
    price: current?.price ?? null,
    loading: !!key && !current,
    failed: !!current && !current.price,
    retry: () => { setAnswer(null); setAttempt(a => a + 1); },
    /** The price a refused booking came back with is the price now. */
    accept: (price: Price) => { if (key) setAnswer({ key, price }); },
  };
}
