# GRM Security Design

Status: Proposed

Date: 2026-06-15

## Purpose

This document translates the [GRM Threat Model](threat-model.md) into a target
security architecture for embedded, local-service, and future hosted GRM
deployments.

It defines component responsibilities, enforcement order, security context,
policy boundaries, evidence, encryption, and staged implementation. It is a
design target, not a claim that all controls described here are implemented.

## Design Goals

GRM security should:

- preserve the confidentiality, integrity, and availability of operational
  memory;
- authenticate principals without trusting client-supplied actor labels;
- authorize typed operations against server-resolved workspace resources;
- apply request limits before expensive runtime or backend work;
- produce bounded, redacted evidence for allowed, denied, and failed requests;
- encrypt network traffic and durable workspace material where required;
- preserve runtime validation, transaction, delete, and durability invariants
  after authorization;
- give clients evidence that can detect rollback, omission, or equivocation by
  a compromised service; and
- keep every security claim tied to a deployment profile and tested public
  surface.

## Non-Goals

The initial design does not promise:

- protection from malicious code in the same embedded process;
- multi-writer, clustered, or Byzantine-consensus durability;
- complete confidentiality from a service process that must read plaintext;
- proof that original source data is truthful;
- production tenant isolation before identity, policy, and negative isolation
  tests exist;
- arbitrary end-to-end encrypted graph processing;
- a general policy language in the first implementation slice; or
- remote attestation, transparency witnesses, or Merkle execution proofs in the
  first security-core release.

## Architecture

```mermaid
flowchart TB
    Client["CLI / Python / MCP / Rust / SDK"]

    subgraph Transport["Transport boundary"]
        direction TB
        TLS["TLS / optional mTLS"]
        Peer["Transport peer evidence"]
        TLS --> Peer
    end

    subgraph Service["GRM service security boundary"]
        direction TB

        subgraph Establish["Establish trusted context"]
            direction TB
            Normalize["Request normalization"]
            Authenticate["Principal authentication"]
            Resolve["Workspace and resource resolution"]
            Normalize --> Authenticate --> Resolve
        end

        subgraph Enforce["Enforce security policy"]
            direction TB
            Authorize["Authorization policy"]
            Limit["Limits and admission control"]
            AuditStart["Audit attempt"]
            Authorize --> Limit --> AuditStart
        end

        subgraph Execute["Execute and record outcome"]
            direction TB
            Runtime["Typed runtime execution"]
            Commit["Durability commit"]
            Evidence["Audit outcome and signed receipt"]
            Runtime --> Commit --> Evidence
        end

        Resolve --> Authorize
        AuditStart --> Runtime
    end

    subgraph Storage["Protected storage"]
        direction TB
        StorageEntry["Persist protected state and evidence"]
        PolicyStore["Policy and identity metadata"]
        DurableStore["Encrypted workspace envelope<br/>WAL / checkpoints"]
        AuditStore["Bounded audit sink"]
        KeyStore["Key provider / wrapped data keys"]

        StorageEntry --> PolicyStore
        StorageEntry --> DurableStore
        StorageEntry --> AuditStore
        StorageEntry --> KeyStore
        KeyStore --> DurableStore
    end

    Client -->|request| TLS
    Peer --> Normalize
    Evidence --> StorageEntry
    Evidence -. verified response .-> Client
```

The canonical secured service path remains the workspace-scoped typed
`ExecuteWorkspace` path. Direct RPC aliases and future gateways must enter the
same pipeline and must not create alternate authorization or audit behavior.

## Deployment Profiles

### Embedded Local

The application process is the security principal and trust boundary.

- Authentication and service authorization are not provided within the
  process.
- Runtime validation and durability safety remain active.
- Filesystem permissions and optional workspace encryption protect offline
  state.
- Code running with the same process or key access can read and modify memory.

This profile is appropriate for local tools and trusted applications, not
tenant isolation.

### Local Development Service

The service binds to loopback by default and may use an explicitly selected
insecure transport.

- Insecure operation must be visible in startup logs and service status.
- Anonymous-local compatibility may be allowed only by explicit configuration.
- Anonymous-local requests must not be described as authenticated.
- Workspace access remains constrained by server-managed handles and roots.

