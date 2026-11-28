# Serv8:Ops - Business Requirements & Functionality

> Audience: product owners and business analysts. For architecture read
> `README.md`; for wire-level detail read `DESIGN.md`.

## 1. Business Purpose

Serv8:Ops answers the questions management actually asks, from data the platform
already holds.

- Are we about to miss an SLA, and can we act before we do?
- Are our critical services meeting their availability target?
- Will we run out of capacity, and what do we need to buy?
- What happened last week, in numbers and in plain language?

## 2. Business Scope (What the Service Provides)

| Capability | What the business gets |
|---|---|
| Breach prediction | A per-ticket breach probability, refreshed every minute |
| Pre-breach escalation | An event that lets the ticket service escalate or boost priority before the breach |
| Availability targets | Declared availability, RTO, and RPO per critical service |
| DR verification | Restore and failover tests whose pass requires evidence |
| Capacity tracking | Utilisation against thresholds across compute, storage, licences, and quotas |
| Capacity forecast | Projected exhaustion with a drafted procurement or scaling request |
| Standard reports | Scheduled weekly and monthly reports with code-computed metrics |
| Executive summary | A plain-language narrative over the report's metrics |

### What the service does NOT own (business boundary)

| Concern | Owner |
|---|---|
| Contract definitions, targets, and calendars | Serv8:Catalog |
| Ticket records and escalation writes | Serv8:Ticket |
| Configuration items and dependency data | Serv8:CMDB |
| Raw platform telemetry | Sentin8:Stat and external monitoring |

## 3. Business Capabilities

| Capability | Business rule |
|---|---|
| Predict a breach | Probability uses elapsed ratio against the target, priority, and historical handling latency |
| Escalate | Escalation is a recommendation to the ticket service, applied behind a gate |
| Set a target | Every critical service declares availability, RTO, and RPO |
| Verify DR | A test passes only with recorded evidence |
| Track capacity | Utilisation is recorded against a declared threshold per resource |
| Forecast | A projection inside the horizon produces a finding and a draft request |
| Report | Metrics are code-computed; the narrative is model-written over them |
| Publish | A report publishes even if the model is unavailable, with the narrative pending |

## 4. Business Events (Outbound)

| Event | Fires when |
|---|---|
| `serv8:ops:sla:breach_risk:raised` | Breach probability crosses the threshold |
| `serv8:ops:availability:target_missed` | Availability falls below target or a DR test fails |
| `serv8:ops:capacity:threshold_reached` | Utilisation crosses a threshold or exhaustion is projected |
| `serv8:ops:report:published` | A standard report is published |

### Consumed

The ticket families, `serv8:change:release:deployed`, `serv8:cmdb:ci:updated`,
`sentin8:sys:service:updated`.

## 5. Business Rules & Invariants

1. A DR test cannot pass without evidence.
2. Report metrics are code-computed, never model-generated.
3. One breach-risk row per ticket, cleared when risk falls.
4. Ops never updates a ticket, change, or CI.
5. A signal's source is the authenticated client.
6. A procurement request is a draft for a human decision.
7. One report per period per environment.

## 6. Target-User Roles & Use Cases

| Role | Use case |
|---|---|
| Executive | Read the weekly report and its summary |
| SACM owner | Set availability targets, review DR test results |
| Capacity owner | Review forecasts and act on procurement drafts |
| Service desk lead | See which tickets are about to breach |
| SLA Monitor agent | Compute breach probability and raise risks |

## 7. KPIs / Success Criteria

| KPI | Target |
|---|---|
| SLA breaches prevented after early warning | Majority of at-risk tickets |
| Critical services with declared targets | 100 percent |
| DR tests with recorded evidence | 100 percent of passes |
| Capacity exhaustion incidents without prior warning | Zero |
| Reports published on schedule | 100 percent |

## 8. Dependencies & Reliance on Other Services

| Dependency | Reliance | Degradation |
|---|---|---|
| Serv8:Catalog | Contract snapshot for deadline arithmetic | Last snapshot with a stale flag |
| Serv8:Ticket | Open ticket read for the scan | Tick skipped, lag recorded |
| Monitoring | Signal ingest | Forecast precision degrades |
| Sentin8:AI | Report narrative and forecast drafting | Metrics-only report publishes |
| Sentin8:Cron | Scan and job scheduling | Scheduled analysis stops; on-demand remains |

## 9. Acceptance Criteria

1. An open ticket approaching its deadline produces a breach-risk event before the
   deadline.
2. A ticket whose risk falls has its risk cleared.
3. A DR test cannot be recorded as passed without evidence.
4. A capacity series trending to exhaustion produces a finding with a draft
   request.
5. A weekly report publishes with computed metrics on schedule.
6. With the model unavailable, a report publishes with metrics and no narrative.

## 10. Open Business Questions

- Whether to replace the breach heuristic with a learned model.
- Whether availability should be computed here or ingested.
- How to report across several environments in one organisation.
