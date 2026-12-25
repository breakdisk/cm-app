import { useEffect, useState } from 'react';
import { listBoxOrders } from '../../services/api/boxOrders';

/**
 * True once the server has answered that it has box orders. Until then, and on
 * any failure, the feature stays out of sight.
 */
export function useBoxOrdersSupported(enabled = true): boolean {
  const [supported, setSupported] = useState(false);
  useEffect(() => {
    if (!enabled || supported) return;
    let stale = false;
    listBoxOrders({ limit: 1 })
      .then((list) => { if (!stale) setSupported(list !== null); })
      .catch(() => {});
    return () => { stale = true; };
  }, [enabled, supported]);
  return supported;
}
