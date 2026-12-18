# SOML Project Memory Profile 0.2.0 (Draft)

Status: Draft, proposed with
[ADR 0014](../adr/0014-attribute-project-memory-to-end-user-principals.md)  
Profile ID: `soml.profile.software-project-memory`  
Profile version: `0.2.0-draft`  
Supersedes on acceptance: [0.1.0](project-memory-schema.md)  
Applicability: Any software product or project, solo or team

## Why 0.2

Profile 0.1.0 assumes one person working with their agents. It has no way to say
who proposed, decided, owns, changed, or verified anything. When several people
and their agents write to one workspace, answering those questions means
searching logs on several machines, and some answers are not in any log.

0.2.0 adds a **Collaboration** domain. It is purely additive: every 0.1.0
model, relationship, and field is unchanged, and every 0.1.0 workspace is a
valid 0.2.0 workspace with no collaboration records.

## What this profile does not carry

The profile does not add `createdBy`, `updatedBy`, or timestamp fields to its
models. Under ADR 0014 every committed write gets an `Attribution` record,
written by the service: the authenticated principal and commit time it
observed, plus the actor, on-behalf-of, session, and intent the client
declared. Each node and edge points to the records that created it and last
changed it. Fields that writers fill in on each model would duplicate those
records with weaker evidence, and would be skipped whenever a writer forgot.

The collaboration domain records the things a service cannot know:

- who is **accountable** for a decision, an item, or a slice, as opposed to who
  typed it;
- which human an agent works for, as editorial memory alongside the
  service's delegation record;
- what one working session was for and what it produced in the repository;
- who verified acceptance, and how.

| Question | Where the answer comes from |
|---|---|
| Who last changed this node, and when? | Its `updatedAttribution` record (`principal`, `recordedAt`) |
| Was that a person or an agent, and which session? | The same record (`actorKind`, `actorName`, `sessionId`), joined to `WorkSession.sessionId` |
| Who has changed it, ever? | `AttributedChange` records for its ID |
| Can that be checked? | Attestations on the record, once they exist; until then its `assurance` is `asserted` |
| Who decided this? Who proposed it? | `DECISION_MADE_BY`, `DECISION_PROPOSED_BY` |
| Who is working on this slice? | `SLICE_ASSIGNED_TO` |
| Which commits and PRs implemented it? | `CHANGE_IMPLEMENTS_SLICE`, `SESSION_PRODUCED_CHANGE` |
| Who verified it was done? | `CRITERIA_VERIFIED_BY` |
| Who maintains the project's status? | `CONTEXT_STEWARDED_BY` |

## Collaboration domain

```mermaid
flowchart LR
  PC[ProductContext] -->|HAS_CONTRIBUTOR| H["Contributor<br/>kind = human"]
  PC -->|CONTEXT_STEWARDED_BY| H
  A["Contributor<br/>kind = agent"] -->|ACTS_FOR| H
  WS[WorkSession] -->|SESSION_RUN_BY| A
  WS -->|SESSION_SERVES_SLICE| SL[WorkSlice]
  WS -->|SESSION_PRODUCED_CHANGE| CC[CodeChange]
  CC -->|CHANGE_IMPLEMENTS_SLICE| SL
  CC -->|CHANGE_UPDATES_DOC| DOC[Doc]
  CC -->|CHANGE_REVIEWED_BY| H
  SL -->|SLICE_ASSIGNED_TO| H
  D[Decision] -->|DECISION_PROPOSED_BY| A
  D -->|DECISION_MADE_BY| H
  AC[AcceptanceCriteria] -->|CRITERIA_VERIFIED_BY| CI["Contributor<br/>kind = service"]
```

### Contributor

A person, an agent working for a person, or a non-human service that takes
part in the project.

- `name`: stable display name and lookup key, for example `Alice` or
  `Alice · Claude Code`.
- `kind`: `human`, `agent`, or `service`.
- `summary`: role in the project.
- `principalSubject`: the canonical principal that appears as `principal` on
  this contributor's attribution records, so the two can be joined. For a
  human, their own principal. For an agent under a per-agent principal (the
  transitional form in ADR 0014), that principal. For an agent acting through
  a delegation, leave it empty: its records carry the human's principal and
  are identified by `actorName` and `sessionId`.
