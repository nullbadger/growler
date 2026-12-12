# Threat model: Growler

| Field | Value |
|---|---|
| Mode / depth | Bootstrap / standard, scoped to a library and its reference service |
| Provenance | Repository code, protocol, tests and 2026-12-11–12 engineering reviews. Deployment details are unverified. |
| Target / ref | 0.2.0 candidate, wire v1, working tree based on `b18a436`. That commit alone is the older version. |
| Cloud / tenancy | No cloud deployment defined. One process, multiple callers; no built-in tenant model. |
| Status | Draft for maintainer and embedder review; no risk acceptances implied |
| Authors / reviewers | Repository documentation consolidation; review by maintainers and deploying teams pending |
| Date / model | 2026-12-12 · revision 1 · no previous formal model |
| Method | STRIDE by interaction and component, privacy and abuse review · saas-threat-model@2 |

## 0. Executive summary

Growler constrains which resolvers a request can schedule. The application still decides who owns a row, how a write commits and whether an existing stream remains authorized. The most consequential failures in the supported deployment are **wrong caller or stale credentials (T-001), unauthorized data access (T-002), duplicate side effects (T-003), and exhaustion of shared capacity (T-004)**. Each is rated High under the assumptions below. A real cross-tenant breach would warrant Critical treatment.

Before deployment, establish the identity and storage policies, choose the durability required for writes, and measure capacity. Before publication, verify the release and private reporting paths. A passing library suite cannot establish those facts for an application.

## 1. System description

### 1.1 Purpose and business context

A Rust application serves a field graph to its own browser or Node client. Typical journeys are loading a partial view, looking up an object, submitting a write with retry protection and keeping a small selection live. Maintainers publish the macro and runtime crates together.

### 1.2 In scope and out of scope

In scope: distributed JS client, HTTP listener and router, authentication, wire checking, execution, default memory stores, logging, demo exposure, dependencies, CI and publishing. The deployment edge, identity provider, application storage, background services and log export are interfaces with duties below. No production topology, specific provider, regulatory regime, SLO, billing service, admin plane or support impersonation flow is evidenced here.

### 1.3 Actors and trust levels

| Actor | Authority and limits |
|---|---|
| A1 · Unauthenticated peer or foreign site | Can reach an exposed listener. Body, origin and other client claims are untrusted. Local processes may reach loopback. |
| A2 · Authenticated caller or integration | May send arbitrary selections, keys and arguments. Authentication conveys no row ownership. Includes a malicious user or holder of a copied credential. |
| A3 · Browser code or Node process | Holds credentials and projections. A shared client, plug-in or compromised script may act with its user's authority. |
| A4 · Embedder, operator or insider | Controls policy, storage access, listener, diagnostics and retention. Includes accidental misconfiguration and misuse of that access. |
| A5 · Maintainer, build automation or compromised dependency | Can affect generated code, package contents and downstream users. Publication credentials belong with the release operator. |

### 1.4 Assets

| Asset | Confidentiality / integrity / availability | Authorized access |
|---|---|---|
| Credentials and caller binding | High / High / High | Client and authenticator; caller identity reaches application code |
| Selected records, parent keys and effect history | High / High / High | Application-authorized principals and scoped resolvers only |
| Selection plans, budgets, live topics and leases | Medium / High / High | Engine, application and notifier within one service |
| Logs and schema metadata | Medium / High / Medium | Operators; introspection is available to admitted callers |
| Sources, generated dispatch and packages | Low / High / High | Reviewed writers and release operator; consumers read artifacts |

### 1.5 Data classification

| Class | Where it flows | Retention and protection |
|---|---|---|
| Public | Released packages, documentation | Public once published; releases are immutable |
| Internal | Schema, topics, capacity counters, build metadata | Process or CI lifetime; do not put secrets in names |
| Confidential by default | Selections, row identifiers, outputs, errors, caller ids, replay records | Request/stream lifetime, except logs and memory store. Store TTL defaults to 24h, refreshed by claims. Expired records are swept on subsequent claims, not securely erased at a wall-clock deadline. |
| Restricted | Authorization headers, cookies, publishing credentials, sensitive application data | No built-in TLS or encrypted memory store. Keep out of pages, error details and logs. The embedder owns storage and transport protection. |

