// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Ops
// SPDX-License-Identifier: Apache-2.0

//! The capacity forecast.
//!
//! A daily job fits a trend to each resource's recent usage, projects the day the
//! resource crosses its threshold, and writes the answer with the confidence it
//! deserves. It also drafts what to ask for. It never asks: the draft is text for
//! a human to read, edit and send, and an order placed by a job is an order
//! nobody chose (`DESIGN.md` section 8 invariant 9).
//!
//! # A trend fit is a claim, and the claim is bounded
//!
//! Three decisions make the answer honest rather than merely plausible.
//!
//! The fit is a least-squares line over the recent window, not a curve. A curve
//! fits the past better and the future worse: with twenty points it will happily
//! find a wobble and extrapolate it into a cliff. A line admits it knows one
//! thing, which is the direction of travel.
//!
//! The projection is refused when the slope is not distinguishable from flat.
//! Every noisy series has a non-zero fitted slope, and projecting it produces a
//! confident date for an exhaustion that will never happen. A resource that is
//! not measurably growing is reported as stable, because that is what it is.
//!
//! The confidence is the fit's own quality, reported rather than implied. A
//! projection from four scattered points and a projection from forty tight ones
//! are not the same claim, and a consumer that cannot see the difference will
//! treat both as dates.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use serv8::ops::contracts::events;

use crate::handlers::AppState;
use crate::store;

/// Standard database error mapping - never leaks SQL internals.
fn err_db<E>(_e: E) -> (StatusCode, String) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "database error".to_string(),
    )
}

/// The forecast horizon: a projection further out than this is not actionable.
///
/// A date two years away is not a plan, it is a curiosity. Bounding the horizon
/// keeps every written forecast inside the window where somebody can still do
/// something about it.
const HORIZON_DAYS: f64 = 180.0;

/// How many recent samples the fit uses.
///
/// Bounded so that a resource's whole history does not drown its present: a
/// cluster that grew quickly a year ago and has been flat since is not growing.
const WINDOW: i64 = 30;

/// The smallest slope, as a fraction of capacity per day, worth projecting.
///
/// A slope below this is indistinguishable from the jitter of a steady series.
/// The value is a judgement, and it is the one that matters most: too low and
/// every resource acquires a false date, too high and a slow leak is missed. One
/// tenth of a percent of capacity per day reaches the threshold from half-used in
/// about a year, which is the point where a forecast stops being interesting.
const MIN_SLOPE_FRACTION: f64 = 0.001;

/// The number of samples below which no fit is attempted.
const MIN_SAMPLES: usize = 4;

/// The result of one forecast run.
#[derive(Debug, Serialize, ToSchema)]
pub struct ForecastRunResult {
    /// How many resources were fitted.
    pub resources: u64,
    /// How many produced a projection inside the horizon.
    pub projected: u64,
    /// How many were stable enough that no date was projected.
    pub stable: u64,
    /// How many were skipped for having too little history.
    pub insufficient: u64,
    /// The horizon the run used, in days.
    pub horizon_days: f64,
}

/// One sample: day offset from now, used, capacity, threshold percentage.
type Sample = (f64, f64, f64, f64);

/// The samples of one resource, keyed by kind and reference.
type Series = std::collections::BTreeMap<(String, String), Vec<Sample>>;

/// A fitted trend.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Trend {
    /// Capacity consumed per day.
    pub slope_per_day: f64,
    /// The intercept at the start of the window.
    pub intercept: f64,
    /// The coefficient of determination, in `[0, 1]`.
    ///
    /// How much of the variance the line explains. A tight series with a clear
    /// direction scores near 1; a scatter with a fitted slope scores near 0, and
    /// the difference is exactly what a consumer needs to know.
    pub r_squared: f64,
}

