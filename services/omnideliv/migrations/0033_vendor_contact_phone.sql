-- A phone a store can be alerted on (ADR-0017 tier 2: WhatsApp / SMS).
--
-- Until now a vendor had no phone and no email, so no channel outside the
-- console could address it at all.
--
-- `contact_phone_verified_at` is the verified flag: NULL means unverified, and
-- an unverified phone is never sent to. A number typed into a form is a claim
-- -- a typo would deliver one store's orders to a stranger's phone.
--
-- `contact_phone_verification_method` records HOW it was verified, because the
-- ADR requires a verification made through a weak path (identity's OTP route
-- while AUTH__ALLOW_DEV_OTP is on) to stay distinguishable from a real one. It
-- is deliberately not an enumerated CHECK: a later OTP path adds a value, and a
-- closed list would make that a migration.
--
-- Changing or clearing the phone drops the verification; the repository does it
-- in the same UPDATE as the number.
--
-- Nothing is backfilled. Every existing vendor starts with no phone, which is a
-- degraded tier rather than an outage: the console queue is the record.
ALTER TABLE omnideliv.vendors
    ADD COLUMN IF NOT EXISTS contact_phone                     TEXT,
    ADD COLUMN IF NOT EXISTS contact_phone_verified_at         TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS contact_phone_verification_method TEXT,
    ADD COLUMN IF NOT EXISTS contact_phone_verified_by         UUID;

-- Dropped first, as 0024 and 0030 do: CI applies every migration twice (once by
-- sqlx-cli, once by the service's own runner), so each must be re-runnable.
ALTER TABLE omnideliv.vendors
    DROP CONSTRAINT IF EXISTS vendors_contact_phone_e164,
    DROP CONSTRAINT IF EXISTS vendors_contact_phone_verified_complete;

-- E.164: `+`, a country code that does not start with 0, 8-15 digits in all.
ALTER TABLE omnideliv.vendors
    ADD CONSTRAINT vendors_contact_phone_e164
        CHECK (contact_phone IS NULL OR contact_phone ~ '^\+[1-9][0-9]{7,14}$');

-- Verified means there is a number, and a record of how it was checked.
ALTER TABLE omnideliv.vendors
    ADD CONSTRAINT vendors_contact_phone_verified_complete
        CHECK (contact_phone_verified_at IS NULL
               OR (contact_phone IS NOT NULL
                   AND contact_phone_verification_method IS NOT NULL));
