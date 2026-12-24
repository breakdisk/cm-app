-- Loyalty points on parcels and boxes a customer books. Separate from the move
-- ladder in promotions.tiers. Safe to run twice.

-- What the points rule needs to know about a shipment. NULL: not known, so it
-- earns nothing until an event or the history import says.
ALTER TABLE promotions.moves ADD COLUMN IF NOT EXISTS booking_kind       TEXT; -- parcel | box | move
ALTER TABLE promotions.moves ADD COLUMN IF NOT EXISTS cod                BOOLEAN;
ALTER TABLE promotions.moves ADD COLUMN IF NOT EXISTS booked_by_customer BOOLEAN;
ALTER TABLE promotions.moves ADD COLUMN IF NOT EXISTS cancelled_at       TIMESTAMPTZ;
-- Kept apart from completed_at, which drives referrals and the move ladder: an
-- import must not stop either from seeing its own completion event.
ALTER TABLE promotions.moves ADD COLUMN IF NOT EXISTS delivered_at       TIMESTAMPTZ;

-- Append only. The balance is the sum; the tier follows the sum of 'earned'.
CREATE TABLE IF NOT EXISTS promotions.point_entries (
    id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id   UUID        NOT NULL,
    account_id  UUID        NOT NULL,
    points      BIGINT      NOT NULL CHECK (points <> 0),
    kind        TEXT        NOT NULL CHECK (kind IN ('earned', 'spent', 'returned')),
    shipment_id UUID        NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT point_entries_once_per_shipment UNIQUE (shipment_id, kind)
);
CREATE INDEX IF NOT EXISTS point_entries_by_account
    ON promotions.point_entries (tenant_id, account_id, created_at DESC);

-- What a booking's spend answered, so a retry gets the same answer, also when
-- nothing was taken.
CREATE TABLE IF NOT EXISTS promotions.point_spends (
    shipment_id      UUID        PRIMARY KEY,
    tenant_id        UUID        NOT NULL,
    account_id       UUID        NOT NULL,
    gross_cents      BIGINT      NOT NULL,
    currency         TEXT        NOT NULL,
    redeem           BOOLEAN     NOT NULL,
    tier             TEXT        NOT NULL,
    percent          BIGINT      NOT NULL,
    tier_off_cents   BIGINT      NOT NULL,
    points_off_cents BIGINT      NOT NULL,
    points_spent     BIGINT      NOT NULL,
    balance          BIGINT      NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- A release that found no spend. A spend for this shipment that arrives later
-- takes nothing, or its points would never come back.
CREATE TABLE IF NOT EXISTS promotions.point_releases (
    shipment_id UUID        PRIMARY KEY,
    released_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- No row: the programme is on.
CREATE TABLE IF NOT EXISTS promotions.point_programs (
    tenant_id  UUID        PRIMARY KEY,
    enabled    BOOLEAN     NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
