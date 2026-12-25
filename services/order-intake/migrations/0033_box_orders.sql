-- Migration: 0033 — box orders: packing delivered first, boxes sent later.
-- Safe to run twice.

-- NOT VALID: the list only grows, as in 0030.
ALTER TABLE order_intake.shipments
    DROP CONSTRAINT IF EXISTS shipments_service_type_check,
    ADD CONSTRAINT shipments_service_type_check
        CHECK (service_type IN ('standard','express','same_day','balikbayan','international','home_move','packing_delivery'))
        NOT VALID;

ALTER TABLE order_intake.shipments
    ADD COLUMN IF NOT EXISTS visit_on     DATE,
    ADD COLUMN IF NOT EXISTS freight_mode TEXT;

CREATE TABLE IF NOT EXISTS order_intake.box_orders (
    id                  UUID        PRIMARY KEY,
    tenant_id           UUID        NOT NULL,
    account_id          UUID        NOT NULL,
    carrier_id          UUID        NOT NULL,
    carrier_name        TEXT        NOT NULL,
    origin_name         TEXT        NOT NULL,
    currency            TEXT        NOT NULL,
    rate_version        INT         NOT NULL,
    has_packing         BOOLEAN     NOT NULL,
    taken_off_shipping  BOOLEAN     NOT NULL,
    customer_name       TEXT        NOT NULL,
    customer_phone      TEXT        NOT NULL,
    customer_email      TEXT,
    address             JSONB       NOT NULL,
    visit_on            DATE,
    packing_total_cents BIGINT      NOT NULL DEFAULT 0,
    packing_rows        JSONB       NOT NULL DEFAULT '[]',
    packing_shipment_id UUID,
    idempotency_key     TEXT        NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    cancelled_at        TIMESTAMPTZ,
    closed_at           TIMESTAMPTZ
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_box_orders_idempotency
    ON order_intake.box_orders (tenant_id, idempotency_key);
CREATE INDEX IF NOT EXISTS idx_box_orders_carrier ON order_intake.box_orders (tenant_id, carrier_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_box_orders_account ON order_intake.box_orders (tenant_id, account_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_box_orders_phone   ON order_intake.box_orders (tenant_id, customer_phone);

-- One row per physical box. It goes into at most one shipment: claimed first,
-- then attached.
CREATE TABLE IF NOT EXISTS order_intake.box_order_boxes (
    id           UUID        PRIMARY KEY,
    tenant_id    UUID        NOT NULL,
    order_id     UUID        NOT NULL REFERENCES order_intake.box_orders(id) ON DELETE CASCADE,
    position     INT         NOT NULL,
    size_id      TEXT        NOT NULL,
    size_name    TEXT        NOT NULL,
    credit_cents BIGINT      NOT NULL DEFAULT 0,
    claimed_by   TEXT,
    claimed_at   TIMESTAMPTZ,
    shipment_id  UUID
);

CREATE INDEX IF NOT EXISTS idx_box_order_boxes_order    ON order_intake.box_order_boxes (order_id, position);
CREATE INDEX IF NOT EXISTS idx_box_order_boxes_shipment ON order_intake.box_order_boxes (shipment_id);
