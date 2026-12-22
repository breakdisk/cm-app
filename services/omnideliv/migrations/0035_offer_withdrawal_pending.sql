-- Set when withdrawing an ended order's courier offers failed; the recovery
-- sweep retries and clears it.
ALTER TABLE omnideliv.orders
    ADD COLUMN IF NOT EXISTS offer_withdrawal_pending BOOLEAN NOT NULL DEFAULT FALSE;

CREATE INDEX IF NOT EXISTS idx_orders_offer_withdrawal_pending
    ON omnideliv.orders (placed_at) WHERE offer_withdrawal_pending;
