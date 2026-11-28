-- SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
-- SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
-- SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Ops
-- SPDX-License-Identifier: Apache-2.0

-- Serv8:Ops - availability, continuity, capacity, the breach watch and
-- reporting. Seven domain tables, all env-scoped and FORCE-RLS (design
-- `serv8-ops/DESIGN.md` section 3).

CREATE SCHEMA IF NOT EXISTS ops;

CREATE TABLE IF NOT EXISTS ops.availability_targets (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    item_id         UUID NOT NULL,
    target_pct      DOUBLE PRECISION NOT NULL CHECK (target_pct > 0 AND target_pct <= 100),
    rto_minutes     INTEGER NOT NULL CHECK (rto_minutes >= 0),
    rpo_minutes     INTEGER NOT NULL CHECK (rpo_minutes >= 0),
    tier            TEXT NOT NULL DEFAULT 'standard' CHECK (tier IN ('critical', 'standard')),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT availability_targets_item_key UNIQUE (env_id, item_id)
);

CREATE TABLE IF NOT EXISTS ops.dr_tests (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    target_id       UUID NOT NULL REFERENCES ops.availability_targets (id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('restore', 'failover')),
    state           TEXT NOT NULL DEFAULT 'scheduled'
        CHECK (state IN ('scheduled', 'running', 'passed', 'failed')),
    evidence_ref    TEXT,
    verified_by     TEXT,
    at              TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- A recovery test counts as passed only when a restore was VERIFIED and the
    -- evidence is recorded. Enforced in storage so no path can pass by omission.
    CONSTRAINT dr_tests_pass_needs_evidence CHECK (
        state <> 'passed' OR (evidence_ref IS NOT NULL AND verified_by IS NOT NULL)
    )
);

CREATE INDEX IF NOT EXISTS idx_ops_dr_tests_target
    ON ops.dr_tests (env_id, target_id, created_at DESC);

