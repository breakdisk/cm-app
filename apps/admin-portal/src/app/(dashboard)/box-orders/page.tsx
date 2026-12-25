"use client";
/** Admin Portal — Box Orders for the whole company. Staff choose the partner. */
import { BoxOrdersView } from "@/components/box-orders/BoxOrdersView";
import { createCarriersApi } from "@/lib/api/carriers";

async function loadPartners() {
  const body = await createCarriersApi().listCarriers({ status: "active" });
  return (body.carriers ?? body.data ?? []).map((c) => ({ id: c.id, name: c.name }));
}

export default function BoxOrdersPage() {
  return (
    <div className="p-4 sm:p-6">
      <BoxOrdersView loadPartners={loadPartners} />
    </div>
  );
}
