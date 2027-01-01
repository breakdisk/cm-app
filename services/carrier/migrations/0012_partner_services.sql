-- The services a partner offers: one row per partner and service. A service
-- that is not offered has no row. "Proof expired" is worked out from
-- valid_until, never stored.
CREATE TABLE IF NOT EXISTS carrier.partner_services (
    tenant_id       UUID        NOT NULL,
    carrier_id      UUID        NOT NULL REFERENCES carrier.carriers(id),
    service         TEXT        NOT NULL
                    CHECK (service IN ('balikbayan_box', 'pickup', 'last_mile', 'freight',
                                       'microhub', 'hub', 'relocation', 'fulfillment')),
    status          TEXT        NOT NULL
                    CHECK (status IN ('draft', 'submitted', 'approved', 'sent_back', 'stopped')),
    paused          BOOLEAN     NOT NULL DEFAULT false,
    details         JSONB       NOT NULL
                    DEFAULT '{"country": null, "cities": [], "modes": [], "routes": ""}'::jsonb,
    pending_details JSONB,
    proof           JSONB       NOT NULL DEFAULT '[]'::jsonb,
    valid_until     DATE,
    carried_over    BOOLEAN     NOT NULL DEFAULT false,
    reason          TEXT,
    version         INT         NOT NULL CHECK (version >= 1),
    submitted_at    TIMESTAMPTZ,
    decided_by      UUID,
    decided_at      TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (carrier_id, service)
);
CREATE INDEX IF NOT EXISTS partner_services_waiting
    ON carrier.partner_services (tenant_id, status, submitted_at);

-- The history of every change.
CREATE TABLE IF NOT EXISTS carrier.partner_service_events (
    id         UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id  UUID        NOT NULL,
    carrier_id UUID        NOT NULL REFERENCES carrier.carriers(id),
    service    TEXT        NOT NULL,
    version    INT         NOT NULL,
    action     TEXT        NOT NULL,
    before     JSONB,
    after      JSONB       NOT NULL,
    reason     TEXT,
    actor_id   UUID        NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS partner_service_events_service
    ON carrier.partner_service_events (carrier_id, service, version);

CREATE OR REPLACE FUNCTION carrier.partner_service_events_append_only()
RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'carrier.partner_service_events is append-only';
END;
$$;
DROP TRIGGER IF EXISTS partner_service_events_no_change ON carrier.partner_service_events;
CREATE TRIGGER partner_service_events_no_change
    BEFORE UPDATE OR DELETE ON carrier.partner_service_events
    FOR EACH ROW EXECUTE FUNCTION carrier.partner_service_events_append_only();

-- The documents each service needs in each country. Data, so that it can be
-- corrected without a release. Codes, names and end dates are those of
-- compliance's partner document types.
CREATE TABLE IF NOT EXISTS carrier.service_proof_rules (
    service        TEXT    NOT NULL,
    country        TEXT    NOT NULL CHECK (country IN ('UAE', 'PH')),
    document_code  TEXT    NOT NULL,
    document_name  TEXT    NOT NULL,
    needs_end_date BOOLEAN NOT NULL,
    PRIMARY KEY (service, country, document_code)
);

INSERT INTO carrier.service_proof_rules (service, country, document_code, document_name, needs_end_date)
VALUES
  ('balikbayan_box', 'UAE', 'UAE_PARTNER_TRADE_LICENSE',          'Trade licence',                          true),
  ('pickup',         'UAE', 'UAE_PARTNER_TRADE_LICENSE',          'Trade licence',                          true),
  ('last_mile',      'UAE', 'UAE_PARTNER_TRADE_LICENSE',          'Trade licence',                          true),
  ('freight',        'UAE', 'UAE_PARTNER_TRADE_LICENSE',          'Trade licence',                          true),
  ('pickup',         'UAE', 'UAE_PARTNER_GOODS_INSURANCE',        'Goods in transit insurance',             true),
  ('last_mile',      'UAE', 'UAE_PARTNER_GOODS_INSURANCE',        'Goods in transit insurance',             true),
  ('freight',        'UAE', 'UAE_PARTNER_GOODS_INSURANCE',        'Goods in transit insurance',             true),
  ('freight',        'UAE', 'UAE_PARTNER_TRANSPORT_LICENSE',      'Transport or freight forwarder licence', true),
  ('balikbayan_box', 'PH',  'PH_PARTNER_BUSINESS_REGISTRATION',   'Business registration',                  false),
  ('pickup',         'PH',  'PH_PARTNER_BUSINESS_REGISTRATION',   'Business registration',                  false),
  ('last_mile',      'PH',  'PH_PARTNER_BUSINESS_REGISTRATION',   'Business registration',                  false),
  ('freight',        'PH',  'PH_PARTNER_BUSINESS_REGISTRATION',   'Business registration',                  false),
  ('balikbayan_box', 'PH',  'PH_PARTNER_FORWARDER_ACCREDITATION', 'Freight forwarder accreditation',        true),
  ('pickup',         'PH',  'PH_PARTNER_GOODS_INSURANCE',         'Goods in transit insurance',             true),
  ('last_mile',      'PH',  'PH_PARTNER_GOODS_INSURANCE',         'Goods in transit insurance',             true),
  ('freight',        'PH',  'PH_PARTNER_GOODS_INSURANCE',         'Goods in transit insurance',             true),
  ('freight',        'PH',  'PH_PARTNER_TRANSPORT_LICENSE',       'Transport or freight forwarder licence', true)
ON CONFLICT DO NOTHING;

-- Carry-over: partners that work today stay open, with no proof and no end date.
-- One statement, which the database tests run again. MicroHubs are left out.
WITH working (tenant_id, carrier_id, service) AS (
    SELECT card.tenant_id, card.carrier_id, sold.service
      FROM carrier.box_rate_cards card
     CROSS JOIN (VALUES ('balikbayan_box'), ('pickup')) AS sold (service)
    UNION
    SELECT tenant_id, carrier_id, 'freight' FROM carrier.vehicle_listings
    UNION
    SELECT tenant_id, carrier_id, 'last_mile' FROM carrier.sla_records
     WHERE created_at >= now() - INTERVAL '180 days'
),
added AS (
    INSERT INTO carrier.partner_services (tenant_id, carrier_id, service, status, carried_over, version)
    SELECT carriers.tenant_id, carriers.id, working.service, 'approved', true, 1
      FROM working
      JOIN carrier.carriers
        ON carriers.id = working.carrier_id AND carriers.tenant_id = working.tenant_id
     WHERE NOT EXISTS (SELECT 1 FROM carrier.store_partner_profiles s
                        WHERE s.carrier_id = carriers.id AND s.tenant_id = carriers.tenant_id)
    ON CONFLICT (carrier_id, service) DO NOTHING
    RETURNING *
)
INSERT INTO carrier.partner_service_events (tenant_id, carrier_id, service, version, action, after, actor_id)
-- `after` has the same fields as the entries the service writes.
SELECT tenant_id, carrier_id, service, version, 'carried_over',
       to_jsonb(added) - 'created_at' - 'updated_at',
       '00000000-0000-0000-0000-000000000000'
  FROM added;
