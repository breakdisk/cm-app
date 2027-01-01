-- Documents a partner (carrier.carriers) gives to prove a service it applies for.
--
-- None of these is required: what a partner must hold depends on the service,
-- not on having a compliance profile.

ALTER TABLE compliance.compliance_audit_log
    DROP CONSTRAINT compliance_audit_log_actor_type_check;

ALTER TABLE compliance.compliance_audit_log
    ADD CONSTRAINT compliance_audit_log_actor_type_check
    CHECK (actor_type IN ('driver', 'admin', 'system', 'partner'));

INSERT INTO compliance.document_types
    (code, jurisdiction, applicable_to, name, is_required, has_expiry, warn_days_before, grace_period_days)
VALUES
  ('UAE_PARTNER_TRADE_LICENSE',          'UAE', '{partner}', 'Trade licence',                          false, true,  30, 0),
  ('UAE_PARTNER_GOODS_INSURANCE',        'UAE', '{partner}', 'Goods in transit insurance',             false, true,  30, 0),
  ('UAE_PARTNER_TRANSPORT_LICENSE',      'UAE', '{partner}', 'Transport or freight forwarder licence', false, true,  30, 0),
  ('PH_PARTNER_BUSINESS_REGISTRATION',   'PH',  '{partner}', 'Business registration',                  false, false, 30, 0),
  ('PH_PARTNER_GOODS_INSURANCE',         'PH',  '{partner}', 'Goods in transit insurance',             false, true,  30, 0),
  ('PH_PARTNER_TRANSPORT_LICENSE',       'PH',  '{partner}', 'Transport or freight forwarder licence', false, true,  30, 0),
  ('PH_PARTNER_FORWARDER_ACCREDITATION', 'PH',  '{partner}', 'Freight forwarder accreditation',        false, true,  30, 0)
ON CONFLICT (code) DO NOTHING;