This profile must not be exposed beyond a trusted host.

### Secured Service

The secured profile requires:

- TLS with server identity and hostname validation;
- an application authentication mechanism;
- default-deny authorization policy;
- request and response limits;
- bounded security audit;
- protected key and credential loading;
- encryption at rest for configured workspace artifacts and backups; and
- negative tests for unauthenticated, unauthorized, cross-workspace, malformed,
  and over-limit requests.

mTLS may establish a transport peer and may contribute to application
authentication through an explicit certificate mapping. Possessing a trusted
client certificate does not otherwise imply workspace permission.

### Future Hosted Service

The hosted profile additionally requires:

- explicit tenant and workspace ownership;
- tenant-isolated policy, keys, audit, quotas, and lifecycle;
- production certificate, token, secret, and key rotation;
- administrative separation of duties;
- incident response and vulnerability handling;
- externally testable availability and recovery objectives; and
- evidence supporting every hosted durability and isolation claim.

## Security Context

Every accepted service request should be represented internally by a trusted
security context constructed by the service:

```text
SecurityContext
  request_id
  authenticated_principal
  authentication_method
  transport_peer
  asserted_actor
  delegated_actor
  workspace
  operation
  resource
  policy_version
  authorization_decision
  limits
  trace_context
```

The context should not be accepted as a client-authored protobuf object.
Client metadata may supply credentials, request IDs, actor assertions, or trace
context, but the service validates and converts those inputs into trusted
internal values.

An asserted actor remains informational until policy explicitly binds it to an
authenticated principal or valid delegation. Audit must preserve the
difference between principal, actor assertion, and transport peer.

## Enforcement Pipeline

The service processes every request in this order:

1. **Transport validation**: establish the encrypted channel and collect
   transport-peer evidence.
2. **Decode and normalize**: reject malformed protobufs, ambiguous operation
   variants, invalid identifiers, and unsupported operations.
3. **Authenticate**: resolve credentials to an immutable principal and
   authentication method.
4. **Resolve scope**: resolve workspace handles, workspace identity, operation
   family, target models, and protected resources on the server.
5. **Authorize**: evaluate principal, actor/delegation, action, resource,
   workspace, and policy version.
6. **Admit and limit**: apply message size, traversal, batch, result, profile,
   concurrency, deadline, rate, and storage-pressure limits.
7. **Record attempt**: emit a bounded audit event before execution for
   security-relevant allowed attempts and all denied requests.
8. **Execute**: call the typed runtime path. Runtime schema, transaction,
   delete, and durability checks still apply.
9. **Commit**: establish the durable outcome for mutations before reporting a
   durable success.
10. **Record outcome**: distinguish denial, validation failure, runtime failure,
    committed success, and response-delivery failure.
11. **Return evidence**: bind the response to the request and, where supported,
    include a durable receipt or state commitment.

Authentication, policy errors, unknown operations, and missing security
configuration fail closed in the secured and hosted profiles.

## Authentication

The first implementation should define one canonical principal type independent
of credential format:

```text
Principal
  issuer
  subject
  authentication_method
  attributes
```

The canonical principal identifier is `(issuer, subject)`. Here `issuer` is
the GRM identity namespace or authority within which `subject` is unique; it is
not automatically an X.509 certificate issuer, OIDC issuer URL, or JWT `iss`
claim. An authentication-provider contract may explicitly map a normalized
credential issuer into the canonical issuer field. Credential provenance and
authentication method remain separately labelled evidence so authorization
does not accidentally conflate credential identity with application identity.

Candidate authentication mechanisms are:

- mTLS certificate identity mapped through configured trust and mapping policy;
- signed bearer tokens with validated issuer, audience, expiry, and signature;
  and
- an explicit anonymous-local principal restricted to the local development
  profile.

[ADR 0006](../adr/0006-mtls-certificate-mapping-authentication-provider.md)
accepts explicit SHA-256 leaf-certificate fingerprint mapping as the first
application authentication provider for controlled service-principal
deployments. The fingerprint identifies validated credential evidence, not the
principal itself. The provider maps that evidence to the provider-independent
canonical principal and returns no permissions.