/// Fit a least-squares line through `(day, used)` samples.
///
/// Returns `None` when there are too few points to fit, or when every sample
/// falls on the same day - a fit through a vertical line is undefined, and
/// returning a slope of infinity would be worse than returning nothing.
pub fn fit_trend(points: &[(f64, f64)]) -> Option<Trend> {
    if points.len() < MIN_SAMPLES {
        return None;
    }
    let n = points.len() as f64;
    let mean_x = points.iter().map(|(x, _)| x).sum::<f64>() / n;
    let mean_y = points.iter().map(|(_, y)| y).sum::<f64>() / n;

    let mut sxx = 0.0;
    let mut sxy = 0.0;
    for (x, y) in points {
        sxx += (x - mean_x) * (x - mean_x);
        sxy += (x - mean_x) * (y - mean_y);
    }
    // Every sample on one day. There is no direction to travel in.
    if sxx.abs() < f64::EPSILON {
        return None;
    }

    let slope = sxy / sxx;
    let intercept = mean_y - slope * mean_x;

    let mut ss_res = 0.0;
    let mut ss_tot = 0.0;
    for (x, y) in points {
        let predicted = slope * x + intercept;
        ss_res += (y - predicted) * (y - predicted);
        ss_tot += (y - mean_y) * (y - mean_y);
    }
    // A perfectly flat series has no variance to explain. The line is exactly
    // right and explains all of nothing, so it scores 1 by the only definition
    // that stays usable: no residual against no variance.
    let r_squared = if ss_tot.abs() < f64::EPSILON {
        if ss_res.abs() < f64::EPSILON {
            1.0
        } else {
            0.0
        }
    } else {
        (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
    };

    Some(Trend {
        slope_per_day: slope,
        intercept,
        r_squared,
    })
}

/// The number of days until a resource that starts at `now_used` reaches
/// `capacity`, under a trend.
///
/// `None` means no projection is warranted: the resource is flat or falling, the
/// projection lands beyond the horizon, or it has already passed. The last case
/// is not `Some(0)`: a resource at its threshold is a present-tense operational
/// problem, and dressing it as a forecast would put it in the wrong queue.
pub fn days_to_threshold(
    trend: &Trend,
    now_day: f64,
    capacity: f64,
    threshold_pct: f64,
) -> Option<f64> {
    let threshold = capacity * (threshold_pct / 100.0);
    let floor = capacity * MIN_SLOPE_FRACTION;
    if trend.slope_per_day <= floor {
        return None;
    }
    let now_used = trend.slope_per_day * now_day + trend.intercept;
    let remaining = threshold - now_used;
    if remaining <= 0.0 {
        return None;
    }
    let days = remaining / trend.slope_per_day;
    if days > HORIZON_DAYS {
        return None;
    }
    Some(days)
}

/// The draft text for a scaling or procurement request.
///
/// Text, and only text. It names the resource, the measurement, the projection
/// and the confidence, and it states what it is not: an order. The wording is
/// deliberately plain, because the person reading it is deciding whether to spend
/// money and needs the numbers rather than a narrative.
pub fn draft_request(kind: &str, reference: &str, days: f64, confidence: f64) -> String {
    format!(
        "Capacity request: {kind} '{reference}' is projected to cross its threshold in \
         approximately {days:.0} days (confidence {confidence:.2}). \
         Please review and either scale the resource or record why the current headroom is \
         sufficient. This draft places no order."
    )
}

/// Fit a trend per resource and write the forecasts.
///
/// Idempotent per run in the sense that matters: each run writes one forecast per
/// resource that has a projection, and supersedes the open forecast it replaces.
/// A resource that has become stable has its open forecast dismissed rather than
/// left standing, because a stale projection is a false alarm that never expires.
#[utoipa::path(post, path = "/v1/internal/capacity-forecast", tag = "capacity",
    responses((status = 200, description = "Forecast run complete", body = ForecastRunResult)))]