Regions, exported logs, subprocessors, backups, retention obligations and deletion procedures are **unverified** for any embedding service. Identifiers and error paths can link activity to people even without payloads.

### 1.6 Entry and exit points

`POST /growler` includes unary, live and schema reads. `GET /ready` is a separate readiness signal. `with_routes` and the optional playground add application-owned HTTP surfaces. An embedder may call `Engine::execute` or `App::live` directly; these paths rely on supplied identity and skip HTTP authentication. Outbound paths include response bodies, resolver I/O, topic notifications, log and panic hooks, and package publication.

### 1.7 Trust boundaries

| Boundary | Crossing and failure behavior |
|---|---|
| B-HTTP · peer/browser → listener | Plain HTTP in the demo. An external edge must protect the transport and strip untrusted forwarded identity. Authentication precedes application body processing. |
| B-ID · credentials → caller | `Authenticate` accepts, rejects or returns anonymous. Anonymous execution is opt-in. Cookie-origin enforcement depends on the authenticator. |
| B-PLAN · untrusted data → checked call | Decode, validate and price. Envelope failure prevents execution; refused nodes do not schedule children. |
| B-DATA · caller → application resources | Field authorization precedes resolution or rendering. Rows, tenant separation, storage credentials and dependency failures are application policy. |
| B-SHARED · per-call → shared process state | Caller/token claims, per-caller leases and topic subscriptions. Keys can expire; lost notifications or wrong topics affect freshness. |
| B-OUT · service → client or operator | Validate output; mask internal slot messages. Custom hooks, details, demo pages and exported diagnostics require separate controls. |
| B-BUILD · contributors → CI → registry → users | Reviewed source, dependency and release identities. CI tests do not establish who published an artifact. Keep demo data and credentials separate from production. |

### 1.8 Architecture overview

The [architecture](architecture.md) describes module ownership and type invariants. The diagrams below show crossings. Brackets denote processes, parentheses stores, and vertical bars trust boundaries.

### 1.9 Data flow diagrams

```text
L0  client |B-HTTP| → [one Growler process] |B-DATA| ↔ application/storage
    client |B-OUT|  ← [responses and snapshots] → |B-OUT| operators
    maintainer → CI |B-BUILD| → registry → embedding binary

L1  headers |B-ID| → [Authenticate] → caller ──────────────────┐
    body |B-PLAN| → [decode + check] → immutable plan ───────┤
                                                            ▼
                  (retry store) ↔ |B-SHARED| ↔ [engine + field policy]
                                                    │      ↕ |B-DATA| resolver
    client ← |B-OUT| [encode] ← [bind + weigh] ←────┘
                        ↑              │
                [live mailbox] ← [snapshot] ↔ |B-SHARED| (topic bus)

L2  admission: header credential |B-ID| → reject / caller / allowed anonymous
               → only admitted requests reach decode and introspection
    read:      member + caller + parent → allow? → held field or |B-DATA| lookup
               → tenant/row predicate → authorized window → bound value
    write:     caller + token + hash |B-SHARED| → claim → authorize member
               → mark running → |B-DATA| transaction → settle or keep unknown
    live:      admitted identity → lease → checked read → watch → wait
               → fresh budget + same identity → reauthorize fields → snapshot
```

### 1.10 Interaction tuples

STRIDE: **S** spoofing, **T** tampering, **R** repudiation, **I** disclosure, **D** denial of service, **E** elevation. Each row names the principal concerns for the crossing and its stateful endpoints.

| ID | Source → payload → destination | Boundary | STRIDE → threats |
|---|---|---|---|
| F1 | A1/A3 → headers, cookie, origin → authenticator | B-HTTP, B-ID | S/E/I → T-001 |
| F2 | A2 → compressed selection → decoder, checker, plan | B-PLAN | T/D/E → T-002, T-004 |
| F3 | Engine → caller, parent, field, arguments → held data, batch or store | B-DATA | E/I/T → T-002 |
| F4 | A2 → key + selection → memory record ↔ application effect | B-SHARED, B-DATA | S/T/R/D → T-003, T-004 |
| F5 | Notifier → opaque topic → snapshot, lease and mailbox | B-SHARED, B-OUT | I/D/E → T-001, T-004 |
| F6 | Application → values, errors, telemetry → client and operator | B-OUT | I/R/T → T-005 |
| F7 | A3 → pending reads and credentials → shared POST and projections | B-HTTP, B-OUT | T/I → T-006 |
| F8 | A5 → source, dependencies, credentials → packages | B-BUILD | S/T/R/E → T-007 |