This first-provider decision does not make fingerprints GRM's permanent or
universal identity mechanism. Future providers may establish workload,
service, or user principals from mechanisms such as SPIFFE-compatible
identities, OIDC/OAuth authentication, or other accepted credentials. Any
cross-provider account linking, delegation, or user-principal pass-through
requires a separate accepted contract.

The mTLS mapping provider re-evaluates the active mapping on every RPC,
including RPCs on an established TLS channel and operations using an existing
workspace handle. Mapping removal therefore applies to requests beginning
after atomic activation; an in-flight request retains its captured mapping
version. This request-scoped rule does not replace bounded TLS connection
lifetime or equivalent revalidation for certificate expiry, trust-root change,
or certificate revocation.

Authentication providers should return either a validated principal or a
failure. They must not return permissions. Credential parsing, certificate
mapping, and token validation belong at the service boundary.

Credentials and private keys must never be written to normal logs, audit
details, error bodies, or tracing attributes.

## Authorization Model

Authorization evaluates:

```text
Decision = policy(principal, actor, action, resource, workspace, context)
```

The initial action taxonomy should distinguish:

- workspace create, open, execute, and close;
- schema inspect and define;
- node create, read, update, and delete;
- edge create, read, update, and delete;
- batch apply;
- traversal and query;
- explain and profile;
- checkpoint, backup, restore, and other durability administration; and
- identity, policy, key, and audit administration.

Resources should include workspace, model, edge/link model, operation family,
and administrative resource. IDs and property values should not become policy
dimensions until there is a concrete requirement and bounded evaluation model.

Workspace creation is authorized against a service resource before allocation;
there is no stable workspace identity yet. A requested workspace name or ID and
the current `new-workspace` placeholder are untrusted request inputs, not
authorization scope. Workspace open instead uses a stable opaque workspace or
snapshot reference as workspace policy scope, with existence checked only
after authorization. Execute and close derive stable workspace scope from the
managed handle and reauthenticate and reauthorize on every RPC.

The first policy engine may be a small deterministic role/permission table. It
must still support:

- default deny;
- explicit policy version;
- deterministic decision reason;
- batch authorization over every contained operation;
- stricter administrative actions;
- no permission supplied by adapters or clients; and
- fail-closed behavior on policy load or evaluation failure.

[ADR 0007](../adr/0007-server-derived-workspace-permissions.md) accepts an
exact deterministic permission table over canonical authenticated principals
and server-derived workspace, action, and resource scope. Canonical principals
may represent workloads, services, or users; authentication method, transport
identity, and asserted actor metadata do not implicitly grant permission.
Deployment-local roles may bundle explicit permissions, but role names are not
canonical GRM security semantics.

Authorization decisions are evaluated against the authenticated principal
presented to the authorization system. Future delegated or end-user
pass-through models require explicit contracts describing how user and service
identities are represented, audited, and authorized. A service principal must
not silently substitute for an authenticated end user.

The initial table deliberately excludes graph instance IDs, property values,
ownership and tenant attributes, and arbitrary data-level predicates. This is
an initial implementation boundary, not a permanent prohibition. Future
ownership, tenancy, relationship-based, attribute-based, or finer-grained
authorization requires a separate accepted contract and bounded public proof.

## Workspace Isolation

Workspace identity is resolved by the service from an opaque reference or
managed handle. The client must never choose a server filesystem path.

The secured design binds:

- handles to a workspace identity;
- workspace access to the authenticated principal and policy;
- open handles to a service lifecycle and eventual lease/expiry policy; and
- encryption keys, audit records, limits, and future state commitments to the
  same stable workspace identity.

Cross-workspace denial tests are release-blocking for any multi-user or hosted
claim.

## Limits And Availability

Limits are policy evaluated before runtime execution where possible. The
secured profile should define finite defaults for:

- serialized request and response bytes;
- batch operation count;
- traversal depth and step count;
- result rows and page size;
- profile execution time and detail;
- request deadline;
- concurrent requests per principal and workspace;
- active workspace handles;
- audit queue and retention;
- WAL, checkpoint, and temporary storage pressure; and
- authentication failures and request rate.

Limit failures use stable error codes without exposing backend topology,
filesystem paths, credentials, graph values, or policy internals.

