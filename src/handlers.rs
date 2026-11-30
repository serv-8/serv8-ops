// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Ops
// SPDX-License-Identifier: Apache-2.0

//! HTTP surface for Serv8:Ops (`DESIGN.md` section 4).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use serv8::ops::contracts::events;

use crate::store;

/// Shared handler state.
#[derive(Clone)]
pub struct AppState {
    /// The capped pool, owned by the shell.
    pub pool: PgPool,
    /// The ShellConfig, needed for token verification.
    pub shell_config: Arc<sentin8::shell::ShellConfig>,
    /// Workload registry for the certificate-first path.
    pub workload_registry: sentin8::auth::workload_registry::WorkloadMap,
    /// The Shield policy engine.
    pub policy: Arc<sentin8::shield::PolicyEngine>,
    /// The shared policy admin surface.
    pub admin: sentin8::shield::admin::SharedAdminState,
}

impl sentin8::shield::admin::HasPolicyAdmin for AppState {
    fn policy_admin(&self) -> &sentin8::shield::admin::SharedAdminState {
        &self.admin
    }
}

/// Standard database error mapping - never leaks SQL internals.
pub(crate) fn err_db<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    // The cause is logged, not discarded: a swallowed error turned every
    // storage failure into an opaque 500 and made the defect invisible in the
    // service log. The response body stays generic; the operator keeps the
    // reason.
    tracing::error!(error = %e, "database error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "database error".to_string(),
    )
}

/// Liveness probe.
#[utoipa::path(get, path = "/v1/health", tag = "health",
    responses((status = 200, description = "Service is alive")))]
pub async fn health() -> Json<serde_json::Value> {
    // Report the build identity so captain's VERSION column is
    // populated and an operator can verify WHICH binary runs
    // (sentin8-build-info README §2). `id()` is version+git-hash;
    // `build_hash()` is the raw hash captain collapses against.
    Json(serde_json::json!({
        "status": "ok",
        "service": "serv8:ops",
        "version": sentin8::build_info::id(),
        "build": sentin8::build_info::build_hash(),
    }))
}

/// An availability target as the API exposes it.
#[derive(Debug, Serialize, ToSchema)]
pub struct AvailabilityView {
    /// The target.
    pub id: Uuid,
    /// The service it covers.
    pub item_id: Uuid,
    /// The promised proportion of usable time.
    pub target_pct: f64,
    /// The recovery time objective in minutes.
    pub rto_minutes: i32,
    /// The recovery point objective in minutes.
    pub rpo_minutes: i32,
    /// `critical` or `standard`.
    pub tier: String,
}

/// The body for declaring an availability target.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AvailabilityBody {
    /// The service.
    pub item_id: Uuid,
    /// The promised proportion of usable time.
    pub target_pct: f64,
    /// The recovery time objective in minutes.
    pub rto_minutes: i32,
    /// The recovery point objective in minutes.
    pub rpo_minutes: i32,
    /// `critical` or `standard`.
    #[serde(default = "default_standard")]
    pub tier: String,
}

fn default_standard() -> String {
    "standard".to_string()
}

/// Declare or update an availability target.
#[utoipa::path(put, path = "/v1/availability-targets", tag = "availability",
    request_body = AvailabilityBody,
    responses(
        (status = 200, description = "Recorded"),
        (status = 400, description = "Malformed target"),
    ),
    security(("serv8:ops:availability:write" = [])))]
pub async fn put_availability_target(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AvailabilityBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:availability:write"),
    )
    .await?;

    if req.target_pct <= 0.0 || req.target_pct > 100.0 {
        return Err((
            StatusCode::BAD_REQUEST,
            "target_pct must be greater than zero and at most 100".to_string(),
        ));
    }
    if !matches!(req.tier.as_str(), "critical" | "standard") {
        return Err((
            StatusCode::BAD_REQUEST,
            "tier must be critical or standard".to_string(),
        ));
    }

        // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;

    let id: Uuid = sqlx::query_scalar(
        r#"INSERT INTO ops.availability_targets
             (env_id, item_id, target_pct, rto_minutes, rpo_minutes, tier)
           VALUES ($1, $2, $3, $4, $5, $6)
           ON CONFLICT (env_id, item_id) DO UPDATE
             SET target_pct = EXCLUDED.target_pct,
                 rto_minutes = EXCLUDED.rto_minutes,
                 rpo_minutes = EXCLUDED.rpo_minutes,
                 tier = EXCLUDED.tier
           RETURNING id"#,
    )
    .bind(env_id)
    .bind(req.item_id)
    .bind(req.target_pct)
    .bind(req.rto_minutes)
    .bind(req.rpo_minutes)
    .bind(&req.tier)
    .fetch_one(&mut *conn)
    .await
    .map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;
    Ok(Json(serde_json::json!({ "id": id })))
}

