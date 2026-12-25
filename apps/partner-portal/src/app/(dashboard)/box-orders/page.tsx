"use client";
/** /box-orders: this partner's box orders. */
import { useCallback } from "react";
import { BoxOrdersView } from "@/components/box-orders/BoxOrdersView";
import { useCarrier } from "@/contexts/carrier-context";

export default function BoxOrdersPage() {
  const { carrier, carrierId } = useCarrier();
  const name = carrier?.name ?? "";
  // A partner books for itself only.
  const loadPartners = useCallback(
    async () => (carrierId ? [{ id: carrierId, name }] : []),
    [carrierId, name],
  );
  return <BoxOrdersView loadPartners={loadPartners} />;
}
