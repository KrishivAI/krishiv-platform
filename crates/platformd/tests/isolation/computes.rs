// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Computes, their policies and tokens, and the statements they run.

use super::Class;

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    (
        "/api/v1/w/{ws}/statements/{statement}",
        Class::NotInSuite(
            "statements, computes' statement API: this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/statements/{statement}/result",
        Class::NotInSuite(
            "statements, computes' statement API: this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/network/allowlist",
        Class::NotInSuite(
            "the network allowlist, RT-T3, one of computes' routes: this suite does not mount computes yet; its \
             tables' row security is tested in the store's `tenancy`",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/compute-policies",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/compute-policies/compliance",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/compute-policies/{policy}",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}/capabilities",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}/decisions",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}/events",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}/queries",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}/report-tokens",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}/sessions",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}/workload",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/trust-roots.pem",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/compute-sizes",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
];