- `agentKind`: for agents, the product or tool, for example `claude-code`.
- `status`: for example `active` or `former`.

Conventions:

- One `Contributor` per human, reached from each `ProductContext` they work on
  through `HAS_CONTRIBUTOR`.
- One agent `Contributor` per agent kind per human, with exactly one
  `ACTS_FOR` to that human. It describes a standing working relationship, not
  a single session. Two people using the same tool are two agent
  contributors.
- A `service` contributor, such as a CI verifier, has no `ACTS_FOR`.
- A `Contributor` grants nothing. Permissions come only from the service's
  permission table.

### WorkSession

One working session by a human or an agent, recorded when it changes project
memory or the repository.

- `title`, `summary`: what the session set out to do and what it did.
- `sessionId`: the session ID the client sends in its attribution envelope.
  This joins the session to the `Attribution` record of everything it wrote.
- `startedAt`, `endedAt`: `datetime`.
- `outcome`: for example `merged`, `abandoned`, or `handed-off`.
- `status`: `open` or `closed`.

### CodeChange

A change in a repository connected to project memory.

- `kind`: `commit`, `pull-request`, or `branch`.
- `ref`: stable reference and lookup key: commit SHA, `owner/repo#123`, or a
  branch name.
- `title`, `repository`, `url`, `status` (for example `open`, `merged`,
  `closed`).

## Accountability rules

These are recommended defaults. A workspace adopts them by recording a `Policy`
under its `ProductContext`.

1. An agent may create a `Decision` or `SecurityDecision` with status
   `proposed` and link `DECISION_PROPOSED_BY` to itself.
2. A decision with status `accepted` has a `DECISION_MADE_BY` link to a
   `human` contributor. An agent that records a human's decision links the
   human with `DECISION_MADE_BY`, and links itself only as proposer if it
   proposed the decision.
3. A change to a root `ProductContext` status or summary is made or approved by
   a contributor reached through `CONTEXT_STEWARDED_BY`.
4. A `WorkSlice` with status `in-progress` has a `SLICE_ASSIGNED_TO` link, so
   two people do not pick up the same slice without knowing it.
5. Acceptance criteria are marked met only with a `CRITERIA_VERIFIED_BY` link
   whose `evidence` names the check, test run, or review that showed it.

## Team workflow additions

The 0.1.0 workflow still applies. In a team workspace, also:

1. **Orient.** After reading the root context, check `SLICE_ASSIGNED_TO` on the
   slices you intend to touch.
2. **Start a session.** Create a `WorkSession` whose `sessionId` matches what
   your client sends, linked to its runner with `SESSION_RUN_BY` and to the slice
   with `SESSION_SERVES_SLICE`. Claim an unassigned slice with
   `SLICE_ASSIGNED_TO`.
3. **Record work.** Link commits and pull requests as `CodeChange` nodes with
   `SESSION_PRODUCED_CHANGE` and `CHANGE_IMPLEMENTS_SLICE`. Record decisions
   following the accountability rules.
4. **Close the session.** Set `endedAt`, `outcome`, and `status`, and release or
   hand over the slice assignment.

## Executable SOML schema (additions only)

Apply after the 0.1.0 definitions. Types use the current command spelling,
including the SOML `datetime` primitive from ADR 0013. As in 0.1.0, every
field states `:required` or `:optional`.