CREATE TABLE IF NOT EXISTS ops.capacity_metrics (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    resource_kind   TEXT NOT NULL
        CHECK (resource_kind IN ('compute', 'storage', 'licence', 'api_quota', 'availability')),
    resource_ref    TEXT NOT NULL,
    used            DOUBLE PRECISION NOT NULL,
    capacity        DOUBLE PRECISION NOT NULL,
    threshold_pct   DOUBLE PRECISION NOT NULL DEFAULT 80,
    at              TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_ops_capacity_series
    ON ops.capacity_metrics (env_id, resource_kind, resource_ref, at DESC);

CREATE TABLE IF NOT EXISTS ops.capacity_forecasts (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    resource_kind   TEXT NOT NULL,
    resource_ref    TEXT NOT NULL,
    projected_exhaustion_at TIMESTAMPTZ,
    confidence      DOUBLE PRECISION NOT NULL DEFAULT 0,
    draft_request   TEXT,
    state           TEXT NOT NULL DEFAULT 'open'
        CHECK (state IN ('open', 'actioned', 'dismissed')),
    computed_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- One open forecast per resource. A second would be a duplicate warning about
-- the same resource on the same day, and an operator who dismisses one and
-- leaves the other has been told nothing.
CREATE UNIQUE INDEX IF NOT EXISTS ops_capacity_forecasts_one_open
    ON ops.capacity_forecasts (env_id, resource_kind, resource_ref)
    WHERE state = 'open';

CREATE TABLE IF NOT EXISTS ops.sla_breach_risk (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    ticket_id       UUID NOT NULL,
    metric          TEXT NOT NULL CHECK (metric IN ('tto', 'ttu', 'ttr')),
    service_level_id UUID,
    probability     DOUBLE PRECISION NOT NULL CHECK (probability >= 0 AND probability <= 1),
    reason          TEXT,
    computed_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One row per ticket per metric: a combined score would hide that a ticket
    -- can be inside its resolution target while in breach of its response one.
    CONSTRAINT sla_breach_risk_key UNIQUE (env_id, ticket_id, metric)
);

CREATE INDEX IF NOT EXISTS idx_ops_breach_risk_probability
    ON ops.sla_breach_risk (env_id, probability DESC);

CREATE TABLE IF NOT EXISTS ops.reports (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    period          TEXT NOT NULL CHECK (period IN ('weekly', 'monthly')),
    period_start    DATE NOT NULL,
    period_end      DATE NOT NULL,
    -- Computed entirely by code. This is the report's source of truth.
    metrics         JSONB NOT NULL DEFAULT '{}',
    -- The model's prose over those metrics. Optional: a report is valid without
    -- it.
    narrative       TEXT,
    state           TEXT NOT NULL DEFAULT 'draft' CHECK (state IN ('draft', 'published')),
    published_at    TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One report per period per environment.
    CONSTRAINT reports_period_key UNIQUE (env_id, period, period_start)
);

CREATE TABLE IF NOT EXISTS ops.signal_ingest (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    source          TEXT NOT NULL,
    payload         JSONB NOT NULL,
    received_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_ops_signal_ingest_recent
    ON ops.signal_ingest (env_id, received_at DESC);

DO $$
DECLARE t TEXT;
BEGIN
    FOR t IN
        SELECT c.relname FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = 'ops' AND c.relkind = 'r'
          AND c.relname NOT IN ('outbox', 'audit_journal')
    LOOP
        EXECUTE format('ALTER TABLE ops.%I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE ops.%I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('DROP POLICY IF EXISTS %I_dml ON ops.%I', t, t);
        EXECUTE format(
            'CREATE POLICY %I_dml ON ops.%I '
            'USING (sentin8_context_initialized() AND env_id = sentin8_current_env_id()) '
            'WITH CHECK (sentin8_context_initialized() AND env_id = sentin8_current_env_id())',
            t, t);
    END LOOP;
END $$;

CREATE TABLE IF NOT EXISTS ops.outbox (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    event_type      TEXT NOT NULL,
    stream_family   TEXT NOT NULL,
    payload         JSONB NOT NULL,
    publisher_id_token  TEXT,
    publisher_subject   TEXT,
    relayed         BOOLEAN NOT NULL DEFAULT false,
    relayed_at      TIMESTAMPTZ,
    relay_attempts  INT NOT NULL DEFAULT 0,
    next_retry_at   TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_ops_outbox_unrelayed
    ON ops.outbox (created_at) WHERE relayed = false;
ALTER TABLE ops.outbox ENABLE ROW LEVEL SECURITY;
ALTER TABLE ops.outbox FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS outbox_select ON ops.outbox;
CREATE POLICY outbox_select ON ops.outbox FOR SELECT
    USING (sentin8_context_initialized() AND env_id = sentin8_current_env_id());
DROP POLICY IF EXISTS outbox_insert ON ops.outbox;
CREATE POLICY outbox_insert ON ops.outbox FOR INSERT
    WITH CHECK (sentin8_context_initialized() AND env_id = sentin8_current_env_id());
DROP POLICY IF EXISTS outbox_update ON ops.outbox;
CREATE POLICY outbox_update ON ops.outbox FOR UPDATE
    USING (sentin8_context_initialized() AND env_id = sentin8_current_env_id())
    WITH CHECK (sentin8_context_initialized() AND env_id = sentin8_current_env_id());

CREATE OR REPLACE FUNCTION ops.ops_notify_outbox() RETURNS TRIGGER
LANGUAGE plpgsql AS $fn$
BEGIN
    PERFORM pg_notify('ops_outbox_changed', '');
    RETURN NEW;
END;
$fn$;
DROP TRIGGER IF EXISTS outbox_notify_trigger ON ops.outbox;
CREATE TRIGGER outbox_notify_trigger
    AFTER INSERT ON ops.outbox
    FOR EACH ROW EXECUTE FUNCTION ops.ops_notify_outbox();

CREATE TABLE IF NOT EXISTS ops.audit_journal (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    env_id          UUID NOT NULL,
    action          TEXT NOT NULL,
    target_resource_type TEXT,
    target_resource_id    TEXT,
    actor_user_id   TEXT,
    actor_subject_type TEXT,
    severity        TEXT NOT NULL DEFAULT 'info',
    correlation_id  TEXT,
    before_state    JSONB,
    after_state     JSONB,
    details         JSONB,
    pushed          BOOLEAN NOT NULL DEFAULT false,
    pushed_at       TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_ops_audit_journal_unpushed
    ON ops.audit_journal (created_at) WHERE pushed = false;
ALTER TABLE ops.audit_journal ENABLE ROW LEVEL SECURITY;
ALTER TABLE ops.audit_journal FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS audit_journal_dml ON ops.audit_journal;
CREATE POLICY audit_journal_dml ON ops.audit_journal
    USING (sentin8_context_initialized() AND env_id = sentin8_current_env_id())
    WITH CHECK (sentin8_context_initialized() AND env_id = sentin8_current_env_id());

GRANT USAGE ON SCHEMA ops TO serv8_ops_service;
GRANT SELECT, INSERT, UPDATE, DELETE ON
    ops.availability_targets, ops.dr_tests, ops.capacity_metrics,
    ops.capacity_forecasts, ops.sla_breach_risk, ops.reports, ops.signal_ingest,
    ops.outbox
    TO serv8_ops_service;

-- The audit journal is append-only to the service and updatable only for
-- the relay watermark. No DELETE: an audit trail that can be deleted is
-- not an audit trail, and the pusher is what marks a row delivered.
GRANT SELECT, INSERT, UPDATE (pushed, pushed_at) ON ops.audit_journal
    TO serv8_ops_service;