### 1.11 Tenancy and isolation

There is no trusted tenant field in the wire protocol. A caller id partitions retry records and live quotas. It is not a tenant predicate. If an application hosts multiple tenants, use a collision-free identity namespace, check every lookup and batch row against verified membership, and cover caches, watches, offboarding and backups in the deployment model. Cross-tenant access is disallowed by default as a deployment requirement; the library cannot enforce it on application data.

### 1.12 Identity and access model

`Bearer` and `CookieOrigin` are examples. Caller ids are bounded and reserve `anonymous`. Introspection shares admission policy. `AllowAll` is the default member policy. Live calls retain the admitted identity. The application owns issuance, rotation, expiry, revocation, sessions and enforcement at data access. See [ADR 003](decisions/003-policy.md).

### 1.13 Dependencies and shared responsibility

Maintainers own the Rust, macro, browser-client and release paths. Tokio, axum, compression libraries and linked registration code run in-process. Dependency failure can affect availability or code integrity. GitHub and crates.io handle source, automation and distribution under their respective account controls. The embedder owns edge, identity provider, storage, tenant policies, operator access and external services. No cloud provider or third-party runtime data recipient is assumed.

### 1.14 Security-relevant properties

Both published crates forbid unsafe code in their own sources. This does not sandbox dependencies or application code. A checked plan carries its schema; only typed member shapes can schedule work. `Mode` excludes live idempotency keys. `ObjectKey` validates the shape of identity; it grants no access. A consumed `Claim` prevents double settlement through the same handle. See [ADR 002](decisions/002-plans.md) and [ADR 004](decisions/004-replay.md).

### 1.15 Assumptions

