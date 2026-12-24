-- The price a customer was shown, what kind of booking it was (parcel, box,
-- move) and the fragile tick, all fixed at booking.
-- Additive and safe to run twice. Older and merchant shipments keep NULL fees
-- and are billed as before. 0028 belongs to the store release (#225).
ALTER TABLE order_intake.shipments ADD COLUMN IF NOT EXISTS fee_cents     BIGINT CHECK (fee_cents >= 0);
ALTER TABLE order_intake.shipments ADD COLUMN IF NOT EXISTS fee_currency  TEXT;
ALTER TABLE order_intake.shipments ADD COLUMN IF NOT EXISTS fee_breakdown JSONB;
ALTER TABLE order_intake.shipments ADD COLUMN IF NOT EXISTS fragile       BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE order_intake.shipments ADD COLUMN IF NOT EXISTS booking_kind  TEXT
    CHECK (booking_kind IN ('parcel', 'box', 'move'));