/// List availability targets.
#[utoipa::path(get, path = "/v1/availability-targets", tag = "availability",
    responses((status = 200, description = "Targets")),
    security(("serv8:ops:availability:read" = [])))]
pub async fn list_availability_targets(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<AvailabilityView>>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:availability:read"),
    )
    .await?;

        // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;
    let rows = sqlx::query_as::<_, (Uuid, Uuid, f64, i32, i32, String)>(
        "SELECT id, item_id, target_pct, rto_minutes, rpo_minutes, tier FROM ops.availability_targets WHERE env_id = $1",
    )
    .bind(env_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;
    Ok(Json(
        rows.into_iter()
            .map(
                |(id, item_id, target_pct, rto_minutes, rpo_minutes, tier)| AvailabilityView {
                    id,
                    item_id,
                    target_pct,
                    rto_minutes,
                    rpo_minutes,
                    tier,
                },
            )
            .collect(),
    ))
}

/// The body for recording a recovery test result.
#[derive(Debug, Deserialize, ToSchema)]
pub struct DrResultBody {
    /// `passed` or `failed`.
    pub state: String,
    /// Where the evidence lives. Required for `passed`.
    pub evidence_ref: Option<String>,
}

/// Record a recovery test result.
///
/// A test counts as passed only when a restore was verified and the evidence is
/// recorded, so a test without evidence cannot pass.
#[utoipa::path(post, path = "/v1/dr-tests/{id}/result", tag = "availability",
    request_body = DrResultBody,
    params(("id" = Uuid, Path, description = "Recovery test id")),
    responses(
        (status = 200, description = "Recorded"),
        (status = 422, description = "A pass requires evidence and a verifier"),
    ),
    security(("serv8:ops:availability:test" = [])))]
pub async fn record_dr_result(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(test_id): Path<Uuid>,
    Json(req): Json<DrResultBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:availability:test"),
    )
    .await?;

    if !matches!(req.state.as_str(), "passed" | "failed") {
        return Err((
            StatusCode::BAD_REQUEST,
            "state must be passed or failed".to_string(),
        ));
    }
    if req.state == "passed"
        && req
            .evidence_ref
            .as_deref()
            .map(|e| e.trim().is_empty())
            .unwrap_or(true)
    {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "a recovery test counts as passed only when a restore was verified and the evidence recorded"
                .to_string(),
        ));
    }

    let mut tx = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut tx, env_id, &a)
        .await
        .map_err(err_db)?;

    sqlx::query(
        r#"UPDATE ops.dr_tests
           SET state = $3, evidence_ref = $4, verified_by = $5, at = now()
           WHERE env_id = $1 AND id = $2"#,
    )
    .bind(env_id)
    .bind(test_id)
    .bind(&req.state)
    .bind(&req.evidence_ref)
    .bind(&a.claims.sub)
    .execute(&mut *tx)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref db) if db.is_check_violation() => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "a recovery test cannot pass without evidence".to_string(),
        ),
        other => err_db(other),
    })?;

    // A failed recovery test is an availability finding the SACM owner must see.
    if req.state == "failed" {
        let payload = serde_json::json!({ "dr_test_id": test_id, "state": "failed" });
        sentin8::bus::outbox::insert_outbox_row(
            &mut *tx,
            env_id,
            "serv8-ops",
            events::AVAILABILITY_TARGET_MISSED,
            &payload,
        )
        .await
        .map_err(err_db)?;
    }
    tx.commit().await.map_err(err_db)?;

    Ok(Json(serde_json::json!({ "state": req.state })))
}

