-- Dine-in table settlement.
--
-- 1. `cash_held`: a table that paid cash paid the store directly. The store's
--    ledger records the gross goods and commission like any other leg, then
--    takes the goods back out, leaving the commission it owes the platform.
--
-- 2. An index on `leg_id`, because crediting a served leg is now guarded by
--    "has this leg been credited already, in any period" and that question is
--    asked on every settlement sweep.
--
-- The CHECK is dropped and re-added rather than altered: PostgreSQL cannot
-- alter a CHECK in place. Every existing row already satisfies the wider set,
-- so re-adding it cannot fail on live data.

-- Drop whichever CHECK constrains `kind`, by what it checks rather than by
-- the name we expect it to have: if the old one survived under another name,
-- every `cash_held` insert would still be refused by it after this migration
-- reported success.
DO $$
DECLARE c TEXT;
BEGIN
    FOR c IN
        SELECT con.conname
          FROM pg_constraint con
          JOIN pg_class rel      ON rel.oid = con.conrelid
          JOIN pg_namespace nsp  ON nsp.oid = rel.relnamespace
         WHERE nsp.nspname = 'omnideliv'
           AND rel.relname = 'vendor_ledger_entries'
           AND con.contype = 'c'
           AND pg_get_constraintdef(con.oid) LIKE '%kind%'
    LOOP
        EXECUTE format('ALTER TABLE omnideliv.vendor_ledger_entries DROP CONSTRAINT %I', c);
    END LOOP;
END $$;

ALTER TABLE omnideliv.vendor_ledger_entries
    ADD CONSTRAINT vendor_ledger_entries_kind_check
    CHECK (kind IN ('goods_credit','commission_debit','adjustment','payout','cash_held'));

CREATE INDEX IF NOT EXISTS idx_vendor_entry_leg
    ON omnideliv.vendor_ledger_entries (leg_id)
    WHERE leg_id IS NOT NULL;
