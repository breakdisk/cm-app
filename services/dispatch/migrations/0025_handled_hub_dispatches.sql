-- hub.shipment.dispatch_requested events already given a driver or a carrier, so
-- a retry or a replay neither assigns a second driver nor books a carrier twice.
CREATE TABLE IF NOT EXISTS dispatch.handled_hub_dispatches (
    event_id    UUID        PRIMARY KEY,
    tenant_id   UUID        NOT NULL,
    shipment_id UUID        NOT NULL,
    answer      TEXT        NOT NULL CHECK (answer IN ('driver', 'carrier')),
    handled_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