Cancellation should propagate into runtime and backend work where supported,
but cancellation must not turn a committed mutation into an ambiguous reported
failure without durable outcome evidence.

## Audit Design

Audit is a security record, not a debug log.

An audit event should contain:

- event and request identifiers;
- timestamp and service identity;
- authenticated principal and authentication method;
- separately labelled asserted or delegated actor;
- workspace identity;
- operation and protected resource classification;
- policy version, decision, and bounded reason code;
- request limit classification;
- runtime and durability outcome;
- response-delivery outcome when known; and
- previous and resulting state commitments when supported.

Audit should exclude graph property values, credentials, private paths, raw
tokens, private keys, and unbounded request bodies by default.

The audit sink contract must define backpressure, retention, failure behavior,
ordering expectations, redaction, and access policy. A process-local unbounded
vector is not an acceptable secured-profile audit sink.

[ADR 0008](../adr/0008-bounded-authoritative-security-audit.md) accepts a
versioned, principal-centric audit event and bounded authoritative sink
contract. The event meaning is independent of authentication provider and
storage architecture. Transport peer, canonical authenticated principal,
asserted actor, delegated actor, authorization decision, runtime outcome,
durable outcome, and observable delivery state remain separately labelled.
The reviewer and operator-facing concept guide is
[GRM Security Audit Concepts](security-audit.md).

Audit strictness is deployment-scoped:

- `anonymous-local` permits best-effort audit or ordinary logging and makes no
  security-audit completeness claim;
- `secured-profile` requires bounded mandatory authoritative audit and rejects
  effects when required pre-effect records cannot be accepted; and
- `high-assurance/regulated` is future architectural direction that may require
  an external authoritative sink and stronger controls, not an implemented
  profile or current compliance claim.

For the secured profile, authoritative audit backpressure and failure can make
the service unavailable. After a committed mutation, audit failure must not
falsify the commit outcome; the service reports the established outcome,
degrades audit health, and blocks subsequent secured effects until recovery.
The first implementation may use a bounded local authoritative sink without
preventing later forwarding or external authoritative storage.

## Encryption In Transit

Secured clients must:

- validate a configured trust root;
- validate the expected server name;
- reject expired or otherwise invalid certificates;
- avoid plaintext credential transmission; and
- support certificate and trust-root replacement without code changes.

Servers should use TLS by default when binding beyond loopback. mTLS is
recommended for controlled service-to-service deployments.

TLS protects the connection. It does not establish application authorization or
prove honest server execution.

## Encryption At Rest

The encryptable workspace set includes:

- workspace envelope or snapshots;
- WAL records and checkpoints;
- schema and catalog metadata;
- audit files when they contain protected metadata;
- backups and exports intended to retain confidentiality; and
- stored external-backend credentials.

The preferred design is envelope encryption:

1. Generate a random data-encryption key for a workspace or artifact class.
2. Encrypt data with an authenticated-encryption algorithm.
3. Wrap the data key with a key-encryption key held by an operating-system
   keystore, KMS, HSM, or explicitly configured local key provider.
4. Store algorithm, version, nonce, key identifier, and wrapped-key metadata
   with the ciphertext.
5. Authenticate stable workspace identity and format version as associated
   data.

Key material should be separated from encrypted workspace files and backups.
The design must specify creation, rotation, revocation, backup, recovery, and
destruction. Rotation should support rewrapping data keys without rewriting all
workspace data where practical.

Host disk encryption remains useful defense against lost media, but it is not
equivalent to GRM-managed artifact encryption. Neither protects plaintext from
a compromised process that can invoke the required key.

## Client-Verifiable Service Evidence

TLS authenticates the endpoint, not the correctness of its answers. GRM should
add verifiable evidence in stages.

### Stage 1: Request-Bound Durable Receipts

A mutation receipt should bind:

- protocol and receipt version;
- service and workspace identity;
- canonical request digest and request ID;
- authenticated principal or privacy-preserving principal reference;
- policy version and decision;
- previous and resulting workspace commitment;
- durable operation outcome and commit sequence;
- timestamp or logical time; and
- signing key identifier and signature.

The client verifies the signature, request digest, workspace, outcome, and
continuity with its last trusted commitment.

