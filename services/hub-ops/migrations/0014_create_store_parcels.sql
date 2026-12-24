-- Custody of parcels handed to neighborhood stores.
-- Contract: docs/superpowers/plans/2026-12-22-neighborhood-store-delivery-mvp.md

-- What carrier last said about a store (PARTNER_STORE_UPDATED).
CREATE TABLE IF NOT EXISTS hub_ops.store_projection (
    tenant_id   UUID        NOT NULL,
    carrier_id  UUID        NOT NULL,
    name        TEXT        NOT NULL,
    status      TEXT        NOT NULL,
    version     BIGINT      NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (tenant_id, carrier_id)
);

CREATE TABLE IF NOT EXISTS hub_ops.store_parcels (
    id            UUID        PRIMARY KEY,
    tenant_id     UUID        NOT NULL,
    shipment_id   UUID        NOT NULL,
    awb           TEXT        NOT NULL,
    hub_id        UUID        NOT NULL REFERENCES hub_ops.hubs(id),
    carrier_id    UUID        NOT NULL,
    job_id        UUID        NOT NULL,
    status        TEXT        NOT NULL CHECK (status IN (
                      'assigned','in_transit','received','with_rider','delivered',
                      'failed','return_pending','returned','missing','damaged')),
    -- Grows by one per custody change; published with every event.
    version       BIGINT      NOT NULL DEFAULT 1,
    -- Dispatch's side of the job, from PARTNER_JOB_CHANGED.
    job_status    TEXT        NOT NULL DEFAULT 'reserved',
    job_version   BIGINT      NOT NULL DEFAULT 0,
    rider_user_id UUID,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, job_id)
);

CREATE UNIQUE INDEX IF NOT EXISTS store_parcels_one_open_per_shipment
    ON hub_ops.store_parcels (tenant_id, shipment_id)
    WHERE status NOT IN ('delivered','returned');
CREATE INDEX IF NOT EXISTS store_parcels_awb
    ON hub_ops.store_parcels (tenant_id, awb);
CREATE INDEX IF NOT EXISTS store_parcels_by_store
    ON hub_ops.store_parcels (tenant_id, carrier_id, created_at DESC);
CREATE INDEX IF NOT EXISTS store_parcels_recent
    ON hub_ops.store_parcels (tenant_id, created_at DESC);

CREATE TABLE IF NOT EXISTS hub_ops.store_custody_events (
    id               UUID        PRIMARY KEY,
    tenant_id        UUID        NOT NULL,
    store_parcel_id  UUID        NOT NULL REFERENCES hub_ops.store_parcels(id),
    -- NULL for a change made by an event rather than a person.
    client_ref       TEXT,
    action           TEXT        NOT NULL,
    from_status      TEXT,
    to_status        TEXT        NOT NULL,
    version          BIGINT      NOT NULL,
    rider_user_id    UUID,
    actor_id         UUID,
    actor_type       TEXT        NOT NULL CHECK (actor_type IN ('hub','store','system')),
    device_timestamp TIMESTAMPTZ,
    occurred_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    note             TEXT,
    UNIQUE (store_parcel_id, client_ref),
    UNIQUE (store_parcel_id, version)
);

-- Append-only. A trigger, not a REVOKE: the service connects as the table owner,
-- which grants do not bind.
CREATE OR REPLACE FUNCTION hub_ops.refuse_custody_change() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'hub_ops.store_custody_events is append-only';
END; $$;

CREATE TRIGGER trg_store_custody_no_change
    BEFORE UPDATE OR DELETE ON hub_ops.store_custody_events
    FOR EACH ROW EXECUTE FUNCTION hub_ops.refuse_custody_change();
CREATE TRIGGER trg_store_custody_no_truncate
    BEFORE TRUNCATE ON hub_ops.store_custody_events
    FOR EACH STATEMENT EXECUTE FUNCTION hub_ops.refuse_custody_change();

-- STORE_PARCEL_CHANGED events not yet acknowledged by the broker. Written with
-- the change, deleted once published.
CREATE TABLE IF NOT EXISTS hub_ops.store_parcel_outbox (
    event_id         UUID        PRIMARY KEY,
    tenant_id        UUID        NOT NULL,
    store_parcel_id  UUID        NOT NULL,
    shipment_id      UUID        NOT NULL,
    version          BIGINT      NOT NULL,
    payload          JSONB       NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS store_parcel_outbox_parcel
    ON hub_ops.store_parcel_outbox (store_parcel_id, version);
CREATE INDEX IF NOT EXISTS store_parcel_outbox_age
    ON hub_ops.store_parcel_outbox (created_at);