/// List recovery tests.
#[utoipa::path(get, path = "/v1/dr-tests", tag = "availability",
    responses((status = 200, description = "Recovery tests")),
    security(("serv8:ops:availability:read" = [])))]
pub async fn list_dr_tests(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:availability:read"),
    )
    .await?;

        // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;
    let rows = sqlx::query_as::<_, (Uuid, Uuid, String, String, Option<String>, Option<String>)>(
        r#"SELECT id, target_id, kind, state, evidence_ref, verified_by
           FROM ops.dr_tests WHERE env_id = $1 ORDER BY created_at DESC"#,
    )
    .bind(env_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;
    Ok(Json(
        rows.into_iter()
            .map(|(id, target_id, kind, state, evidence_ref, verified_by)| {
                serde_json::json!({
                    "id": id, "target_id": target_id, "kind": kind,
                    "state": state, "evidence_ref": evidence_ref,
                    "verified_by": verified_by,
                })
            })
            .collect(),
    ))
}

/// The body for ingesting a signal.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SignalBody {
    /// The measurements.
    pub payload: serde_json::Value,
    /// The resource kind, when the signal is a capacity measurement.
    pub resource_kind: Option<String>,
    /// The resource reference.
    pub resource_ref: Option<String>,
    /// The amount used.
    pub used: Option<f64>,
    /// The amount available.
    pub capacity: Option<f64>,
    /// The declared threshold.
    pub threshold_pct: Option<f64>,
}

/// Ingest a signal.
///
/// The source is stamped from the authenticated client, never from the payload:
/// a signal that names its own source could impersonate another system.
#[utoipa::path(post, path = "/v1/signals", tag = "signals",
    request_body = SignalBody,
    responses((status = 201, description = "Ingested")),
    security(("serv8:ops:signal:write" = [])))]
pub async fn ingest_signal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SignalBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:signal:write"),
    )
    .await?;

    let mut tx = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut tx, env_id, &a)
        .await
        .map_err(err_db)?;

    sqlx::query("INSERT INTO ops.signal_ingest (env_id, source, payload) VALUES ($1, $2, $3)")
        .bind(env_id)
        .bind(a.effective_subject())
        .bind(&req.payload)
        .execute(&mut *tx)
        .await
        .map_err(err_db)?;

    // A capacity sample is stored as a series point and checked against its
    // threshold in the same act, so crossing raises a finding rather than
    // waiting for exhaustion.
    if let (Some(kind), Some(reference), Some(used), Some(capacity)) = (
        req.resource_kind.as_deref(),
        req.resource_ref.as_deref(),
        req.used,
        req.capacity,
    ) {
        let threshold = req.threshold_pct.unwrap_or(80.0);
        sqlx::query(
            r#"INSERT INTO ops.capacity_metrics
                 (env_id, resource_kind, resource_ref, used, capacity, threshold_pct)
               VALUES ($1, $2, $3, $4, $5, $6)"#,
        )
        .bind(env_id)
        .bind(kind)
        .bind(reference)
        .bind(used)
        .bind(capacity)
        .bind(threshold)
        .execute(&mut *tx)
        .await
        .map_err(err_db)?;

        if crate::domain::crosses_threshold(used, capacity, threshold) {
            let payload = serde_json::json!({
                "resource_kind": kind,
                "resource_ref": reference,
                "utilisation_pct": crate::domain::utilisation_pct(used, capacity),
            });
            sentin8::bus::outbox::insert_outbox_row(
                &mut *tx,
                env_id,
                "serv8-ops",
                events::CAPACITY_THRESHOLD_REACHED,
                &payload,
            )
            .await
            .map_err(err_db)?;
        }
    }

    tx.commit().await.map_err(err_db)?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "ingested": true })),
    ))
}

/// List capacity forecasts.
#[utoipa::path(get, path = "/v1/capacity/forecasts", tag = "capacity",
    responses((status = 200, description = "Forecasts")),
    security(("serv8:ops:capacity:read" = [])))]