### Stage 2: Hash-Linked Workspace History

Each committed delta or checkpoint should commit to the previous state:

```text
commitment[n] = H(version || workspace || sequence ||
                  previous_commitment || delta_digest || metadata_digest)
```

Clients retaining a trusted commitment can then detect unexpected rollback,
history replacement, reordering, or a fork presented to the same client.

### Stage 3: Merkle And Read Proofs

A future workspace representation may provide Merkle roots and inclusion or
absence proofs for selected reads. This requires a deliberate authenticated
data structure and should not be bolted onto the current persistence format
without performance and semantics work.

### Stage 4: Independent Detection

Transparency logs, independent witnesses, replicas, or client gossip may detect
a service presenting different validly signed histories to different clients.
Remote attestation may additionally identify measured service software and
environment.

Signatures prove who signed a statement, not that its source data was true.
Hash continuity proves consistency from a trusted checkpoint, not honest
original input. Independent truth requires witnesses, trusted sources, quorum,
or external audit.

## Key And Trust Management

GRM should treat these as distinct key classes:

- TLS server and client private keys;
- token issuer verification keys;
- artifact key-encryption keys;
- workspace data-encryption keys;
- receipt-signing keys; and
- future attestation keys.

Keys must have explicit purpose, identifier, owner, storage provider, rotation
policy, revocation behavior, and audit treatment. A TLS key should not also sign
workspace receipts.

Configuration should refer to keys through paths or provider identifiers rather
than embedding secrets in command-line arguments. Startup should reject partial
or contradictory secured-profile configuration.

## Error And Observability Design

Public errors should use stable categories such as unauthenticated,
permission-denied, invalid-request, limit-exceeded, unavailable, conflict, and
internal. They should not reveal whether an inaccessible workspace, principal,
or protected model exists unless policy explicitly permits that distinction.

Metrics and traces should use bounded operation, status, and policy-reason
labels. Graph values, raw identifiers, credentials, workspace paths, and
high-cardinality actor data should remain in protected audit storage when
needed, not normal telemetry.

## Supply-Chain Controls

Security-sensitive releases should retain:

- pinned and reviewed CI actions;
- minimal Trusted Publishing permissions;
- source, wheel, crate, and container provenance where supported;
- artifact-content checks;
- dependency vulnerability review;
- generated protobuf reproducibility; and
- a documented route for vulnerability reporting and revocation.

Artifact signing and verification should remain distinct from runtime receipt
signing.

## Current Implementation Status

| Control | Status |
| --- | --- |
| Typed workspace-scoped protobuf execution | Implemented |
| Server-managed workspace references and handles | Implemented |
| Server-local paths excluded from public workspace contracts | Implemented |
| Server-authenticated TLS | Implemented and tested |
| Optional mTLS client-certificate requirement | Implemented and tested |
| Trusted application-principal abstraction | Implemented; no production credential provider |
| Authorization and policy versioning | Exact versioned workspace permission table, default-deny enforcement, and public negative authorization tests implemented; operator-triggered reload of mappings and permissions from the config file implemented and publicly tested; durable policy storage and administration APIs not implemented |
| Request limits and admission policy | Batch operation count enforced in secured profile; broader limits not implemented |
| Bounded security audit sink | First local bounded authoritative audit slice implemented and publicly tested; external audit, tamper evidence, recovery persistence, hosted/public MCP identity, receipts, state commitments, and attestation not implemented |
| GRM-managed encryption at rest | Not implemented |
| Signed durable receipts and state commitments | Not implemented |
| Rollback, fork, and equivocation detection | Not implemented |
| Hosted tenant isolation | Not implemented |

The current minimum enforcement proof constructs transport-peer evidence,
authenticated principal, asserted actor, server-resolved workspace, action,
resource, policy version, and authorization decision as internal Rust types.
The public protobuf does not accept an effective security context. Workspace
create, open, execute, and close RPCs normalize typed requests, authenticate,
resolve scope, and authorize before lifecycle or runtime effects.
`ExecuteWorkspace` also applies the current batch limit before invoking the
existing runtime path.

