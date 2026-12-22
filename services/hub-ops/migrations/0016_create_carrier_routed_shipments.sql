-- Shipments deconsolidation handed to carrier routing. A store cannot take one.
-- Records the decision, not that the request was published.
CREATE TABLE IF NOT EXISTS hub_ops.carrier_routed_shipments (
    tenant_id   UUID        NOT NULL,
    shipment_id UUID        NOT NULL,
    hub_id      UUID        NOT NULL,
    routed_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, shipment_id)
);