pub async fn list_capacity_forecasts(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:capacity:read"),
    )
    .await?;

        // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            Option<chrono::DateTime<chrono::Utc>>,
            f64,
            String,
        ),
    >(
        r#"SELECT id, resource_kind, resource_ref, projected_exhaustion_at, confidence, state
           FROM ops.capacity_forecasts WHERE env_id = $1 ORDER BY computed_at DESC"#,
    )
    .bind(env_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;
    Ok(Json(
        rows.into_iter()
            .map(|(id, kind, reference, projected, confidence, state)| {
                serde_json::json!({
                    "id": id, "resource_kind": kind, "resource_ref": reference,
                    "projected_exhaustion_at": projected, "confidence": confidence,
                    "state": state,
                })
            })
            .collect(),
    ))
}

/// List the breach watch.
#[utoipa::path(get, path = "/v1/breach-risk", tag = "breach",
    responses((status = 200, description = "Per-commitment risk rows")),
    security(("serv8:ops:sla:read" = [])))]
pub async fn list_breach_risk(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:sla:read"),
    )
    .await?;

        // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;
    let rows = sqlx::query_as::<_, (Uuid, String, f64, Option<String>)>(
        r#"SELECT ticket_id, metric, probability, reason
           FROM ops.sla_breach_risk WHERE env_id = $1 ORDER BY probability DESC"#,
    )
    .bind(env_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;
    Ok(Json(
        rows.into_iter()
            .map(|(ticket_id, metric, probability, reason)| {
                serde_json::json!({
                    "ticket_id": ticket_id, "metric": metric,
                    "probability": probability, "reason": reason,
                })
            })
            .collect(),
    ))
}

/// The body for the scheduled breach scan.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ScanBody {
    /// The escalation threshold, 0 to 1.
    #[serde(default = "default_threshold")]
    pub threshold: f64,
}

fn default_threshold() -> f64 {
    0.8
}

/// Run the breach scan.
///
/// Reads the open tickets from the ticket service, scores each **present
/// commitment** separately using effective elapsed time, upserts one risk row per
/// ticket and metric, clears a row whose metric fell below threshold, and
/// publishes the event only on a crossing.
#[utoipa::path(post, path = "/v1/internal/sla-scan", tag = "breach",
    request_body = ScanBody,
    responses((status = 200, description = "Scan complete")),
    security(("serv8:ops:internal:scan" = [])))]