Batch authorization and audit classification retain `batch.apply` plus each
distinct action/resource combination, including workspace, resource kind, and
model. Repeated mutations of the same model do not produce repeated permission
checks or audit entries; these entries describe required permissions rather
than mutation counts. The separate secured batch operation limit defaults to
128 and can be changed with `ServiceSecurityConfig::with_max_batch_operations`.
A select is bounded by the paths it may match, 100,000 in every profile,
changed with `ServiceSecurityConfig::with_max_select_paths` or the service
binary's `GRM_SERVICE_MAX_SELECT_PATHS`; a select over it is answered
`ResourceExhausted` and audited as a runtime failure with the reason
`LimitExceeded`.
Audit classification bounds still reject excessive distinct permissions with
`InvalidArgument`; audit events that exceed the sink's byte budget return
`ResourceExhausted` with a size-limit message. Oversized authorization or
admission records prevent runtime execution.
Actual audit sink outages continue to return `Unavailable`.

The explicit `anonymous-local` profile preserves local development behavior.
Service constructors require a `ServiceSecurityConfig`; there is no permissive
default or zero-argument constructor. Local adapters and tests must visibly
select `ServiceSecurityConfig::anonymous_local()`.
The `secured` profile rejects missing application principals, defaults to deny,
fails closed on policy evaluation errors, and does not treat actor metadata or
an mTLS client certificate as application authorization. Public gRPC tests
prove lifecycle denial before workspace effects, denial before mutation,
contained-operation batch classification, query wrapper plus underlying
data-access classification, per-step traversal edge and destination-model
classification for query and direct find requests, and continued runtime
validation after authorization.

The secured profile now includes an exact deterministic permission table over
canonical principal issuer and subject, service or stable workspace scope,
action, resource selector, and explicit policy version. Authentication method,
transport identity, asserted actor metadata, requested workspace IDs, synthetic
workspace placeholders, and adapter labels do not grant authority. Workspace
create is service-scoped before allocation; workspace open authorizes the
stable requested workspace or snapshot reference before existence checks;
execute and close resolve scope from managed handles and reauthorize on every
request. Save, load, export, and import are distinct stronger
workspace-artifact actions. The implementation also has an explicitly named
deployment-local all-workspaces scope for small controlled deployments and test
fixtures; it is not a hosted isolation, tenancy, or ownership contract. Durable
policy storage, administrative policy RPCs, delegation, tenant ownership, audit
receipts, encryption at rest, attestation, and hosted-security claims remain
unimplemented.

The secured profile also records bounded redacted audit events for the
service-authored security pipeline. Public gRPC tests cover allowed, denied,
unauthenticated, policy-error, malformed, over-limit, runtime-failure,
redaction, retention, backpressure, classification-overflow, asserted actor
separation, MCP adapter principal attribution, lifecycle durability evidence,
and post-effect audit degradation behavior. This is the first local bounded
authoritative audit slice only; external audit forwarding, tamper-evident
storage, audit recovery persistence, hosted/public MCP identity, signed
receipts, state commitments, attestation, and high-assurance audit remain future
work.

A secured service loaded from a config file can apply certificate-mapping and
permission-table changes without a restart. `ServiceSecurityConfig::policy_reloader`
returns an operator handle, and `grm-local-workspace-server` invokes it on
SIGHUP. A reload reads and validates the whole file before anything changes; an
unreadable, malformed, or invalid file is rejected and the active policy keeps
serving. Mappings and permissions form one policy generation: each request takes
a single snapshot and uses it for authentication, authorization, and the policy
version it records, so no request mixes mappings from one generation with
permissions from another. Every attempt is recorded at audit stage
`PolicyReload`; in the secured profile a new generation is activated only after
its audit record is accepted. Because mappings and permissions are re-evaluated
on every RPC, a removal takes effect on the next request, including over
established TLS channels and open workspace handles. This is a local operator
control over a protected file, not a remote administration API.

Secured mode rejects traversal steps that omit `edge_model`. The runtime may
infer an edge model in local workflows, but secured authorization does not
accept an unresolved broad edge resource. Explicit anonymous-local mode retains
the existing runtime behavior.

