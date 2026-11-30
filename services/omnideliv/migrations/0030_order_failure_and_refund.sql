-- Failed deliveries and the refund that follows them (courier exceptions
-- Phase 2/3, the "refund trap").
--
-- The card is captured when a courier claims the job. If delivery then fails,
-- ops closes the courier's exception as failed and the customer's money must
-- go back. This migration adds the states and columns for that.
--
--   orders.status          + 'failed'          terminal; the goods never arrived
--   orders.payment_status  + 'refund_pending'  refund asked of payments, not yet confirmed
--                          + 'refunded'        payments confirmed the money is back
--
-- Idempotent: the CHECKs are dropped by their generated names and re-added.

ALTER TABLE omnideliv.orders
    DROP CONSTRAINT IF EXISTS orders_status_check;
ALTER TABLE omnideliv.orders
    ADD CONSTRAINT orders_status_check
    CHECK (status IN ('placed','awaiting_courier','collecting','delivering','delivered','cancelled','failed'));

ALTER TABLE omnideliv.orders
    DROP CONSTRAINT IF EXISTS orders_payment_status_check;
ALTER TABLE omnideliv.orders
    ADD CONSTRAINT orders_payment_status_check
    CHECK (payment_status IN ('pending','authorized','captured','voided','failed','refund_pending','refunded'));

ALTER TABLE omnideliv.orders
    -- Set while a courier's exception report is open and ops has not decided.
    -- A flag only: no status or money moves while it is set.
    ADD COLUMN IF NOT EXISTS exception_open_at TIMESTAMPTZ,
    -- What payments confirmed it refunded (payment.intent.refunded).
    ADD COLUMN IF NOT EXISTS refunded_cents    BIGINT CHECK (refunded_cents IS NULL OR refunded_cents >= 0),
    -- The courier's exception reason (wire string) for a failed order.
    ADD COLUMN IF NOT EXISTS failure_reason    TEXT;

-- The recovery sweep's refund retry: failed or cancelled orders whose captured
-- payment has not yet been (confirmed) returned. Tiny in steady state.
CREATE INDEX IF NOT EXISTS idx_orders_refund_outstanding
    ON omnideliv.orders (placed_at)
    WHERE status IN ('failed', 'cancelled') AND payment_status IN ('captured', 'refund_pending');

-- Ops queue: orders with an open courier exception.
CREATE INDEX IF NOT EXISTS idx_orders_exception_open
    ON omnideliv.orders (exception_open_at)
    WHERE exception_open_at IS NOT NULL;
