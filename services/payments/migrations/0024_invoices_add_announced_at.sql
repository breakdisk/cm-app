-- When `invoice.generated` was published for an invoice raised from a Kafka
-- event, so a retried event can finish an unpublished one without announcing
-- the others twice. NULL for invoices raised any other way. Additive: the
-- previous image never reads or writes it (ADR-0012).
ALTER TABLE payments.invoices
    ADD COLUMN IF NOT EXISTS announced_at TIMESTAMPTZ;
