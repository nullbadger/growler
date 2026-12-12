# Security policy and reporting

## Report privately

Use the [repository's Security tab](https://github.com/nullbadger/growler/security) to contact the maintainers through a private vulnerability report if available. Include the package versions, enabled features, deployment assumptions, expected behavior and impact. Remove credentials and customer data. Do not post sensitive details in a public issue.

The project has no published response SLA or separate reporting program. Public repository access and a working private reporting route still need to be confirmed before publication ([gate B2](verification.md#release-gates)).

## Versions

| Packages | Guidance |
|---|---|
| `growler` and `growler-macros` 0.1.0 | Avoid. Known problems include unchecked variant paths, bypassed member authorization, ignored bounds, duplicate writes and resource exhaustion. |
| 0.2.0 candidate | Fixes are present in the working tree. Verify the published version and matching macro package before upgrading. See the [changelog and migration guide](CHANGELOG.md). |

## Before exposing a service

1. **Control access to the listener.** `bind` and `serve` require loopback. `router` and reverse proxies can expose those routes. Supply TLS where needed, request deadlines, concurrency and rate limits, and an explicit browser origin policy. Never deploy the demo's credential-bearing pages with real secrets.
2. **Bind a stable caller to verified credentials.** The supplied cookie authenticator requires an allowed `Origin` and rejects cross-site requests. Reject untrusted identity headers. Limit the lifetime of live streams; authentication occurs at admission.
3. **Enforce data access in the application.** Install field policy where needed; the default allows all fields. Scope storage reads and writes to the caller, filter before list indexing and avoid disclosing hidden rows. An object key establishes identity only.
4. **Make each write atomic.** Keep durable business identifiers for irreversible work. A deadline, disconnect or `5xx` can leave an unknown outcome. Reconcile before submitting under a new key. Memory records expire, can be evicted and disappear on restart.
5. **Protect diagnostics.** Non-internal error messages and all resolver-supplied `details` can reach the client. A log hook receives caller identity. Include stderr, panic hooks and exported logs in the application's secret and retention policy.

The [threat model](THREAT_MODEL.md) maps these responsibilities to controls, evidence and verification requirements. The [protocol](protocol.md) defines the exact request limits and error behavior.