For handle-backed execute and close operations, secured policy evaluation
precedes public unknown-handle errors for every handle of the current service run.
A denied caller receives the same permission-denied response for existing and
missing handles; an allowed caller may receive not-found after authorization.

A handle from another run, usually from before a restart, is answered with
not-found after authentication and before authorization, so clients such as
`grm-mcp` can reopen the workspace. The service recognises it from the run ID in
the handle and does not consult the handles in use. Reopening is authorized as
usual. The audit record is an admission error with reason `ScopeRejected`, not a
denial.

## Implementation Sequence

### Phase 1: Security Context And Denial Semantics

- Define trusted internal principal, actor assertion, resource, action,
  decision, and request-context types.
- Add a canonical service interceptor/pipeline around workspace execution.
- Preserve current local mode through an explicit anonymous-local profile.
- Define stable unauthenticated, denied, policy-error, and over-limit outcomes.
- Add public-boundary negative tests before adding broad policy features.

### Phase 2: Minimal Authentication And Authorization

- Implement the accepted explicit mTLS leaf-certificate fingerprint mapping
  provider for the controlled local service.
- Implement the accepted exact, deterministic, default-deny workspace
  permission table over canonical principals and server-derived scope.
- Authorize all contained operations in batches.
- Implement the accepted versioned audit event and bounded local authoritative
  sink contract with deployment-scoped failure behavior.

### Phase 3: Limits And Durable Audit

- Add finite request, traversal, batch, result, profile, concurrency, and handle
  limits.
- Extend the accepted audit contract with any required external authoritative
  sink, forwarding, monitoring, and stronger recovery behavior.
- Test cross-workspace access, policy failure, replay, and resource exhaustion
  through gRPC.

### Phase 4: Encryption At Rest

- Define the encrypted workspace-envelope format and key-provider interface.
- Implement authenticated encryption for workspace artifacts, WAL/checkpoints,
  and backups selected by deployment policy.
- Prove wrong-key, altered-ciphertext, rotation, reopen, backup, and recovery
  behavior.

### Phase 5: Client-Verifiable Commitments

- Canonicalize mutation request digests.
- Add hash-linked durable state commitments.
- Sign request-bound mutation receipts with a dedicated service key.
- Add client checkpoint storage and rollback/fork warnings.
- Evaluate witnesses, transparency, Merkle proofs, and remote attestation only
  after the first receipt model is implemented and measured.

## Required Tests

Security behavior should be proven at the boundary that owns it:

- TLS and mTLS trust behavior through shared gRPC service tests;
- authentication, authorization, workspace isolation, limits, and audit through
  public service integration tests;
- runtime schema, transaction, delete, and durability invariants through
  runtime tests;
- encryption format, tamper detection, key rotation, and recovery through
  storage/durability tests;
- receipt signature, request binding, continuity, rollback, and fork detection
  through service/client integration tests; and
- adapter tests only for credential/configuration mapping and user-visible
  errors specific to that adapter.

Every new allow-path test should be accompanied by relevant missing-credential,
wrong-principal, wrong-workspace, malformed-input, and policy-failure tests.

## Open Decisions

Before Phase 2 implementation, decide:

1. What exact principal and actor/delegation types cross internal boundaries?
2. Which finite limits are mandatory for the secured local service?

Before Phase 4, decide:

1. Which artifacts are encrypted by default?
2. Which key provider is supported for local development and deployment?
3. Who may unwrap workspace keys, and what host compromise is in scope?
4. How are backup recovery and key loss handled?

Before Phase 5, decide:

1. What canonical encoding is hashed for requests and durable deltas?
2. What constitutes the workspace state commitment?
3. Where does each client retain its trusted checkpoint?
4. What client behavior follows rollback, fork, or signature failure?

## Review Triggers

Review this design whenever GRM changes:

- authentication credentials or principal mapping;
- authorization actions, resources, policy, or tenancy;
- workspace-handle ownership or lifecycle;
- public service operations, aliases, gateways, or streaming;
- audit, telemetry, or error disclosure;
- request limits or execution cancellation;
- workspace, WAL, checkpoint, backup, or restore formats;
- encryption or key providers;
- durable receipts, commitments, proofs, witnesses, or attestation;
- external backend trust assumptions; or
- hosted-security or zero-trust product claims.