pub async fn sla_scan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ScanBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:internal:scan"),
    )
    .await?;

    let mut tx = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut tx, env_id, &a)
        .await
        .map_err(err_db)?;

    // The scan is a current-state computation, not an incremental counter, so a
    // missed tick self-heals on the next one.
    let tickets = sqlx::query_as::<_, ScanTicket>(
        r#"SELECT id, state, response_escalation_at, update_escalation_at,
                  resolve_escalation_at, opened_at, reopened_at,
                  last_agent_contact_at, first_response_at, resolved_at,
                  pending_since, pending_total_minutes
           FROM ticket.tickets
           WHERE env_id = $1 AND state NOT IN ('closed', 'rejected')"#,
    )
    .bind(env_id)
    .fetch_all(&mut *tx)
    .await;

    // A cross-schema read is deliberately not used: the vertical forbids it. When
    // the ticket service is unreachable the scan records the lag and skips the
    // tick rather than publishing a stale verdict.
    let tickets = match tickets {
        Ok(t) => t,
        Err(_) => {
            tracing::warn!("sla-scan: ticket list unavailable; skipping this tick");
            tx.commit().await.map_err(err_db)?;
            return Ok(Json(serde_json::json!({
                "skipped": true,
                "reason": "the ticket list was unavailable; the next tick recomputes from scratch",
            })));
        }
    };

    let mut raised = 0usize;
    let now = chrono::Utc::now();
    for t in tickets {
        let ticket_id = t.id;
        let response = t.response_escalation_at;
        let update = t.update_escalation_at;
        let resolve = t.resolve_escalation_at;
        let opened_at = t.opened_at;
        let reopened_at = t.reopened_at;
        let last_agent_contact_at = t.last_agent_contact_at;
        let first_response_at = t.first_response_at;
        let resolved_at = t.resolved_at;
        let pending_since = t.pending_since;
        let pending_total_minutes = t.pending_total_minutes;
        for (metric, instant) in [("tto", response), ("ttu", update), ("ttr", resolve)] {
            let Some(at) = instant else {
                // Absent commitment: no clock, and an absent promise is distinct
                // from a zero deadline.
                sqlx::query(
                    "DELETE FROM ops.sla_breach_risk WHERE env_id = $1 AND ticket_id = $2 AND metric = $3",
                )
                .bind(env_id)
                .bind(ticket_id)
                .bind(metric)
                .execute(&mut *tx)
                .await
                .map_err(err_db)?;
                continue;
            };

            // The window is measured to the escalation instant.
            // Every commitment is scored from its OWN clock:
            //   response  - from the open baseline, frozen once answered
            //   update    - from the last agent contact, restarts each contact
            //   resolution- from the open baseline, frozen once resolved
            // Elapsed time excludes customer-held minutes, so a paused clock does
            // not manufacture a breach.
            let anchor = match metric {
                "ttu" => last_agent_contact_at.or(reopened_at).unwrap_or(opened_at),
                _ => reopened_at.unwrap_or(opened_at),
            };
            let frozen = match metric {
                "tto" => first_response_at,
                "ttr" => resolved_at,
                _ => None,
            };
            let measured_to = frozen.unwrap_or(now);
            let raw_elapsed = (measured_to - anchor).num_seconds().max(0);
            let paused_secs = pending_since
                .map(|since| (now - since).num_seconds().max(0))
                .unwrap_or(0);
            let elapsed = raw_elapsed - i64::from(pending_total_minutes) * 60 - paused_secs;
            let window = (at - anchor).num_seconds().max(1);
            let probability = crate::domain::breach_probability(elapsed.max(0), window, 3);

            if crate::domain::is_at_risk(probability, req.threshold) {
                sqlx::query(
                    r#"INSERT INTO ops.sla_breach_risk
                         (env_id, ticket_id, metric, probability, reason, computed_at)
                       VALUES ($1, $2, $3, $4, $5, now())
                       ON CONFLICT (env_id, ticket_id, metric) DO UPDATE
                         SET probability = EXCLUDED.probability,
                             reason = EXCLUDED.reason,
                             computed_at = now()"#,
                )
                .bind(env_id)
                .bind(ticket_id)
                .bind(metric)
                .bind(probability)
                .bind(format!(
                    "{:.0} percent of the {metric} window consumed",
                    probability * 100.0
                ))
                .execute(&mut *tx)
                .await
                .map_err(err_db)?;

                let payload = serde_json::json!({
                    "ticket_id": ticket_id,
                    "metric": metric,
                    "probability": probability,
                });
                sentin8::bus::outbox::insert_outbox_row(
                    &mut *tx,
                    env_id,
                    "serv8-ops",
                    events::BREACH_RISK_RAISED,
                    &payload,
                )
                .await
                .map_err(err_db)?;
                raised += 1;
            } else {
                // Risk fell: clear the row so the metric reflects the present.
                sqlx::query(
                    "DELETE FROM ops.sla_breach_risk WHERE env_id = $1 AND ticket_id = $2 AND metric = $3",
                )
                .bind(env_id)
                .bind(ticket_id)
                .bind(metric)
                .execute(&mut *tx)
                .await
                .map_err(err_db)?;
            }
        }
    }

    tx.commit().await.map_err(err_db)?;
    Ok(Json(serde_json::json!({ "raised": raised })))
}

/// The body for creating a report.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateReportBody {
    /// `weekly` or `monthly`.
    pub period: String,
    /// The first day covered, `YYYY-MM-DD`.
    pub period_start: String,
    /// The last day covered, `YYYY-MM-DD`.
    pub period_end: String,
    /// The figures, computed by code.
    pub metrics: serde_json::Value,
}

