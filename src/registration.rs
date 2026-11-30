// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Ops
// SPDX-License-Identifier: Apache-2.0

//! Service self-registration data for Serv8:Ops.
//!
//! Output via `--print-registration`. `sentin8-cli vertical enroll` provisions
//! the platform and vertical rows from it.
//!
//! See `registry.md` and `DESIGN.md` section 4.

use sentin8::registration::{
    AdminScope, EventTriggerDecl, M2mGrant, PgRole, PolicySetDecl, Registration, SqlMigration,
};

/// The pages Sentin8:Dash renders for this service.
///
/// Declared rather than discovered: Dash builds its sidebar from this list,
/// so a page that is not here is unreachable no matter what the renderer knows
/// about. The icons are Material Icons code points.
const ADMIN_PAGES: &[sentin8::registration::AdminUiPage] = &[
    sentin8::registration::AdminUiPage {
        route: "availability",
        label: "Availability targets",
        ui_endpoint: "/v1/admin/ui/availability",
        data_endpoint: "/v1/admin/availability",
        icon: "0xe1b1",
    },
    sentin8::registration::AdminUiPage {
        route: "capacity",
        label: "Capacity forecasts",
        ui_endpoint: "/v1/admin/ui/capacity",
        data_endpoint: "/v1/admin/capacity",
        icon: "0xe1b1",
    },
    sentin8::registration::AdminUiPage {
        route: "breach-risk",
        label: "Breach risk",
        ui_endpoint: "/v1/admin/ui/breach-risk",
        data_endpoint: "/v1/admin/breach-risk",
        icon: "0xe1b1",
    },
];

const SQL_1_INIT: &str = include_str!("../sql/init.sql");

const PG_ROLES: &[PgRole] = &[PgRole {
    scope: "serv8:ops:read,serv8:ops:write",
    role: "serv8_ops_service",
    bypass_rls: false,
    database: "serv8",
    cross_schema_grants: &[],
}];

const ADMIN_SCOPES: &[AdminScope] = &[
    AdminScope::Tuple("serv8:ops:admin", "serv8:ops:availability:read"),
    AdminScope::Tuple("serv8:ops:admin", "serv8:ops:availability:write"),
    AdminScope::Tuple("serv8:ops:admin", "serv8:ops:availability:test"),
    AdminScope::Tuple("serv8:ops:admin", "serv8:ops:capacity:read"),
    AdminScope::Tuple("serv8:ops:admin", "serv8:ops:capacity:write"),
    AdminScope::Tuple("serv8:ops:admin", "serv8:ops:sla:read"),
    AdminScope::Tuple("serv8:ops:admin", "serv8:ops:report:read"),
    AdminScope::Tuple("serv8:ops:admin", "serv8:ops:report:write"),
    AdminScope::Tuple("serv8:ops:admin", "serv8:ops:signal:write"),
    AdminScope::Tuple("serv8:ops:service", "serv8:ops:internal:scan"),
];

const M2M_GRANTS: &[M2mGrant] = &[
    M2mGrant {
        workload: "serv8:ops",
        scopes: &["sentin8:bus:produce", "sentin8:bus:consume"],
    },
    M2mGrant {
        workload: "ops",
        scopes: &["sentin8:bus:produce", "sentin8:bus:consume"],
    },
    M2mGrant {
        workload: "serv8:ops-policy",
        scopes: &["sentin8:bus:consume", "sentin8:stat:measure"],
    },
    M2mGrant {
        workload: "ops-policy",
        scopes: &["sentin8:bus:consume", "sentin8:stat:measure"],
    },
    M2mGrant {
        workload: "ops-audit",
        scopes: &["sentin8:sys:audit:write"],
    },
    // The database-free HostContextResolver's resolve workload: on a
    // cache miss it calls Sys `GET /v1/resolve/hostname` with this
    // certificate identity (sentin8-tls context.rs `resolve_transport`).
    // Without it the resolve 401s and every tenant hostname answers 421
    // (Misdirected Request) - the app shows "Could not load".
    M2mGrant {
        workload: "serv8-ops-tls",
        scopes: &["sentin8:sys:instances:read"],
    },

];

