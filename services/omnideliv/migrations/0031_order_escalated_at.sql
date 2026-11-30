-- One escalation per stuck order -- mirrors 0026 (vendor legs).
--
-- The recovery sweep's Escalate arm had no memory: an order nobody took was
-- re-escalated on every 60-second tick, writing an ORDER_ESCALATED telemetry
-- row and an error log line per minute per order, forever, with no ops action
-- available. This stamp lets the sweep act once.
--
-- A bookkeeping stamp beside `status`, not a rung of the state machine: the
-- order's status and payment_status are untouched by escalation. Cleared by the
-- ops re-offer action so the ladder can escalate the order again if nobody
-- takes it.

ALTER TABLE omnideliv.orders
    ADD COLUMN IF NOT EXISTS escalated_at TIMESTAMPTZ;

-- Serves the ops queue (`escalated_at IS NOT NULL`, oldest first).
CREATE INDEX IF NOT EXISTS idx_orders_escalated
    ON omnideliv.orders (escalated_at)
    WHERE escalated_at IS NOT NULL AND status IN ('placed', 'awaiting_courier');
