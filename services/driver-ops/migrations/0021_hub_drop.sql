-- Migration: 0021 - the first driver's hub drop (neighborhood stores)
--
-- A normal booking gives one driver the pickup and the delivery. In a tenant
-- with an active store, the hub's inbound scan ends that driver's delivery leg
-- as `handed_to_hub`: not completed, not failed. The pickup fee is copied onto
-- the closed task.

ALTER TABLE driver_ops.tasks DROP CONSTRAINT IF EXISTS tasks_status_check;
ALTER TABLE driver_ops.tasks
    ADD CONSTRAINT tasks_status_check
    CHECK (status IN ('pending', 'in_progress', 'completed', 'failed', 'skipped', 'cancelled', 'handed_to_hub'));

ALTER TABLE driver_ops.tasks
    ADD COLUMN IF NOT EXISTS hub_drop_fee_cents    BIGINT,
    ADD COLUMN IF NOT EXISTS hub_drop_fee_currency TEXT;

-- The fee is paid once per shipment, whatever else goes wrong.
CREATE UNIQUE INDEX IF NOT EXISTS tasks_hub_drop_fee_once
    ON driver_ops.tasks (shipment_id) WHERE hub_drop_fee_cents IS NOT NULL;

-- Projection of carrier's store profiles: enough to ask "any active store?".
CREATE TABLE IF NOT EXISTS driver_ops.partner_stores (
    tenant_id  UUID        NOT NULL,
    carrier_id UUID        NOT NULL,
    status     TEXT        NOT NULL,
    version    BIGINT      NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (tenant_id, carrier_id)
);

-- The hub scan can be read before the driver's app has synced the pickup.
CREATE TABLE IF NOT EXISTS driver_ops.hub_inbound_scans (
    tenant_id   UUID        NOT NULL,
    shipment_id UUID        NOT NULL,
    received_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, shipment_id)
);

CREATE TABLE IF NOT EXISTS driver_ops.hub_drop_fees (
    id             UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id      UUID        NOT NULL,
    amount_cents   BIGINT      NOT NULL CHECK (amount_cents >= 0),
    currency       TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    effective_from TIMESTAMPTZ NOT NULL,
    created_by     UUID        NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

CREATE INDEX IF NOT EXISTS hub_drop_fees_by_tenant
    ON driver_ops.hub_drop_fees (tenant_id, effective_from DESC, created_at DESC);

CREATE OR REPLACE FUNCTION driver_ops.hub_drop_fees_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'driver_ops.hub_drop_fees is append-only';
END $$;

DROP TRIGGER IF EXISTS hub_drop_fees_append_only ON driver_ops.hub_drop_fees;
CREATE TRIGGER hub_drop_fees_append_only
    BEFORE UPDATE OR DELETE ON driver_ops.hub_drop_fees
    FOR EACH ROW EXECUTE FUNCTION driver_ops.hub_drop_fees_append_only();
