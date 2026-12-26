-- Migration: 0034 — card payment of a box order. Safe to run twice.
ALTER TABLE order_intake.shipments ADD COLUMN IF NOT EXISTS checkout_url TEXT;

-- A cancellation's `shipment.cancelled`, stored with its timeline row and sent
-- by the status relay, so it cannot be lost between the two.
ALTER TABLE order_intake.shipment_events ADD COLUMN IF NOT EXISTS cancel_event JSONB;

-- The sweep of dispatch events still held.
CREATE INDEX IF NOT EXISTS idx_shipments_held_events
    ON order_intake.shipments (created_at)
    WHERE pending_dispatch_events IS NOT NULL;
