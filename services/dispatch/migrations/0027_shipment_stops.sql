-- Parcels staff stopped at a hub or a store: who, why, and where it was. The
-- row is the audit record and the answer a repeated request gets back.
CREATE TABLE IF NOT EXISTS dispatch.shipment_stops (
    shipment_id UUID        PRIMARY KEY,
    tenant_id   UUID        NOT NULL,
    actor_id    UUID        NOT NULL,
    reason_code TEXT        NOT NULL CHECK (reason_code IN
        ('customer_request', 'merchant_request', 'wrong_address', 'unreachable', 'damaged', 'other')),
    note        TEXT        CHECK (char_length(note) <= 500),
    held_by     TEXT        NOT NULL CHECK (held_by IN ('hub', 'store')),
    stopped_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- The service connects as the owner, so a grant would not bind it.
CREATE OR REPLACE FUNCTION dispatch.shipment_stops_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'dispatch.shipment_stops is append-only';
END $$;

DROP TRIGGER IF EXISTS shipment_stops_no_change ON dispatch.shipment_stops;
CREATE TRIGGER shipment_stops_no_change
    BEFORE UPDATE OR DELETE ON dispatch.shipment_stops
    FOR EACH ROW EXECUTE FUNCTION dispatch.shipment_stops_append_only();

DROP TRIGGER IF EXISTS shipment_stops_no_truncate ON dispatch.shipment_stops;
CREATE TRIGGER shipment_stops_no_truncate
    BEFORE TRUNCATE ON dispatch.shipment_stops
    FOR EACH STATEMENT EXECUTE FUNCTION dispatch.shipment_stops_append_only();