const POLICIES: &[PolicySetDecl] = &[PolicySetDecl {
    policy_set_name: "serv8-ops-authorization",
    description: "Read in the environment; write behind the administrative scope.",
    policies: r#"
permit(
    principal,
    action == Action::"serv8:ops:availability:read",
    resource
) when {
    principal.env_id != ""
    && (principal.scopes.contains("serv8:ops:availability:read")
        || principal.scopes.contains("serv8:ops:admin"))
};

permit(
    principal,
    action == Action::"serv8:ops:availability:write",
    resource
) when {
    principal.scopes.contains("serv8:ops:availability:write")
    || principal.scopes.contains("serv8:ops:admin")
};

permit(
    principal,
    action == Action::"serv8:ops:availability:test",
    resource
) when {
    principal.scopes.contains("serv8:ops:availability:test")
    || principal.scopes.contains("serv8:ops:admin")
};

permit(
    principal,
    action == Action::"serv8:ops:capacity:read",
    resource
) when {
    principal.env_id != ""
    && (principal.scopes.contains("serv8:ops:capacity:read")
        || principal.scopes.contains("serv8:ops:admin"))
};

permit(
    principal,
    action == Action::"serv8:ops:capacity:write",
    resource
) when {
    principal.scopes.contains("serv8:ops:capacity:write")
    || principal.scopes.contains("serv8:ops:admin")
};

permit(
    principal,
    action == Action::"serv8:ops:sla:read",
    resource
) when {
    principal.env_id != ""
    && (principal.scopes.contains("serv8:ops:sla:read")
        || principal.scopes.contains("serv8:ops:admin"))
};

permit(
    principal,
    action == Action::"serv8:ops:report:read",
    resource
) when {
    principal.env_id != ""
    && (principal.scopes.contains("serv8:ops:report:read")
        || principal.scopes.contains("serv8:ops:admin"))
};

permit(
    principal,
    action == Action::"serv8:ops:report:write",
    resource
) when {
    principal.scopes.contains("serv8:ops:report:write")
    || principal.scopes.contains("serv8:ops:admin")
};

permit(
    principal,
    action == Action::"serv8:ops:signal:write",
    resource
) when {
    principal.scopes.contains("serv8:ops:signal:write")
    || principal.scopes.contains("serv8:ops:admin")
};

permit(
    principal,
    action == Action::"serv8:ops:internal:scan",
    resource
) when {
    principal.scopes.contains("serv8:ops:internal:scan")
};
"#,
    schema: Some(
        r#"entity User { scopes: Set<String>, env_id: String };
entity Resource;
action "serv8:ops:availability:read" appliesTo { principal: [User], resource: [Resource] };
action "serv8:ops:availability:test" appliesTo { principal: [User], resource: [Resource] };
action "serv8:ops:availability:write" appliesTo { principal: [User], resource: [Resource] };
action "serv8:ops:capacity:read" appliesTo { principal: [User], resource: [Resource] };
action "serv8:ops:capacity:write" appliesTo { principal: [User], resource: [Resource] };
action "serv8:ops:internal:scan" appliesTo { principal: [User], resource: [Resource] };
action "serv8:ops:report:read" appliesTo { principal: [User], resource: [Resource] };
action "serv8:ops:report:write" appliesTo { principal: [User], resource: [Resource] };
action "serv8:ops:signal:write" appliesTo { principal: [User], resource: [Resource] };
action "serv8:ops:sla:read" appliesTo { principal: [User], resource: [Resource] };"#,
    ),
    mode: "enforced",
    default_enabled: true,
}];

/// The events this service consumes.
///
/// A reaction this service owns is a direct consumer of the stream, not a
/// function: the vertical routes work to the service that owns it.
fn event_triggers() -> &'static [EventTriggerDecl] {
    use std::sync::OnceLock;
    static TRIGGERS: OnceLock<&'static [EventTriggerDecl]> = OnceLock::new();
    TRIGGERS.get_or_init(|| {
        let decls = vec![
            EventTriggerDecl {
                event_type: "serv8:ticket:incident:closed",
                target: serde_json::json!({ "kind": "direct" }),
                consumer_group: "serv8-ops-metrics",
                retry: serde_json::json!({ "max_retries": 5, "backoff": "exponential" }),
            },
            EventTriggerDecl {
                event_type: "serv8:change:release:deployed",
                target: serde_json::json!({ "kind": "direct" }),
                consumer_group: "serv8-ops-availability",
                retry: serde_json::json!({ "max_retries": 5, "backoff": "exponential" }),
            },
        ];
        Box::leak(decls.into_boxed_slice())
    })
}

/// Print the registration JSON for the CLI.
///
/// # Errors
///
/// Propagates a serialization failure rather than emitting a partial document.
pub fn print(section: Option<String>) -> anyhow::Result<()> {
    let reg = Registration {
        service_type: "serv8:ops",
        subdomain: "ops",
        health_path: "/v1/health",
        exposure: "internal",
        admin_scopes: ADMIN_SCOPES,
        error_codes: &[],
        consent_providers: &[],
        consent_flows: &[],
        admin_ui: Some(sentin8::registration::AdminUi {
            label: "Serv8 Ops",
            icon: "0xe1b1",
            service_flag: "serv8_ops",
            pages: ADMIN_PAGES,
        }),
        sql_migrations: vec![SqlMigration {
            version: 1,
            name: "init",
            sql: SQL_1_INIT,
        }],
        pg_roles: PG_ROLES,
        policies: POLICIES,
        relations: &[],
        event_triggers: event_triggers(),
        schedules: &[],
        audit_findings: None,
        service_actions: None,
        m2m_grants: Some(M2M_GRANTS),
        openapi_url: "/openapi.json",
        openapi: crate::openapi::dump,
    };
    sentin8::registration::print_registration(section, &reg, crate::openapi::dump)
}
