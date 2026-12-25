-- A partner's Balikbayan box rate card, one whole document per save. The highest
-- version is the current one; earlier versions are kept as the price history.
CREATE TABLE IF NOT EXISTS carrier.box_rate_cards (
    id         UUID        PRIMARY KEY,
    tenant_id  UUID        NOT NULL,
    carrier_id UUID        NOT NULL REFERENCES carrier.carriers(id),
    version    INT         NOT NULL CHECK (version >= 1),
    rates      JSONB       NOT NULL,
    created_by UUID        NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (carrier_id, version)
);

CREATE OR REPLACE FUNCTION carrier.box_rate_cards_append_only()
RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'carrier.box_rate_cards is append-only';
END;
$$;
DROP TRIGGER IF EXISTS box_rate_cards_no_change ON carrier.box_rate_cards;
CREATE TRIGGER box_rate_cards_no_change
    BEFORE UPDATE OR DELETE ON carrier.box_rate_cards
    FOR EACH ROW EXECUTE FUNCTION carrier.box_rate_cards_append_only();
