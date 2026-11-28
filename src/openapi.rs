// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Ops
// SPDX-License-Identifier: Apache-2.0

//! OpenAPI document for Serv8:Ops.

use utoipa::OpenApi;

/// The assembled OpenAPI document.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Serv8:Ops",
        description = "Availability and continuity, capacity thresholds and forecasts, the per-commitment breach watch whose elapsed time excludes customer-held minutes, and reports whose numbers are computed by code.",
        license(name = "Apache-2.0")
    ),
    paths(
        crate::handlers::health,
        crate::status::operational_status,
        crate::admin::render_page,
        crate::handlers::list_availability_targets,
        crate::handlers::put_availability_target,
        crate::handlers::list_dr_tests,
        crate::handlers::record_dr_result,
        crate::handlers::ingest_signal,
        crate::handlers::list_capacity_forecasts,
        crate::capacity::run_capacity_forecast,
        crate::capacity::decide_forecast,
        crate::handlers::list_breach_risk,
        crate::handlers::sla_scan,
        crate::handlers::create_report,
        crate::handlers::get_report,
    ),
    components(schemas(
        crate::status::OperationalStatus,
        crate::capacity::ForecastRunResult,
        crate::capacity::ForecastDecisionBody,
        crate::handlers::AvailabilityView,
        crate::handlers::AvailabilityBody,
        crate::handlers::DrResultBody,
        crate::handlers::SignalBody,
        crate::handlers::ScanBody,
        crate::handlers::CreateReportBody,
    )),
    tags(
        (name = "health", description = "Liveness"),
        (name = "status", description = "Operational lags"),
        (name = "availability", description = "Availability and continuity"),
        (name = "capacity", description = "Capacity"),
        (name = "breach", description = "The breach watch"),
        (name = "signals", description = "Signal ingest"),
        (name = "reports", description = "Reports"),
    )
)]
pub struct OpsOpenApi;

/// Serialize the OpenAPI document for the registration dump.
///
/// Returns `Value::Null` rather than panicking: this runs inside the CLI's
/// `--print-registration` path, where a panic would surface as an opaque
/// process crash instead of a diagnosable error.
pub fn dump() -> serde_json::Value {
    use utoipa::OpenApi as _;
    serde_json::to_value(OpsOpenApi::openapi()).unwrap_or(serde_json::Value::Null)
}
