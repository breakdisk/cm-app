-- Neighborhood stores: the store projection, delivery jobs and an event outbox.

-- A queue row owned by a store job. No automatic assigner selects it.
ALTER TABLE dispatch.dispatch_queue DROP CONSTRAINT IF EXISTS dispatch_queue_status_check;
ALTER TABLE dispatch.dispatch_queue
    ADD CONSTRAINT dispatch_queue_status_check
    CHECK (status IN ('pending','dispatched','cancelled','held','partner_fulfilment'));

-- From partner.store.updated, newest version wins.
CREATE TABLE IF NOT EXISTS dispatch.store_projection (
    carrier_id               UUID             PRIMARY KEY,
    tenant_id                UUID             NOT NULL,
    name                     TEXT             NOT NULL,
    status                   TEXT             NOT NULL,
    lat                      DOUBLE PRECISION NOT NULL,
    lng                      DOUBLE PRECISION NOT NULL,
    daily_capacity           INT              NOT NULL,
    max_weight_g             BIGINT           NOT NULL,
    rate_id                  UUID,
    delivery_fee_cents       BIGINT,
    failed_attempt_fee_cents BIGINT,
    currency                 TEXT,
    version                  BIGINT           NOT NULL,
    updated_at               TIMESTAMPTZ      NOT NULL
);

CREATE TABLE IF NOT EXISTS dispatch.partner_delivery_jobs (
    id                       UUID             PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id                UUID             NOT NULL,
    shipment_id              UUID             NOT NULL,
    awb                      TEXT             NOT NULL,
    carrier_id               UUID             NOT NULL,
    hub_id                   UUID             NOT NULL,
    tote_id                  UUID,
    status                   TEXT             NOT NULL,
    -- The queue row's status before the reservation, put back on release.
    prior_queue_status       TEXT             NOT NULL,
    -- Delivery attempts made: counted when the parcel goes out.
    attempt_no               INT              NOT NULL DEFAULT 0,
    rider_user_id            UUID,
    route_id                 UUID,
    -- The rider's open driver task, cleared once its outcome is recorded.
    task_id                  UUID,
    -- Last custody state heard from hub-ops, and its version.
    parcel_status            TEXT,
    parcel_version           BIGINT           NOT NULL DEFAULT 0,
    rate_id                  UUID             NOT NULL,
    delivery_fee_cents       BIGINT           NOT NULL,
    failed_attempt_fee_cents BIGINT           NOT NULL,
    currency                 TEXT             NOT NULL,
    cod_amount_cents         BIGINT           NOT NULL DEFAULT 0,
    dest_lat                 DOUBLE PRECISION NOT NULL,
    dest_lng                 DOUBLE PRECISION NOT NULL,
    max_attempts             SMALLINT         NOT NULL DEFAULT 2,
    version                  BIGINT           NOT NULL DEFAULT 1,
    created_at               TIMESTAMPTZ      NOT NULL DEFAULT NOW(),
    updated_at               TIMESTAMPTZ      NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_one_open_partner_job
    ON dispatch.partner_delivery_jobs (shipment_id)
    WHERE status NOT IN ('delivered', 'returned', 'cancelled');
CREATE INDEX IF NOT EXISTS idx_partner_jobs_store
    ON dispatch.partner_delivery_jobs (tenant_id, carrier_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_partner_jobs_task
    ON dispatch.partner_delivery_jobs (task_id) WHERE task_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_partner_jobs_route
    ON dispatch.partner_delivery_jobs (route_id) WHERE route_id IS NOT NULL;

-- Events written in the same transaction as the change they report.
CREATE TABLE IF NOT EXISTS dispatch.outbox (
    seq          BIGSERIAL   PRIMARY KEY,
    tenant_id    UUID        NOT NULL,
    topic        TEXT        NOT NULL,
    msg_key      TEXT        NOT NULL,
    payload      JSONB       NOT NULL,
    task_id      UUID,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    published_at TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS idx_outbox_unpublished ON dispatch.outbox (seq) WHERE published_at IS NULL;

-- When a carrier was asked to take a shipment from the hub. It stays queued so
-- a person can still give it to a driver; nothing automatic may. On the row
-- itself, so that a claim waiting for the row's lock sees it.
ALTER TABLE dispatch.dispatch_queue ADD COLUMN IF NOT EXISTS carrier_asked_at TIMESTAMPTZ;
UPDATE dispatch.dispatch_queue q SET carrier_asked_at = h.handled_at
  FROM dispatch.handled_hub_dispatches h
 WHERE h.shipment_id = q.shipment_id AND h.tenant_id = q.tenant_id
   AND h.answer = 'carrier' AND q.carrier_asked_at IS NULL;

-- A reservation asks whether a carrier has the shipment.
CREATE INDEX IF NOT EXISTS idx_handled_hub_dispatches_shipment
    ON dispatch.handled_hub_dispatches (shipment_id);
