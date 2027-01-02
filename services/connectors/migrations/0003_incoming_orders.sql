-- Shop orders, written down before the shop is told "received".
--
-- The shop sends an order once. Until now a failure after that point lost it.

CREATE TABLE IF NOT EXISTS connectors.incoming_orders (
    -- Also the idempotency key order-intake books under.
    id                UUID        PRIMARY KEY,
    tenant_id         UUID        NOT NULL,
    platform          TEXT        NOT NULL,
    -- WooCommerce numbers its orders from 1 in every shop, so an order number
    -- only means something together with its shop.
    shop              TEXT        NOT NULL,
    external_order_id TEXT        NOT NULL,
    order_number      TEXT        NOT NULL,
    -- The body as it was sent. Personal data: removed once booked or dismissed.
    payload           BYTEA,
    status            TEXT        NOT NULL DEFAULT 'waiting'
        CHECK (status IN ('waiting', 'needs_attention', 'booked', 'dismissed')),
    attempts          INT         NOT NULL DEFAULT 0,
    -- Moved ahead when an attempt starts, so an attempt that dies is repeated.
    next_attempt_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    reason            TEXT,
    awb               TEXT,
    received_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT uq_incoming_order UNIQUE (tenant_id, platform, shop, external_order_id),
    CONSTRAINT incoming_order_payload_while_open
        CHECK (payload IS NOT NULL OR status IN ('booked', 'dismissed'))
);

CREATE INDEX IF NOT EXISTS idx_incoming_orders_due
    ON connectors.incoming_orders (next_attempt_at)
    WHERE status = 'waiting';

CREATE INDEX IF NOT EXISTS idx_incoming_orders_open
    ON connectors.incoming_orders (tenant_id, received_at DESC)
    WHERE status IN ('waiting', 'needs_attention');
