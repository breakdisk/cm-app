-- A receipt for a price fixed at booking is that price: no tax is added on top.
-- Existing invoices keep FALSE and total as they did. Safe to run twice.
ALTER TABLE payments.invoices ADD COLUMN IF NOT EXISTS tax_included BOOLEAN NOT NULL DEFAULT FALSE;