pub async fn run_capacity_forecast(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ForecastRunResult>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:capacity:write"),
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

    // The samples, newest first, bounded to the window per resource. The window
    // is applied in SQL so a resource with a long history does not drag its whole
    // series across the wire.
    let rows: Vec<(String, String, f64, f64, f64, f64)> = sqlx::query_as(
        "SELECT resource_kind, resource_ref, used, capacity, threshold_pct, \
                EXTRACT(EPOCH FROM (now() - at)) / 86400.0 \
         FROM ( \
             SELECT *, row_number() OVER ( \
                 PARTITION BY resource_kind, resource_ref ORDER BY at DESC \
             ) AS rn FROM ops.capacity_metrics WHERE env_id = $1 \
         ) ranked WHERE rn <= $2 ORDER BY resource_kind, resource_ref, at DESC",
    )
    .bind(env_id)
    .bind(WINDOW)
    .fetch_all(&mut *conn)
    .await
    .map_err(err_db)?;

    // Group the samples by resource. A resource is the pair, never the reference
    // alone: the same name can be a storage volume and an API quota.
    let mut series: Series = Series::new();
    for (kind, reference, used, capacity, threshold, age_days) in rows {
        series
            .entry((kind, reference))
            .or_default()
            .push((-age_days, used, capacity, threshold));
    }

    let mut result = ForecastRunResult {
        resources: series.len() as u64,
        projected: 0,
        stable: 0,
        insufficient: 0,
        horizon_days: HORIZON_DAYS,
    };

    let mut tx = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut tx, env_id, &a)
        .await
        .map_err(err_db)?;

    for ((kind, reference), mut samples) in series {
        // The samples arrive newest first; the fit wants them in time order and
        // only needs the two coordinates.
        samples.reverse();
        let points: Vec<(f64, f64)> = samples
            .iter()
            .map(|(day, used, _, _)| (*day, *used))
            .collect();
        let Some(latest) = samples.last() else {
            continue;
        };
        let capacity = latest.2;
        let threshold = latest.3;
        let now_day = latest.0;

        let Some(trend) = fit_trend(&points) else {
            result.insufficient += 1;
            continue;
        };

        let projected = days_to_threshold(&trend, now_day, capacity, threshold);
        let Some(days) = projected else {
            result.stable += 1;
            // A resource that has become stable supersedes its own open
            // forecast: leaving it standing is a false alarm that never
            // expires.
            sqlx::query(
                "UPDATE ops.capacity_forecasts SET state = 'dismissed' \
                 WHERE env_id = $1 AND resource_kind = $2 AND resource_ref = $3 \
                   AND state = 'open'",
            )
            .bind(env_id)
            .bind(&kind)
            .bind(&reference)
            .execute(&mut *tx)
            .await
            .map_err(err_db)?;
            continue;
        };
        result.projected += 1;

        let exhaustion_at = chrono::Utc::now() + chrono::Duration::seconds((days * 86400.0) as i64);
        let draft = draft_request(&kind, &reference, days, trend.r_squared);

        // One open forecast per resource. The partial unique index refuses a
        // second, so the previous open row is superseded in the same statement
        // group rather than left to collide.
        sqlx::query(
            "UPDATE ops.capacity_forecasts SET state = 'dismissed' \
             WHERE env_id = $1 AND resource_kind = $2 AND resource_ref = $3 AND state = 'open'",
        )
        .bind(env_id)
        .bind(&kind)
        .bind(&reference)
        .execute(&mut *tx)
        .await
        .map_err(err_db)?;

        sqlx::query(
            "INSERT INTO ops.capacity_forecasts \
                 (env_id, resource_kind, resource_ref, projected_exhaustion_at, confidence, \
                  draft_request, state) \
             VALUES ($1, $2, $3, $4, $5, $6, 'open')",
        )
        .bind(env_id)
        .bind(&kind)
        .bind(&reference)
        .bind(exhaustion_at)
        .bind(trend.r_squared)
        .bind(&draft)
        .execute(&mut *tx)
        .await
        .map_err(err_db)?;
    }

    let payload = serde_json::json!({
        "resources": result.resources,
        "projected": result.projected,
        "stable": result.stable,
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

    tx.commit().await.map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;
    Ok(Json(result))
}

/// The query for a forecast list.
#[derive(Debug, Deserialize)]
pub struct ForecastQuery {
    /// Restrict to one resource kind.
    pub resource_kind: Option<String>,
}

/// Mark a forecast as actioned or dismissed.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ForecastDecisionBody {
    /// `actioned` or `dismissed`.
    pub state: String,
}

/// Decide a forecast.
///
/// The decision is recorded rather than the row deleted: a dismissed forecast
/// that vanished would be re-derived by the next run and re-raised as new, and
/// the operator would dismiss the same warning every day.
#[utoipa::path(post, path = "/v1/capacity/forecasts/{id}/decide", tag = "capacity",
    params(("id" = Uuid, Path, description = "Forecast id")),
    request_body = ForecastDecisionBody,
    responses(
        (status = 204, description = "Decision recorded"),
        (status = 400, description = "Unknown state"),
        (status = 404, description = "No such forecast"),
    ),
    security(("serv8:ops:capacity:write" = [])))]
