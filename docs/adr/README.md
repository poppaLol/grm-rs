# Architecture Decision Records

This directory records product and architecture decisions that should survive
individual PRs, chats, and implementation phases.

Records use a lightweight ADR format:

- status
- context
- decision
- consequences
- open questions

Current records:

- [ADR 0001: Separate Graph Data From Schema Memory](0001-graph-data-and-schema-memory.md)
- [ADR 0002: Keep Monorepo While Designing Split-Ready Service Boundaries](0002-monorepo-with-split-ready-service-boundaries.md)
- [ADR 0003: Transparent Backend Acceleration From Profiled Workloads](0003-transparent-backend-acceleration.md)
- [ADR 0004: Frame GRM As A Structured Operational Memory Layer](0004-structured-operational-memory-layer.md)
- [ADR 0005: Use Graph Workspaces And Durable Envelopes](0005-graph-workspace-and-durable-envelope.md)
- [ADR 0006: Use Explicit mTLS Certificate Mapping As The First Application Authentication Provider](0006-mtls-certificate-mapping-authentication-provider.md)
- [ADR 0007: Authorize Exact Server-Derived Workspace Permissions](0007-server-derived-workspace-permissions.md)
- [ADR 0008: Require Bounded Redacted Audit At Security And Effect Boundaries](0008-bounded-authoritative-security-audit.md)
- [ADR 0009: Use A GRM-Native Service-Owned Audit Log Store](0009-grm-native-audit-log-store.md)
- [ADR 0010: Use A GRM-Shaped Local Graph Store For The Flight-Deck](0010-flight-deck-local-graph-store.md)
- [ADR 0011: Use Passwordless Secured-Local Bootstrap With Editable Access Templates](0011-passwordless-secured-local-bootstrap.md)
- [ADR 0012: Use Visual Projection Schema While Keeping The Flight-Deck Web-First](0012-visual-projection-schema-and-flight-deck-client-boundary.md)
- [ADR 0013: Establish SOML Primitive Value Types](0013-establish-soml-primitive-value-types.md)
- [ADR 0014: Attribute Project Memory To End-User Principals And Their Agents](0014-attribute-project-memory-to-end-user-principals.md) (proposed)
- [ADR 0015: Version Workspaces And Apply Breaking Changes Through Recorded Migrations](0015-version-workspaces-and-record-migrations.md) (proposed)
- [ADR 0016: Let Clients Subscribe To Workspace Changes, Then Record Them In A Service-Owned Change Log](0016-record-committed-writes-and-let-clients-subscribe.md) (proposed)
- [ADR 0017: Add Row Results And Aggregation To The Typed Query, Then Accept A Cypher/GQL Read Subset As Text](0017-add-row-results-aggregation-and-a-cypher-gql-read-subset.md) (proposed)