```text
model.define CodeChange codeChangeId kind:string:required ref:string:required title:string:required repository:string:optional url:string:optional status:string:optional
model.define Contributor contributorId name:string:required kind:string:required summary:string:required principalSubject:string:optional agentKind:string:optional status:string:optional
model.define WorkSession workSessionId title:string:required summary:string:required sessionId:string:optional startedAt:datetime:optional endedAt:datetime:optional outcome:string:optional status:string:optional

link.define ACTS_FOR Contributor Contributor actsForId reason:string:optional
link.define CHANGE_AUTHORED_BY CodeChange Contributor changeAuthoredById reason:string:optional
link.define CHANGE_IMPLEMENTS_SLICE CodeChange WorkSlice changeImplementsSliceId reason:string:optional
link.define CHANGE_REVIEWED_BY CodeChange Contributor changeReviewedById reason:string:optional verdict:string:optional at:datetime:optional
link.define CHANGE_UPDATES_DOC CodeChange Doc changeUpdatesDocId reason:string:optional
link.define CONTEXT_STEWARDED_BY ProductContext Contributor contextStewardedById reason:string:optional
link.define CRITERIA_VERIFIED_BY AcceptanceCriteria Contributor criteriaVerifiedById reason:string:optional evidence:string:optional at:datetime:optional
link.define DECISION_MADE_BY Decision Contributor decisionMadeById reason:string:optional at:datetime:optional
link.define DECISION_PROPOSED_BY Decision Contributor decisionProposedById reason:string:optional at:datetime:optional
link.define HAS_CONTRIBUTOR ProductContext Contributor hasContributorId reason:string:optional
link.define ITEM_OWNED_BY RoadmapItem Contributor itemOwnedById reason:string:optional
link.define QUESTION_RAISED_BY OpenQuestion Contributor questionRaisedById reason:string:optional
link.define SECURITY_DECISION_MADE_BY SecurityDecision Contributor securityDecisionMadeById reason:string:optional at:datetime:optional
link.define SECURITY_DECISION_PROPOSED_BY SecurityDecision Contributor securityDecisionProposedById reason:string:optional at:datetime:optional
link.define SESSION_PRODUCED_CHANGE WorkSession CodeChange sessionProducedChangeId reason:string:optional
link.define SESSION_RUN_BY WorkSession Contributor sessionRunById reason:string:optional
link.define SESSION_SERVES_SLICE WorkSession WorkSlice sessionServesSliceId reason:string:optional
link.define SLICE_ASSIGNED_TO WorkSlice Contributor sliceAssignedToId reason:string:optional
```

Counts after applying: 27 node models (24 + 3) and 67 relationship models
(49 + 18).

Stable lookup fields for the new models: `name` for `Contributor`, `ref` for
`CodeChange`, and `title` for `WorkSession` (or `sessionId` when joining to
attribution records).

## Domain guide (updated)

| Domain | Primary models | What it remembers |
|---|---|---|
| Context | `ProductContext`, `ProductDirection`, `Doc` | Scope, intent, orientation, and evidence |
| Delivery | `RoadmapItem`, `WorkSlice`, `AcceptanceCriteria`, `EffortEstimate` | Sequenced outcomes and readiness |
| Governance | `Policy`, `Constraint`, `Decision`, `OpenQuestion`, `Risk` | Rules, boundaries, choices, uncertainty |
| Engineering | `ImplementationArea`, `TestSurface`, `LocalCheck` | Ownership and executable verification |
| Architecture | `ArchitectureBoundary`, `ArchitectureComponent` | System shape, dependencies, and leverage |
| Security | `TrustBoundary`, `Threat`, `SecurityRequirement`, `SecurityControl`, `IdentityKind`, `SecurityDecision`, `SecurityOpenQuestion` | Threat-to-control reasoning and accepted security direction |
| **Collaboration** | `Contributor`, `WorkSession`, `CodeChange` | Who is accountable, who acts for whom, and what each session produced |

## Portability and evolution

0.1.0 left authentication, authorization, and multi-writer coordination to the
runtime. 0.2.0 still does not standardise authentication or authorization, but
it now states what it expects of the runtime for attribution: a runtime that
supports this profile in a multi-person workspace should provide attribution
records as described in ADR 0014. Without them, the collaboration domain still
works as editorial memory, but "who changed this?"
can only be answered from records that writers chose to make.

`IdentityKind` (security domain) and `Contributor` (collaboration domain) stay
separate. `IdentityKind` describes a class of identity used in security
reasoning, such as "Delegated Actor". `Contributor` describes a particular
person or agent taking part in the project.

Before acceptance:

- update `project-memory-schema.json` with the additions and
  `profileVersion: 0.2.0`;
- resolve ADR 0014 open questions 1 and 2 (where attribution records live and
  how entity references to them are returned), because the team workflow's
  join between records and `WorkSession.sessionId` depends on them;
- try the domain on the GRM project memory and record what did not fit.

Open profile questions:

1. Should `WorkSession` records be created automatically by clients (for
   example `grm-mcp` at first write) rather than by hand?
2. Is `ITEM_OWNED_BY` on roadmap items worth keeping, or does slice assignment
   carry enough?
3. Should reviews from automated reviewers be `CHANGE_REVIEWED_BY` links to a
   `service` contributor, or a separate model with its own findings?
