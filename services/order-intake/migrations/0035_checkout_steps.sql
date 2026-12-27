-- Migration: 0035 — how far a checkout got, with no account, name or phone.
-- Safe to run twice.

CREATE TABLE IF NOT EXISTS order_intake.checkout_steps (
    id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id   UUID        NOT NULL,
    checkout_id UUID        NOT NULL,
    screen      TEXT        NOT NULL,
    step        TEXT        NOT NULL,
    offer       TEXT        NOT NULL DEFAULT '',
    currency    TEXT,
    total_cents BIGINT,
    at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, checkout_id, step, offer)
);

CREATE INDEX IF NOT EXISTS idx_checkout_steps_tenant ON order_intake.checkout_steps (tenant_id, at);
-- For dropping old rows, across companies.
CREATE INDEX IF NOT EXISTS idx_checkout_steps_at ON order_intake.checkout_steps (at);