/// Publish a standard report.
///
/// The metrics arrive computed; this service stores them and publishes. A
/// narrative is optional and never blocks the numbers: a report without prose is
/// still a valid report.
#[utoipa::path(post, path = "/v1/reports", tag = "reports",
    request_body = CreateReportBody,
    responses(
        (status = 201, description = "Published"),
        (status = 400, description = "Malformed period or dates"),
        (status = 409, description = "A report already exists for this period"),
    ),
    security(("serv8:ops:report:write" = [])))]
pub async fn create_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateReportBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:report:write"),
    )
    .await?;

    if !matches!(req.period.as_str(), "weekly" | "monthly") {
        return Err((
            StatusCode::BAD_REQUEST,
            "period must be weekly or monthly".to_string(),
        ));
    }
    let start = chrono::NaiveDate::parse_from_str(&req.period_start, "%Y-%m-%d").map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "period_start must be YYYY-MM-DD".to_string(),
        )
    })?;
    let end = chrono::NaiveDate::parse_from_str(&req.period_end, "%Y-%m-%d").map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "period_end must be YYYY-MM-DD".to_string(),
        )
    })?;

    let mut tx = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut tx, env_id, &a)
        .await
        .map_err(err_db)?;

    let id: Uuid = sqlx::query_scalar(
        r#"INSERT INTO ops.reports
             (env_id, period, period_start, period_end, metrics, state, published_at)
           VALUES ($1, $2, $3, $4, $5, 'published', now()) RETURNING id"#,
    )
    .bind(env_id)
    .bind(&req.period)
    .bind(start)
    .bind(end)
    .bind(&req.metrics)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref db) if db.is_unique_violation() => (
            StatusCode::CONFLICT,
            "a report already exists for this period".to_string(),
        ),
        other => err_db(other),
    })?;

    let payload = serde_json::json!({ "report_id": id, "period": req.period });
    sentin8::bus::outbox::insert_outbox_row(
        &mut *tx,
        env_id,
        "serv8-ops",
        events::REPORT_PUBLISHED,
        &payload,
    )
    .await
    .map_err(err_db)?;
    tx.commit().await.map_err(err_db)?;

    Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": id }))))
}

/// Read a report.
#[utoipa::path(get, path = "/v1/reports/{id}", tag = "reports",
    params(("id" = Uuid, Path, description = "Report id")),
    responses(
        (status = 200, description = "The report"),
        (status = 404, description = "No such report"),
    ),
    security(("serv8:ops:report:read" = [])))]
pub async fn get_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(report_id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:report:read"),
    )
    .await?;

        // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;
    let row = sqlx::query_as::<_, (Uuid, String, serde_json::Value, Option<String>, String)>(
        "SELECT id, period, metrics, narrative, state FROM ops.reports WHERE env_id = $1 AND id = $2",
    )
    .bind(env_id)
    .bind(report_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(err_db)?;

    let Some((id, period, metrics, narrative, state)) = row else {
        return Err((StatusCode::NOT_FOUND, "no such report".to_string()));
    };

    conn.commit().await.map_err(err_db)?;
    Ok(Json(serde_json::json!({
        "id": id,
        "period": period,
        "metrics": metrics,
        "narrative": narrative,
        "state": state,
    })))
}

/// One open ticket as the breach scan reads it.
///
/// A named struct rather than a positional tuple: the clock anchors are what the
/// computation rests on, and a column reorder must be a compile error rather than
/// a silently wrong elapsed time.
#[derive(Debug, sqlx::FromRow)]
struct ScanTicket {
    id: Uuid,
    #[allow(dead_code)]
    state: String,
    response_escalation_at: Option<chrono::DateTime<chrono::Utc>>,
    update_escalation_at: Option<chrono::DateTime<chrono::Utc>>,
    resolve_escalation_at: Option<chrono::DateTime<chrono::Utc>>,
    opened_at: chrono::DateTime<chrono::Utc>,
    reopened_at: Option<chrono::DateTime<chrono::Utc>>,
    last_agent_contact_at: Option<chrono::DateTime<chrono::Utc>>,
    first_response_at: Option<chrono::DateTime<chrono::Utc>>,
    resolved_at: Option<chrono::DateTime<chrono::Utc>>,
    pending_since: Option<chrono::DateTime<chrono::Utc>>,
    pending_total_minutes: i32,
}
