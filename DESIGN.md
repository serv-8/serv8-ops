# Serv8:Ops - Detailed Design Document

> Audience: maintainers and reviewers modifying Service Reporting, Availability
> and Continuity, and Capacity Management. For the vertical context read
> `../DESIGN.md`; for business functionality read `BUSINESS.md`.

## 1. Scope & Context

Serv8:Ops owns three FitSM processes that share a common shape: they observe the
rest of the vertical and produce time-series-derived facts. SRM produces
reports, SACM owns availability targets and continuity tests, CAPM owns
utilisation and forecasts, and the SLA Monitor (SLM's agent-facing half) computes
breach probability.

**Owns:** `ops` schema - `availability_targets`, `dr_tests`, `capacity_metrics`,
`capacity_forecasts`, `sla_breach_risk`, `reports`, `signal_ingest`, `outbox`,
`audit_journal`.

**Does not own:** the contracts it evaluates (`serv8-catalog`), the tickets it
scores (`serv8:ticket`), the CIs it measures (`serv8:cmdb`), the deployment
events it observes (`serv8:change`), the raw telemetry (platform `sentin8-stat`
and external monitoring).

### System context

```mermaid
graph TD
    subgraph s8["serv8"]
        OPS["Serv8:Ops"]
        CAT["Serv8:Catalog"]
        TKT["Serv8:Ticket"]
        CMDB["Serv8:CMDB"]
        CHG["Serv8:Change"]
    end
    subgraph plat["platform"]
        AI["Sentin8:AI"]
        STAT["Sentin8:Stat"]
        BUS["Sentin8:Bus"]
        CRON["Sentin8:Cron"]
        BFF["Sentin8:BFF"]
        SYS["Sentin8:Sys"]
    end
    MON["Monitoring<br/>Prometheus · cloud metrics"]
    EXEC["Executive · SACM owner ·<br/>capacity owner"]

    MON -->|"M2M signal ingest"| OPS
    STAT -->|"telemetry frames"| OPS
    EXEC -->|"user token via BFF"| BFF
    BFF --> OPS
    AI -->|"M2M: report narrative, forecast"| OPS
    CRON -->|"scheduled scan + report"| AI
    OPS -->|"public API: contract read"| CAT
    BUS -->|"ticket families, release deployed,<br/>ci changed"| OPS
    OPS -->|"outbox -> produce"| BUS
    BUS -->|"breach risk, threshold,<br/>report published"| TKT
    OPS -->|"POST /v1/audit"| SYS
```

### Container view

```mermaid
graph TD
    subgraph api["API layer"]
        A1["/v1/availability-targets"]
        A2["/v1/dr-tests"]
        A3["/v1/capacity"]
        A4["/v1/signals"]
        A5["/v1/reports"]
        A6["/v1/breach-risk"]
        A7["/v1/admin/*"]
    end
    subgraph dom["Domain layer"]
        D1["breach probability model"]
        D2["availability window arithmetic"]
        D3["capacity trend + forecast"]
        D4["report assembly"]
    end
    subgraph store["Storage"]
        DB[("ops schema")]
        OB["ops.outbox"]
        AJ["ops.audit_journal"]
    end
    subgraph workers["Workers"]
        SLA["sla scan (1m)"]
        INC["incident/release consumer"]
        REP["report job (weekly/monthly)"]
        REL["outbox relay"]
        AU["audit pusher"]
    end
    A1 & A2 & A3 & A4 & A5 & A6 & A7 --> D1 & D2 & D3 & D4
    D1 & D2 & D3 & D4 --> DB
    D1 --> OB
    D3 --> OB
    D4 --> OB
    SLA --> DB
    INC --> DB
    REP --> DB
    REL --> OB
    AU --> AJ
```

## 2. Runtime Architecture

### SLA breach scan (the 1-minute loop)

The critical loop for BR-SLM-02. It reads open tickets with deadlines, computes a
breach probability per ticket **per commitment**, and publishes an event for
those above threshold.

```mermaid
sequenceDiagram
    autonumber
    participant CRON as Sentin8:Cron
    participant OPS as Serv8:Ops
    participant DB as ops schema
    participant CAT as Serv8:Catalog
    participant BUS as Sentin8:Bus
    participant TKT as Serv8:Ticket

    CRON->>OPS: scheduled 1m: POST /v1/internal/sla-scan
    OPS->>CAT: M2M GET /v1/service-levels?active=true (cached, TTL 5m)
    OPS->>TKT: M2M GET /v1/incidents?state=open&has_deadline=true
    TKT-->>OPS: open tickets: priority, type, applied levels,<br/>opened_at, pending_total_minutes, pending_since
    loop each open ticket
        opt deadline missing or contract changed
            OPS->>CAT: GET /v1/deadline {service_level, from, metric,<br/>request_type, priority, pending_minutes}
            CAT-->>OPS: {tto_due, ttr_due, escalation instants}
            OPS->>TKT: M2M PATCH /v1/incidents/{id}/deadlines (single writer)
        end
        loop each commitment (TTO, TTU, TTR) that is present
            OPS->>OPS: elapsed = now - opened_at - pending_total<br/>(- (now - pending_since) if paused)
            OPS->>OPS: P(breach before deadline) from elapsed ratio,<br/>priority, and history
            alt P >= threshold
                OPS->>DB: UPSERT sla_breach_risk (per ticket, per metric)
                OPS->>DB: outbox serv8:ops:sla:breach_risk:raised
            else P fell below threshold
                OPS->>DB: clear that metric's risk (no event)
            end
        end
    end
    BUS-->>TKT: consume breach risk
    TKT->>TKT: priority boost / escalation (gated write)
```

Two properties of the computation are load-bearing:

- **Every commitment is scored separately.** A ticket can be comfortably inside
  its resolution target while already in breach of its response target, and the
  update clock can be running out while both others are satisfied. One combined
  score hides all of it.
- **Elapsed time excludes customer-pending time.** The scan subtracts
  `pending_total_minutes` (and the open `pending_since` interval) before computing
  the ratio, so a paused clock does not manufacture a breach.

Two further rules follow from the same reasoning:

- **The update clock is anchored on agent contact, not on open.** Its elapsed
  time restarts at `last_agent_contact_at`, so the scan reads that field rather
  than `opened_at` for this metric.
- **An exempt state suspends every clock.** If the ticket's state declares
  `ignores_escalation`, the scan computes no probability for it at all; it is not
  a breach and not a near-breach.

The scan writes the ticket's `next_escalation_at` as the minimum of the live
clocks, which is the field the queue sorts on.

The scan never writes the ticket *domain* fields; it writes only the deadline
fields, which are declared to have this one writer. It publishes the risk; the
ticket service decides whether and how to escalate, behind its own gate.

### Report assembly and narrative

```mermaid
sequenceDiagram
    autonumber
    participant CRON as Sentin8:Cron
    participant OPS as Serv8:Ops
    participant DB as ops schema
    participant AI as Sentin8:AI
    participant BUS as Sentin8:Bus
    participant BFF as Sentin8:BFF
    participant EX as Executive

    CRON->>OPS: report job (period = week|month)
    OPS->>DB: aggregate ticket, change, availability, capacity facts
    OPS->>DB: INSERT reports state=draft {metrics}
    OPS->>AI: ai_infer narrative over the metrics (no raw PII)
    AI-->>OPS: plain-language summary
    OPS->>DB: UPDATE reports {narrative} state=published
    OPS->>OPS: outbox serv8:ops:report:published
    EX->>BFF: GET /v1/reports/{id}
    BFF->>OPS: read (user token)
    OPS-->>BFF: metrics + narrative
```

The narrative is generated **over the metrics**, not over raw tickets. That keeps
personal data out of the prompt and makes the summary reproducible from the
stored metrics.

### Capacity forecast

```mermaid
sequenceDiagram
    autonumber
    participant MON as Monitoring
    participant OPS as Serv8:Ops
    participant AI as Sentin8:AI
    participant BUS as Sentin8:Bus
    participant OWN as Capacity owner

    MON->>OPS: POST /v1/signals (M2M, per metric)
    OPS->>OPS: store capacity_metrics (bounded window)
    Note over OPS: daily job
    OPS->>OPS: trend fit per resource
    OPS->>OPS: time-to-threshold projection
    alt projected exhaustion within horizon
        OPS->>AI: draft procurement/scaling request
        AI-->>OPS: draft request text
        OPS->>BUS: outbox serv8:ops:capacity:threshold_reached
        BUS-->>OWN: notification
    end
```

## 3. Data Model

```mermaid
erDiagram
    AVAILABILITY_TARGETS ||--o{ DR_TESTS : "verified by"
    CAPACITY_METRICS ||--o{ CAPACITY_FORECASTS : "projected as"
    REPORTS ||--o{ REPORTS : "period"
    SLA_BREACH_RISK }o--|| AVAILABILITY_TARGETS : "informs"

    AVAILABILITY_TARGETS {
        uuid id PK
        uuid item_id
        numeric target_pct
        int rto_minutes
        int rpo_minutes
        text tier "critical|standard"
        uuid env_id
    }
    DR_TESTS {
        uuid id PK
        uuid target_id FK
        text kind "restore|failover"
        text state "scheduled|running|passed|failed"
        text evidence_ref
        text verified_by
        timestamptz at
        uuid env_id
    }
    CAPACITY_METRICS {
        uuid id PK
        text resource_kind "compute|storage|licence|api_quota"
        text resource_ref
        numeric used
        numeric capacity
        numeric threshold_pct
        timestamptz at
        uuid env_id
    }
    CAPACITY_FORECASTS {
        uuid id PK
        text resource_kind
        text resource_ref
        timestamptz projected_exhaustion_at
        numeric confidence
        text draft_request
        text state "open|actioned|dismissed"
        uuid env_id
    }
    SLA_BREACH_RISK {
        uuid id PK
        uuid ticket_id
        text metric "tto|ttu|ttr"
        uuid service_level_id
        numeric probability
        text reason
        timestamptz computed_at
        uuid env_id
    }
    REPORTS {
        uuid id PK
        text period "weekly|monthly"
        date period_start
        date period_end
        jsonb metrics
        text narrative
        text state "draft|published"
        uuid env_id
    }
    SIGNAL_INGEST {
        uuid id PK
        text source
        jsonb payload
        timestamptz received_at
        uuid env_id
    }
```

| Table | RLS | Notes |
|---|---|---|
| `availability_targets` | env-scoped | One per catalogue item; `tier` drives reporting emphasis |
| `dr_tests` | env-scoped | `passed` requires `evidence_ref`; a test without evidence is not passable |
| `capacity_metrics` | env-scoped | Retention-bounded; older points are aggregated, not kept raw |
| `capacity_forecasts` | env-scoped | The draft request is text only; no procurement system integration is implied |
| `sla_breach_risk` | env-scoped | One row per open ticket, updated in place; cleared when risk falls |
| `reports` | env-scoped | `metrics` is the source of truth; `narrative` is derived |
| `signal_ingest` | env-scoped | Raw inbound signals for audit; bounded retention |

## 4. API Surface

| Method | Path | Audience | Authorization | Emits |
|---|---|---|---|---|
| GET/PUT | `/v1/availability-targets` | SACM owner | `serv8:ops:availability:write` | - |
| POST | `/v1/dr-tests` | SACM owner | `serv8:ops:availability:test` | - |
| POST | `/v1/dr-tests/{id}/result` | SACM owner, agent draft | `serv8:ops:availability:test` | `availability:target_missed` (on fail) |
| POST | `/v1/signals` | monitoring (M2M) | `serv8:ops:signal:write` | - |
| GET | `/v1/capacity` | capacity owner | `serv8:ops:capacity:read` | - |
| GET | `/v1/capacity/forecasts` | capacity owner | `serv8:ops:capacity:read` | - |
| POST | `/v1/capacity/forecasts/{id}/action` | capacity owner | `serv8:ops:capacity:write` | - |
| GET | `/v1/breach-risk` | user, agent | `serv8:ops:sla:read` | - |
| GET | `/v1/reports` / `/{id}` | user | `serv8:ops:report:read` | - |
| POST | `/v1/reports` | M2M (scheduled job) | `serv8:ops:report:write` | `report:published` |
| POST | `/v1/internal/sla-scan` | Cron (M2M) | `serv8:ops:internal:scan` | `breach_risk:raised` |
| GET | `/v1/admin/ui/{page}` | Dash | `serv8:ops:admin:ui:read` | - |

## 5. Cross-Cutting Concerns

- **Signal authenticity.** `/v1/signals` requires an M2M token with
  `serv8:ops:signal:write`; the source is stamped by the token's client id, never
  from the payload.
- **Read-only over other domains.** Ops reads tickets, contracts, CIs and
  deployments exclusively through public APIs or events. It writes nothing
  outside its own schema.
- **No raw PII in prompts.** Report narratives and forecasts are generated from
  aggregated metrics; ticket bodies are never sent to the model from this
  service.
- **Deterministic metrics, derived narrative.** `reports.metrics` is computed by
  code; only `narrative` is model-generated. A report remains valid if the model
  is unavailable (narrative empty, metrics present).
- **Audit.** Target changes, DR results, capacity actions and report publications
  are audited.

## 6. Failure Modes & Recovery

```mermaid
flowchart TD
    A["sla-scan tick"] --> B{"catalog cache warm?"}
    B -->|no| C["refresh snapshot; if unavailable<br/>use last snapshot + stale flag"]
    B -->|yes| D{"ticket list available?"}
    D -->|no| E["skip this tick<br/>record lag metric"]
    D -->|yes| F["compute probabilities"]
    F --> G["publish breach risk"]
    G -->|relay failure| H["outbox retained, retry"]
    I["report job"] --> J{"model available?"}
    J -->|no| K["publish metrics-only report<br/>narrative pending"]
    J -->|yes| L["publish with narrative"]
    M["signal ingest"] --> N{"source auth valid?"}
    N -->|no| O["401; signal rejected"]
    N -->|yes| P["stored"]
```

- **Scan tick missed.** The next tick recomputes from scratch; breach risk is a
  current-state computation, not an incremental counter, so a missed tick
  self-heals.
- **Model unavailable at report time.** The report publishes with metrics and an
  empty narrative, and a narrative-pending flag. The business number is never
  blocked on prose.
- **Metric flood.** Ingest is batched and retention-bounded; a flood degrades
  forecast precision, not availability.

## 7. Concurrency & Performance Model

- Capped pool of 3.
- The SLA scan is a single read of open tickets plus one upsert per at-risk
  ticket, batched. It is the only high-frequency loop in the vertical.
- `sla_breach_risk.ticket_id` unique so concurrent ticks cannot duplicate.
- Report and forecast jobs are single-flight per period (a unique constraint on
  `(env_id, period, period_start)`).
- Capacity metrics are downsampled beyond the raw window; the forecast reads the
  downsampled series.

## 8. Invariants, Insecure-Defaults Rejected, Unsafe Rationale

1. A DR test cannot be `passed` without an `evidence_ref`.
2. A report's `metrics` are computed by code, never by the model.
3. `sla_breach_risk` has at most one row per `(ticket, metric)` and is cleared
   when that metric's risk falls below threshold.
4. Elapsed time always excludes accumulated customer-pending time, and the update
   metric measures from `last_agent_contact_at` rather than from open.
5. A ticket in an `ignores_escalation` state has no breach risk computed, and any
   risk rows it carried are cleared on entering that state.
6. `next_escalation_at` is the minimum of the live clocks and is never set to a
   stopped clock's instant.
7. Ops writes only its own schema, plus the declared deadline fields on a ticket
   (the single-writer contract). It never updates any other ticket field, a
   change, or a CI.
8. A signal's source is taken from the authenticated client, never the payload.
9. A forecast's draft request is text; no order is placed without a human action.
10. One report per period per environment.
11. A deadline is computed through `serv8:catalog` `GET /v1/deadline`, never by
   local calendar arithmetic.

No `unsafe`.

## 9. Testing Strategy

| Layer | Covers |
|---|---|
| Unit | Breach probability boundaries, hours-aware elapsed ratio, trend fitting, report aggregation |
| Integration | Scan idempotency, event emission on threshold crossing only, RLS, report single-flight |
| Drift | Table parity; event names match the vertical index; scope names match registration |
| E2E | Open a ticket near its deadline, observe breach-risk escalation, publish a report and read the summary |

## 10. Open Questions

- The breach-probability model: the current form is a stated heuristic over
  elapsed ratio, priority and historical agent latency. A learned model would
  change the tuning surface.
- Whether availability should be computed from signals in this service or
  ingested as pre-aggregated availability from the monitoring tool.
- Cross-environment reporting for an organisation with several environments.