| ID | State | Assumption and consequence if false |
|---|---|---|
| AS1 | Verified in code | The default listener is loopback-only. `router` and a proxy can change exposure. |
| AS2 | Unverified deployment | One writer process owns a key for its retry lifetime. Restarts or parallel processes can repeat effects. |
| AS3 | Unverified deployment | The application supplies stable identities, enforces row ownership and stops revoked sessions. A field check alone cannot do so. |
| AS4 | Unverified deployment | Writes are atomic, `Err` leaves no effect, and critical effects have durable uniqueness. Otherwise retries can duplicate business work. |
| AS5 | Unverified deployment | The edge bounds unary load and body read time. Application scans are charged accurately. Otherwise static price understates resource consumption. |
| AS6 | Unverified release | Publication authority, public repository visibility, a private contact and CI for the release commit have been checked. See [release gates](verification.md#release-gates). |

### 1.16 Compliance and contractual drivers

None specified for this library. An embedder processing personal or regulated data must establish jurisdiction, retention, incident handling, deletion/export and operator access requirements before using the deployment ratings below.

### 1.17 Existing controls inventory

| ID | Type | Coverage and evidence |
|---|---|---|
| C-001 | Prevent | Early authentication, anonymous gate, origin checks, sample token comparisons. `server/auth.rs`, `tests/server.rs`. |
| C-002 | Prevent | Checked plans, field authorization, typed binding and output limits. `tests/guarantees.rs`, `tests/support/auto.rs`. |
| C-003 | Prevent / contain | Atomic in-memory claims, markers on drop, caller shares and bounded eviction. `exec/idempotency/memory.rs`, `exec/walk/writes.rs`. |
| C-004 | Limit | Request and inflation limits, static cost, budgets, leases and slow-reader cutoff. [Protocol limits](protocol.md#11-limits), `server/body.rs`, `server/live/`. |
| C-005 | Prevent / detect | Masked internal slot message, no-store and nosniff headers, quoted log fields, paths and codes. `server/log.rs`, `exec/error.rs`. |
| C-006 | Prevent | Per-read projection, write-origin key and incompatible-selection refusal. `js/call.test.mjs`, `js/call-tower.mjs`. |
| C-007 | Detect / respond | Locked workspace, read-only CI permissions, advisory and package checks, release commit comparison and yank procedure. Configuration exists; release execution is unverified. |

## 2. Threat analysis

### 2.1 Adversaries and objectives

An outsider wants a valid caller context or service disruption. An admitted caller may seek another user's data, repeated work or a duplicate transaction. A script, operator or dependency can misuse authority already granted. Ordinary retries and mistakes can traverse the same paths.

### 2.2 Method and rating

Rate residual exposure after C-001–007 for the stated single-process use. No production frequency data is assumed. Impact reflects the worst credible loss; likelihood reflects required access and remaining controls.

| Impact / likelihood | High | Medium | Low |
|---|---|---|---|
| High | Critical | High | Medium |
| Medium | High | Medium | Low |
| Low | Medium | Low | Low |

Escalate confirmed cross-tenant access, unauthenticated admin access or widespread signing-secret exposure to Critical. A protected deployment and an Internet-facing service require different likelihood estimates.

### 2.3 Threat catalog

| ID | Actor, precondition and path | Impact and reach | Likelihood after controls | Risk |
|---|---|---|---|---|
| T-001 | A1/A3 uses a disclosed demo credential, an improperly trusted forwarded identity, or an already open stream after access expires (F1/F5). | High: impersonation, private data or writes under one principal | Medium: C-001 checks admission; demo exposure and revocation depend on AS3. | High |
| T-002 | A2 selects a nested object or list whose resolver omits the ownership predicate, even though the parent was permitted (F2/F3). | High: unauthorized reads or modifications across accounts | Medium: C-002 covers members, not storage policy. | High |
| T-003 | A2 or a retrying integration resubmits after an uncertain commit when the original hold is absent or a new key is used (F4). | High: duplicate irreversible work or an incorrect business result | Medium: C-003 cannot span independent processes, expiry or a crash. | High |
| T-004 | A1/A2 consumes process capacity through concurrent requests, costly application scans or hot subscriptions (F2/F4/F5). | High: latency, resource cost and loss of service for other callers | Medium: C-004 bounds individual work, not aggregate unary traffic or downstream spend. | High |
| T-005 | A4 or application code discloses data through error details, panic output or log exports, or cannot attribute failed work (F6). | Medium: private identifiers, diagnostic gaps, one service | Medium: C-005 limits default logs; custom sinks and error details are application-controlled. | Medium |
| T-006 | A3 reuses a pending client across sessions or merges incompatible views under one credential (F7). | High: another view's data or an action under the wrong session | Low: C-006 isolates projections but cannot assign credentials per queued read. | Medium |
| T-007 | A5 changes a dependency, generated dispatcher, release input or uploaded package outside reviewed provenance (F8). | High: downstream binaries inherit code or behavior | Low under controlled publication: C-007 reduces drift; actual authority is unverified. | Medium |

### 2.4 Priority paths

- **T-001:** a demo page is exposed beyond its trusted audience → a visitor obtains the page's authority → the service admits a live read → an expired credential alone does not terminate the stream.
- **T-002:** a permitted parent exposes a nested lookup → the resolver relies on the supplied id alone → a foreign record reaches binding. Correctly typed output does not establish ownership.
- **T-003:** the application commits → settlement or the response is lost → memory state disappears or the client creates another submission → storage accepts the same business operation again.
- **T-004:** several individually valid calls reach a shared resource → each triggers expensive storage work or repeat snapshots → total queue time and cost exceed the service budget.

### 2.5 Abuse cases

| ID | Goal and flow | Failure condition |
|---|---|---|
| AB-001 | Infer hidden records from list positions (F3) | Visibility is applied after indexing or denied rows leave holes (T-002). |
| AB-002 | Repeat an operation under a fresh submission (F4) | The business constraint exists only in the transport store (T-003). |
| AB-003 | Consume shared capacity with individually legal reads (F2/F5) | Other callers lose service despite per-call caps (T-004). |

### 2.6 Coverage matrix

| Area | Status | Coverage or reason |
|---|---|---|
| Tenancy, identity, authorization | Conditional | T-001/002/006. No hosted tenancy, federation or support console in the package. |
| Capacity, network, resilience | In scope | T-003/004. External edge, queries, recovery and downstream quotas need deployment evidence. |
| Secrets, privacy, people | In scope | T-001/005/007. Log linking, access, disclosure and retention considered; actual sink unknown. |
| Supply chain | In scope | T-007. Local release credentials, CI and dependency integrity. |
| Cloud control plane and runtime orchestration | N/A to package | No cloud account, cluster, IaC or workload identity defined. Reassess in the host deployment. |
| AI/tool execution and billing | N/A to package | No agent, model, marketplace or billing integration. A write is application-defined. |

### 2.7 Evidence

The [verification register](verification.md) retains the prior defect IDs and their regression evidence. Historical bypasses and replay collisions show why the paths matter; fixing a defect does not retire the underlying threat.

## 3. Mitigations and decisions

### 3.1 Mitigation catalog

These are deployment or maintenance requirements, not claims about an installed service. Effort is relative: S is a configuration or test change, M spans a component, L crosses a transaction or deployment boundary.

| Control | Action | Owner / effort / state |
|---|---|---|
| M-001 | Protect transport, remove demo credentials, verify caller binding and enforce stream expiry or revocation. | Embedder / M / verify |
| M-002 | Bind storage predicates to authenticated context, authorize every batch row and filter before windows. | Application team / M / verify |
| M-003 | Enforce durable business uniqueness and reconcile ambiguous results before resubmission. | Application team / L / verify |
| M-004 | Limit body-read time, concurrency, unary rates and downstream work; monitor capacity per caller. | Operator / M / verify |
| M-005 | Allowlist diagnostic fields, restrict sinks and specify safe internal reason categories. | Operator and maintainer / M / proposed |
| M-006 | Scope client queues to one identity and retain merged-versus-isolated tests. | Client owner / S / tests present, integration unverified |
| M-007 | Verify release authority, CI, package contents, commit identity and a reachable reporting channel. | Maintainer / S / pending |

### 3.2 Threat to mitigation map

T-001 → M-001, M-006; T-002 → M-002; T-003 → M-003; T-004 → M-004; T-005 → M-005; T-006 → M-006, M-001; T-007 → M-007. Identity binding and storage policy protect multiple entry paths.

### 3.3 Risk dispositions

| Threats | Primary disposition | Accountable role | Decision point |
|---|---|---|---|
| T-001, T-002 | Mitigate, open | Embedder | Before admitting real callers |
| T-003 | Mitigate, open | Application owner | Before irreversible writes |
| T-004 | Mitigate, open | Operator | Before shared or external exposure |
| T-005, T-006 | Mitigate, partially implemented | Operator and client owner respectively | Before exporting logs or sharing client infrastructure |
| T-007 | Mitigate, open | Maintainer | Before package upload |

### 3.4 Accepted risks

None formally accepted. The maintainer's ownership of release tasks B1/B2 is not a waiver.

### 3.5 Transferred risks

None formally transferred. The application duties above follow from where the service has authority.

### 3.6 Security requirements

- **REQ-001 · M-001:** Protected routes MUST reject absent or invalid identity, including schema reads. A live service MUST enforce its documented revocation window.
- **REQ-002 · M-002:** Foreign records MUST remain inaccessible in direct, nested, whole-value, batched, replayed and live views. Visibility MUST precede positional indexing.
- **REQ-003 · M-003:** An irreversible operation MUST have a durable uniqueness or reconciliation rule independent of memory retention. Returning `Err` MUST leave no committed effect.
- **REQ-004 · M-004:** The deployment MUST bound aggregate traffic and storage work, measure saturation and preserve capacity for other callers.
- **REQ-005 · M-005:** Logs, errors, panic output and pages MUST exclude credentials and unauthorized data.
- **REQ-006 · M-006:** A pending client queue MUST belong to one principal. Each read MUST get only its projection.
- **REQ-007 · M-007:** Both crate versions MUST come from the reviewed commit and expose current security guidance.

### 3.7 Deferred work

Review structured internal diagnostics before broadening log access. Revisit memory eviction indexing when contention is measured, and distributed storage and bus semantics before adding a second process. See [open decisions](verification.md#open-decisions).

## 4. Detection and verification

### 4.1 Security test cases

| Requirement / threat | Repository evidence | Required deployment evidence |
|---|---|---|
| 001 / T-001 | `anonymous_is_refused_before_the_body_and_before_introspection`, cookie-origin tests | Verify direct and proxied identity, logout and already-open streams against the expiry policy. |
| 002 / T-002 | Whole-struct policy, variant paths, denied batch members | Use two isolated test principals; compare hidden vs missing rows and authorized windows, including on replay. |
| 003 / T-003 | Mid-write socket disconnect, panic, short batch, stale claims and reordered aliases | Verify storage uniqueness through restart and reconciliation after a lost acknowledgment. |
| 004 / T-004 | Empty-window cost, inflated body limits, response bounds, mailbox and quota tests | Establish expected concurrency, slow-reader policy and downstream work budgets in a controlled test deployment. |
| 005 / T-005 | Log quoting, path capture, internal slot masking | Inspect synthetic error details, hook output, panic handling and retention with non-secret test markers. |
| 006 / T-006 | Randomized projections and the real tower HTTP comparison | Verify identities cannot share pending reads across a session change. |
| 007 / T-007 | CI configuration and release scripts | Inspect the exact release commit, both artifacts and reporting access. |

### 4.2 Logging, audit and alerting

The [default log](protocol.md#12-logging) exposes request id, duration, status and error paths. It does not establish a durable audit trail. Suggested operator signals: auth refusals and stream ages (T-001), ownership-denial anomalies (T-002), settlement failures and duplicate business identifiers (T-003), queue time, storage scans and live-cap refusals (T-004). Storage, session and queue metrics require application instrumentation. Alert thresholds, response owners and detection times are unverified.

### 4.3 Manual review

Review policy checks alongside new resolvers, identity propagation across caches, and transaction boundaries alongside writes. Review demo routes and log sinks before exposure. Recheck release permissions and package contents after CI changes.

### 4.4 Release gates

Library release requires the [maintainer gates](verification.md#release-gates). Service deployment additionally requires evidence for REQ-001–004 wherever applicable. Missing identity, isolation, durable-effect or load controls require remediation or a documented owner decision before that use.

## 5. Residual risk and roadmap

### 5.1 Residual risk

Memory is volatile, cancellation is cooperative, and the application controls data access. The default runtime cannot promise exactly-once side effects, session revocation, storage isolation or an aggregate latency bound.

### 5.2 Sequence

Verify identity and row policy first, then write integrity and resource limits. Check diagnostics and publication evidence before relying on them operationally.

### 5.3 Open questions

Who terminates TLS and strips identity headers? What ends a revoked stream? What makes duplicate business submissions harmless? Where are logs exported and when are they deleted? Who receives private reports? Owners must answer for their deployment.

### 5.4 Review triggers

Refresh on changes to entry points, identity, storage, topics, tenancy, dependencies, logging, release authority, or after a credible incident. Reassess before expanding beyond one process.

## 6. Quality gates

| Gate | Result |
|---|---|
| Scope, actors, assets, data flows, boundaries, DFDs and STRIDE | Covered for the repository; external deployment topology unverified |
| Tenancy, availability, operational access, privacy, supply chain and applicability review | Covered; no provider or application assurance inferred |
| Existing controls, evidence, dispositions, requirements and owners | Mapped. Role assignments proposed; no formal risk sign-off |
| Regression and package evidence | Local evidence in [verification](verification.md); release CI and contact confirmation pending |
| Deployment readiness | **Open** — AS2–AS5 require evidence from the embedding application |

## 7. Changelog

| Date | Revision | Change | Author |
|---|---|---|---|
| 2026-12-12 | 1 | Consolidated security, architecture and release reviews. Added T-001–007; no prior model IDs retired. | Repository documentation review |