pub async fn decide_forecast(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
    Json(req): Json<ForecastDecisionBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:ops:capacity:write"),
    )
    .await?;

    if req.state != "actioned" && req.state != "dismissed" {
        return Err((
            StatusCode::BAD_REQUEST,
            "state must be 'actioned' or 'dismissed'".into(),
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

    let affected =
        sqlx::query("UPDATE ops.capacity_forecasts SET state = $3 WHERE env_id = $1 AND id = $2")
            .bind(env_id)
            .bind(id)
            .bind(&req.state)
            .execute(&mut *conn)
            .await
            .map_err(err_db)?;

    if affected.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "no such forecast".into()));
    }
    conn.commit().await.map_err(err_db)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Thirty days of a steady climb, one unit a day from zero.
    fn climbing() -> Vec<(f64, f64)> {
        (0..30)
            .map(|d| (f64::from(d), 50.0 + f64::from(d)))
            .collect()
    }

    #[test]
    fn a_steady_climb_is_fitted_with_a_slope_of_one() {
        let trend = fit_trend(&climbing()).expect("thirty points fit");
        assert!((trend.slope_per_day - 1.0).abs() < 1e-9);
        // A series that is exactly a line is explained entirely by it.
        assert!((trend.r_squared - 1.0).abs() < 1e-9);
    }

    #[test]
    fn too_few_samples_produce_no_fit_rather_than_a_guess() {
        // Three points determine a quadratic and constrain nothing about the
        // future, so a trend drawn through them would be invented.
        assert!(fit_trend(&[(0.0, 1.0), (1.0, 2.0), (2.0, 3.0)]).is_none());
        assert!(fit_trend(&[]).is_none());
    }

    #[test]
    fn samples_all_on_one_day_produce_no_fit() {
        // The slope of a vertical line is infinite, and an infinite slope would
        // project an exhaustion date of "immediately" for a resource measured
        // twice in one second.
        let same_day = vec![(1.0, 10.0), (1.0, 20.0), (1.0, 30.0), (1.0, 40.0)];
        assert!(fit_trend(&same_day).is_none());
    }

    #[test]
    fn a_flat_series_is_reported_as_stable_not_as_a_distant_date() {
        // Every noisy steady series has a non-zero fitted slope. Projecting it
        // would produce a confident date for an exhaustion that never happens.
        let flat: Vec<(f64, f64)> = (0..30).map(|d| (f64::from(d), 50.0)).collect();
        let trend = fit_trend(&flat).expect("thirty points fit");
        assert!(trend.slope_per_day.abs() < 1e-12);
        assert_eq!(days_to_threshold(&trend, 29.0, 100.0, 80.0), None);
    }

    #[test]
    fn a_falling_series_is_reported_as_stable() {
        // A resource in decline is the one case where the future is certainly
        // better, and projecting it as a problem would be actively wrong.
        let falling: Vec<(f64, f64)> = (0..30)
            .map(|d| (f64::from(d), 80.0 - f64::from(d)))
            .collect();
        let trend = fit_trend(&falling).expect("thirty points fit");
        assert!(trend.slope_per_day < 0.0);
        assert_eq!(days_to_threshold(&trend, 29.0, 100.0, 80.0), None);
    }

    #[test]
    fn a_projection_beyond_the_horizon_is_not_written() {
        // One unit a day from 10 to 80 needs seventy days, which is inside the
        // horizon; from 10 to a threshold needing two hundred is not.
        let trend = fit_trend(&climbing()).expect("thirty points fit");
        // At day 29 the resource is at 79 of 100, with the threshold at 80.
        // One unit a day means it arrives tomorrow.
        let days = days_to_threshold(&trend, 29.0, 100.0, 80.0).expect("inside the horizon");
        assert!(
            (days - 1.0).abs() < 1e-6,
            "expected about one day, got {days}"
        );

        // The same trend against a threshold it cannot reach inside the horizon.
        let far = days_to_threshold(&trend, 29.0, 100_000.0, 80.0);
        assert_eq!(far, None);
    }

    #[test]
    fn a_resource_already_past_its_threshold_is_not_given_a_future_date() {
        // It is a present-tense problem, and a forecast would put it in the
        // wrong queue.
        let trend = fit_trend(&climbing()).expect("thirty points fit");
        assert_eq!(days_to_threshold(&trend, 29.0, 100.0, 50.0), None);
    }

    #[test]
    fn a_noisy_series_scores_lower_confidence_than_a_clean_one() {
        // The two projections are not the same claim, and a consumer that
        // cannot see the difference will treat both as dates.
        let clean = fit_trend(&climbing()).expect("fit");
        let noisy: Vec<(f64, f64)> = (0..30)
            .map(|d| {
                let wobble = if d % 2 == 0 { 15.0 } else { -15.0 };
                (f64::from(d), 50.0 + f64::from(d) + wobble)
            })
            .collect();
        let ragged = fit_trend(&noisy).expect("fit");
        assert!(
            ragged.r_squared < clean.r_squared,
            "a wobbling series must not claim the confidence of a clean one"
        );
    }

    #[test]
    fn the_draft_states_that_it_places_no_order() {
        // The person reading it is deciding whether to spend money, and the text
        // has to be unambiguous about what it is.
        let draft = draft_request("storage", "vol-orders", 12.0, 0.93);
        assert!(draft.contains("vol-orders"));
        assert!(draft.contains("12 days"));
        assert!(draft.contains("places no order"));
    }
}
