// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Ops
// SPDX-License-Identifier: Apache-2.0

//! Sentin8 Serv8:Ops.
//!
//! Availability, capacity, the breach watch and reporting. Two properties
//! are load-bearing: breach risk is scored per commitment, and a
//! report's numbers are computed by code (`DESIGN.md` section 2 and 8).

#![deny(missing_docs)]

/// Request authentication - certificate first, bearer fallback.
/// The admin UI page definitions.
pub mod admin;
/// Request authentication.
pub mod auth;
/// Pure domain logic.
pub mod capacity;
pub mod domain;
/// HTTP handlers.
pub mod handlers;
/// OpenAPI spec assembly.
pub mod openapi;
/// The Shield authorization bridge.
pub mod policy;
/// Service self-registration declarations.
pub mod registration;
/// Axum router and state construction.
pub mod server;
/// Storage: the SQL behind each handler.
/// Operational visibility.
pub mod status;
/// Storage: the SQL behind each handler.
pub mod store;
