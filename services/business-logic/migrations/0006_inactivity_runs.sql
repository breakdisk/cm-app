-- How far each rule has got for each spell of inactivity, for the
-- `CustomerInactive { days }` rule trigger.
--
-- The trigger has no event: an hourly check finds the same inactive customer
-- every time, so without this a rule's actions repeat every hour.
--
-- spell_id is derived from the customer and their last shipment, so shipping
-- again starts a new spell. actions_done lets a run that failed part way resume
-- at the failed action. Tenant is part of the key and of every lookup
-- (ADR-0016: isolation is application-layer).

CREATE TABLE IF NOT EXISTS business_logic.inactivity_runs (
    tenant_id    UUID        NOT NULL,
    rule_id      UUID        NOT NULL,
    spell_id     UUID        NOT NULL,
    actions_done INTEGER     NOT NULL,
    completed    BOOLEAN     NOT NULL,
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, rule_id, spell_id)
);
