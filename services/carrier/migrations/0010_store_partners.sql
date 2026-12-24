-- Neighborhood stores. A store is a carriers row plus this profile. The profile
-- alone carries its status: the carriers row stays 'pending_verification'.
CREATE TABLE IF NOT EXISTS carrier.store_partner_profiles (
    carrier_id        UUID        PRIMARY KEY REFERENCES carrier.carriers(id),
    tenant_id         UUID        NOT NULL,
    origin_product    TEXT        NOT NULL,
    origin_ref        UUID        NOT NULL,
    status            TEXT        NOT NULL
                      CHECK (status IN ('applied', 'active', 'paused', 'suspended', 'offboarded')),
    lat               DOUBLE PRECISION NOT NULL CHECK (lat BETWEEN -90 AND 90),
    lng               DOUBLE PRECISION NOT NULL CHECK (lng BETWEEN -180 AND 180),
    daily_capacity    INT         NOT NULL CHECK (daily_capacity BETWEEN 1 AND 10000),
    max_weight_g      BIGINT      NOT NULL CHECK (max_weight_g BETWEEN 1 AND 1000000),
    idempotency_key   TEXT        NOT NULL,
    request_hash      TEXT        NOT NULL,
    version           BIGINT      NOT NULL DEFAULT 0,
    -- When the next not-yet-published rate takes effect.
    next_rate_at      TIMESTAMPTZ,
    status_reason     TEXT,
    status_changed_by UUID,
    created_by        UUID        NOT NULL,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, origin_product, origin_ref),
    UNIQUE (tenant_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS store_partner_profiles_list
    ON carrier.store_partner_profiles (tenant_id, created_at DESC);
CREATE INDEX IF NOT EXISTS store_partner_profiles_due
    ON carrier.store_partner_profiles (next_rate_at) WHERE next_rate_at IS NOT NULL;

CREATE TABLE IF NOT EXISTS carrier.store_partner_rates (
    id                       UUID        PRIMARY KEY,
    seq                      BIGSERIAL   NOT NULL,
    tenant_id                UUID        NOT NULL,
    carrier_id               UUID        NOT NULL REFERENCES carrier.store_partner_profiles(carrier_id),
    delivery_fee_cents       BIGINT      NOT NULL CHECK (delivery_fee_cents BETWEEN 1 AND 10000000),
    failed_attempt_fee_cents BIGINT      NOT NULL CHECK (failed_attempt_fee_cents BETWEEN 0 AND 10000000),
    currency                 TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    effective_from           TIMESTAMPTZ NOT NULL,
    created_by               UUID        NOT NULL,
    created_at               TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS store_partner_rates_in_force
    ON carrier.store_partner_rates (tenant_id, carrier_id, effective_from DESC, seq DESC);

CREATE OR REPLACE FUNCTION carrier.store_partner_rates_append_only()
RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'carrier.store_partner_rates is append-only';
END;
$$;
DROP TRIGGER IF EXISTS store_partner_rates_no_change ON carrier.store_partner_rates;
CREATE TRIGGER store_partner_rates_no_change
    BEFORE UPDATE OR DELETE ON carrier.store_partner_rates
    FOR EACH ROW EXECUTE FUNCTION carrier.store_partner_rates_append_only();
DROP TRIGGER IF EXISTS store_partner_rates_no_truncate ON carrier.store_partner_rates;
CREATE TRIGGER store_partner_rates_no_truncate
    BEFORE TRUNCATE ON carrier.store_partner_rates
    FOR EACH STATEMENT EXECUTE FUNCTION carrier.store_partner_rates_append_only();

-- Users this service has linked to a store. Identity owns the membership itself.
CREATE TABLE IF NOT EXISTS carrier.store_partner_members (
    tenant_id  UUID        NOT NULL,
    carrier_id UUID        NOT NULL REFERENCES carrier.store_partner_profiles(carrier_id),
    user_id    UUID        NOT NULL,
    role       TEXT        NOT NULL CHECK (role IN ('store_manager', 'store_clerk', 'store_rider')),
    linked_by  UUID        NOT NULL,
    linked_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, carrier_id, user_id, role)
);

-- PARTNER_STORE_UPDATED, written with the change and deleted once published.
CREATE TABLE IF NOT EXISTS carrier.store_partner_outbox (
    event_id   UUID        PRIMARY KEY,
    tenant_id  UUID        NOT NULL,
    carrier_id UUID        NOT NULL,
    version    BIGINT      NOT NULL,
    payload    JSONB       NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (carrier_id, version)
);
CREATE INDEX IF NOT EXISTS store_partner_outbox_age ON carrier.store_partner_outbox (created_at);

-- A store and a carrier created at the same moment must not both take one
-- contact email. Store writes hold this lock while they check every carriers
-- row; other writes take it here and are refused only for an address a store
-- holds, so nothing changes in a tenant without stores.
CREATE OR REPLACE FUNCTION carrier.carriers_store_email_guard()
RETURNS TRIGGER LANGUAGE plpgsql AS $$
DECLARE
    mail TEXT := lower(btrim(NEW.contact_email));
BEGIN
    -- A save that keeps the address (an upsert fires this as an insert too).
    IF EXISTS (SELECT 1 FROM carrier.carriers
                WHERE id = NEW.id AND lower(btrim(contact_email)) = mail) THEN
        RETURN NEW;
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('carrier-email:' || NEW.tenant_id::text || ':' || mail, 0));
    IF EXISTS (SELECT 1 FROM carrier.store_partner_profiles p
                 JOIN carrier.carriers c ON c.id = p.carrier_id
                WHERE p.tenant_id = NEW.tenant_id AND c.id <> NEW.id
                  AND lower(btrim(c.contact_email)) = mail) THEN
        RAISE EXCEPTION 'contact email is already used by a store'
            USING ERRCODE = 'unique_violation', CONSTRAINT = 'carrier_contact_email_store';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS carriers_store_email_guard ON carrier.carriers;
CREATE TRIGGER carriers_store_email_guard
    BEFORE INSERT OR UPDATE OF contact_email ON carrier.carriers
    FOR EACH ROW EXECUTE FUNCTION carrier.carriers_store_email_guard();
