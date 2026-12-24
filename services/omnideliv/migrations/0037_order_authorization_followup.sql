-- What a landed card hold still owes: the notice to the stores and the courier
-- offer. Raised before `payment_status` becomes `authorized`, so an offer that
-- fails is finished by the recovery sweep instead of stranding the order.
-- Existing rows owe nothing.
ALTER TABLE omnideliv.orders
    ADD COLUMN IF NOT EXISTS stores_untold BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS offer_owed    BOOLEAN NOT NULL DEFAULT FALSE;

CREATE INDEX IF NOT EXISTS idx_order_authorization_owed
    ON omnideliv.orders (placed_at)
    WHERE stores_untold OR offer_owed;
