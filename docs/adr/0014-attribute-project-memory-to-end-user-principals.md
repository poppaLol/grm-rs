# ADR 0014: Attribute Project Memory To End-User Principals And Their Agents

Status: Proposed

Date: 2026-12-18

## Context

The SOML Project Memory profile (`soml.profile.software-project-memory`
0.1.0) was developed while one person, working with coding agents, managed GRM
and RAPTOR. In that setting "who changed this?" always had the same answer, so
neither the profile nor the service records it. When several people, and an
agent for each of them, write to the same workspace, the gaps show quickly.

### What the profile cannot say

- There is no model for a person, agent, or service that contributes to the
  project, and no relationship that names who proposed, decided, owns, or
  verified anything.
- Nodes and edges carry no creation or modification time. The only date fields
  are the optional `date` on `Decision` and `SecurityDecision`, and they are
  supplied by whoever writes the node.
- Relationship `reason` fields say why a link exists, not who asserted it.
- The profile places multi-writer coordination out of scope.

### What the service cannot say

- `SecurityAuditEvent` records the authenticated principal, any asserted actor,
  the workspace, and each operation's action and model. It does not record
  which nodes or edges a request created, changed, or deleted. The audit log
  can show that a principal wrote to `WorkSlice` in a workspace at a given time,
  but not that it set WorkSlice 538 to `done`. Even a complete log search
  cannot answer that question.
- The service accepts an asserted actor through `x-grm-actor-id`, and the
  internal security context has a `DelegatedActor` type. No client sends the
  header (only service tests do), and delegation is not implemented: the
  `Delegated Actor` identity kind is recorded as `future` in project memory.
- Policy `grm-memory-secured-v2` gives Codex its own certificate and principal
  (`agent/codex`), so the audit log already tells Claude Code and Codex apart.
  In a single-owner deployment that also identifies the human behind them. In a
  team it does not: two people's Codex sessions sharing one `agent/codex`
  principal could not be told apart, and nothing would bind either session to
  the person it worked for.

### Principles already accepted

GRM has already committed to end-user identity at the service boundary. This
ADR does not introduce that principle. It applies the principle to attribution
and supplies the parts that were deferred.

- ADR 0007: "A service principal must not silently substitute for an
  authenticated end user, and a client-supplied actor assertion must not
  substitute for either." The same ADR defers delegated and end-user
  pass-through models to "explicit contracts".
- The threat model requires authorization to use an authenticated principal,
  asserted actors to be labelled untrusted, and delegation to be "explicit,
  bounded, and auditable". It lists "How are asserted actors and delegated
  actors represented without enabling impersonation?" as open.
- Security decision "Remote readers present their own certificate directly to
  the service" (2026-11-22) chose per-person certificates and rejected a shared
  adapter acting for several users because that needs a delegation contract.
- Security open question "Should a CA-issued identity provider … follow
  fingerprint mapping for user principals?" (open) proposes OIDC login at
  certificate issuance and mTLS at use. That is the closest existing design to
  OAuth-style delegation. It covers how a human obtains a credential, not how
  an agent acts for that human.
- ADRs 0006 and 0011 explicitly exclude OAuth, delegation, and user-principal
  pass-through from their own scope.

So the documentation already contains the rule that nobody reaches workspace
data through a general-purpose login: identity at the service is the end user's.
It does not yet say how an agent carries that identity, how a write is tied back
to it, or how the project memory records accountability.

## Decision

Attribution is built in phases. The first phase captures who did what, when,
and through which agent, in a typed record on every committed write, and
accepts what the client says. Later phases do not replace that record. They
attach attestations to it, each adding evidence about a part of the record
that was previously only asserted.

| Question | Answered by | Trust |
| --- | --- | --- |
| Which principal sent this write, and when did the service commit it? | Attribution record, service-observed fields (section 2) | Authoritative: taken from the authenticated security context and the service clock |
| Which agent or session acted, for whom, and why? | Attribution record, client-asserted fields (section 2) | Asserted in phase 1, accepted as given and labelled so |
| Can anyone check that later? | Attestations over the record (section 3) | Signed: each attestation proves what its signer vouched for, no more |
| Who is accountable for this claim, decision, or piece of work? | Profile collaboration domain (section 4) | Editorial project memory, like every other profile field |

### 1. Every write belongs to an end user or to a named service

Every mutation in a secured deployment is attributed to an authenticated
principal that is either one human or one non-human service acting on its own
account (for example, a CI verifier). No adapter, gateway, MCP server, or
automation may write under a principal that stands for "the API", for a team,
or for several people. This generalises the rejected shared-adapter option to
all writers, not only remote readers.

A per-agent principal such as `agent/codex` is acceptable only while one human
owns the deployment, so that the principal identifies that person as well as
the agent. Before a second human principal is granted write access to a
workspace, each agent principal must identify the human it works for, either
through a delegation (section 3) or, until delegation exists, through
per-human agent principals (for example `alice/agent/codex`) that are never
shared between people.

### 2. Phase 1: every committed write carries an attribution record

Each mutating request carries an attribution envelope from the client. The
service combines it with what the service itself observed and stores the result
as one `Attribution` record per committed request. The record's shape is a SOML
model, so it is typed, discoverable through the schema, and queryable like any
other memory:

```text
model.define Attribution attributionId requestId:string:required workspace:string:required principal:string:required recordedAt:datetime:required assurance:string:required actorKind:string:required actorName:string:required onBehalfOf:string:optional sessionId:string:optional client:string:optional harness:string:optional clientAt:datetime:optional intent:string:optional workRef:string:optional
model.define AttributedChange attributedChangeId entityKind:string:required model:string:required entityId:int:required change:string:required
link.define ATTRIBUTION_HAS_CHANGE Attribution AttributedChange attributionHasChangeId
```

Fields the **service** fills in, which clients cannot supply or override:

- `requestId`, `workspace`: from the request the service executed.
- `principal`: the canonical authenticated principal `(issuer, subject)`.
- `recordedAt`: the service clock when the write committed.
- `assurance`: how much of the record is backed by evidence. Always
  `asserted` in phase 1 (see section 3).
- one `AttributedChange` per node or edge created, updated, or deleted, with
  its model, stable ID, and the kind of change. Deletes are recorded here,
  because a deleted entity can carry nothing itself.

Fields the **client** fills in, which the service accepts as given in phase 1:

- `actorKind`: `human`, `agent`, or `service`.
- `actorName`: who acted, for example `claude-code` or a person's name.
- `onBehalfOf`: the human an agent says it works for.
- `sessionId`: the agent or user session, which joins the record to the
  profile's `WorkSession` (section 4) and to commits made in the same session.
- `client`, `harness`: for example `grm-mcp 0.9` and `claude-code`.
- `clientAt`: when the client says the action happened. `recordedAt` stays the
  authoritative time.
- `intent`: a short reason for the change.
- `workRef`: the work item it served, for example a `WorkSlice` title or an
  issue reference.

"Accepted as given" has limits:

- The service always records `principal` itself. An asserted actor never
  replaces it and never influences authorization, as ADR 0007 requires. A
  record whose `actorKind` says `human` while its principal is `agent/codex`
  is stored as received; the contradiction stays visible.
- Envelope fields are checked for shape and size only, and bounded like other
  request fields. Clients must not put secrets or property values in
  `intent`.
- In the secured profile the envelope becomes required for mutations once
  `grm-mcp`, `grm-cli`, and the Python bindings send it, behind a service
  setting so that older clients are not cut off without warning. This is what
  makes the phase-1 record trustworthy as a record: every committed write has
  one, written by the service, even though its asserted fields are not yet
  verified.
- The existing `x-grm-actor-id` header is superseded. While it is still sent,
  the service records it as `actorName`, with `actorKind` set to `unknown`.

Each node and edge also carries two service-owned references:
`createdAttribution` and `updatedAttribution`. They are reserved system
metadata, not schema fields; clients cannot set them, and reads return them
separately from user properties. "Who last changed this?" is then one read,
and "who has ever changed this?" is a lookup of `AttributedChange` by entity
ID, not a log search. Committed-mutation audit events carry the attribution ID,
so the security audit (ADR 0008) and the attribution record can be joined
without copying envelope content into the audit log.

Existing data gets a **legacy baseline** when attribution is introduced. A
single migration run ([ADR 0015](0015-version-workspaces-and-record-migrations.md)) writes one `Attribution` record with
`assurance` set to `legacy` and `actorKind` set to `unknown`, and links every
existing node and edge to it through an `AttributedChange` whose `change` is
`baseline`. Each existing entity's `createdAttribution` points to that record.
The record means "this existed when attribution began; who made it and when
is unknown". Its `principal` and `recordedAt` are those of the migration run,
which are true. It does not claim the owner or any agent created the data,
because the timeline before attribution cannot be reconstructed reliably:
session logs reach back only weeks, the audit log carries no entity IDs, and
backups give only a few points in time.

A later, optional job may add `reconstructed` records for selected entities,
such as decisions, where session logs, backups, or dates in the text support
it. Such records sit beside the baseline and never replace it. They state a
time window rather than a precise time, name their evidence, and can never be
upgraded by attestation, because no one can sign for the past.

### 3. Later phases: attestations over the same record

An attestation is a signed statement whose subject is an `Attribution` record,
or a canonical digest of it together with the request it describes. It adds
evidence without changing the record:

```text
model.define Attestation attestationId kind:string:required signer:string:required keyId:string:required algorithm:string:required statementDigest:string:required signature:bytes:required signedAt:datetime:required
link.define ATTESTS Attestation Attribution attestsId
```

This sketch fixes the relationship, not the final fields. Three kinds are
expected, each proving something different:

| Kind | Signed by | What it proves |
| --- | --- | --- |
| `service-receipt` | The service's receipt-signing key | The service received this attribution from this principal and committed it with this outcome, at this point in workspace history. This is the request-bound durable receipt of the security design's Stage 1, with the attribution digest added to what it binds |
| `actor` | The agent's delegated credential | The acting agent, holding a delegation from the named human, made this claim. Requires delegation (security open question 612) |
| `human-approval` | The human's presence-bound key | A person with that key approved this exact change. Requires the approval design in security open question 612 |
| `session-seal` | The human's presence-bound key | A person with that key closed this work session and approved, as one unit, every change recorded in it, in that order. See "Session seals" below |

`assurance` on the record summarises the strongest evidence attached:
`asserted`, then `service-attested`, `actor-attested`, and `human-approved`.
Both `human-approval` and `session-seal` raise a record to `human-approved`.
The attestation's kind says whether the person approved that change alone or a
whole session that contained it.
Two values sit outside that ladder and never move up it: `legacy` for the
baseline and `reconstructed` for evidence-based backfill (section 2).

As the security design says, a signature proves who signed a statement, not
that its source data was true. A service receipt over a phase-1 record proves
that the service was told who acted. It does not prove that the claim was
correct. Only the actor and human-approval attestations turn the asserted
fields into evidence.

The target delegation model resembles OAuth 2.0 Token Exchange (RFC 8693) with
an actor (`act`) claim. A human authenticates to obtain their own credential
(currently the open CA-issued identity question: OIDC at issuance, mTLS at
use). The human grants an agent session a short-lived delegation that names
the actor and a scope no wider than the human's own permissions. The service
authorizes against the intersection of the two and records the human as the
principal and the agent as the delegated actor. This ADR does not choose the
credential format: a certificate carrying a delegation extension, a signed
grant over the human's mTLS channel, or a short-lived per-session certificate.
That choice needs its own security ADR with public tests, because it changes
the trusted security context and the evidence ADR 0006 accepts.

#### Session seals: one human approval over a chain of changes

Asking a person to approve every change would stop an agent at every write.
Hooking approval into each harness's own prompt ("yes", "yes to all") would
need an integration for every harness. A session seal avoids both: the agent
works without interruption, and the person approves once, at the end of the
session, with one touch of a hardware key. The seal is bound to exactly what
was done, so it is a signed "yes to all" that no harness has to implement.

The mechanism comes from a prototype crate, `attestation`, which is outside
this repository and has 14 passing attack tests. A session is a chain of
turns:

- The chain starts from a hash of the session's context: a fresh random
  session ID and the work it is bound to, such as a workspace and `WorkSlice`,
  or a repository and commit. A record therefore cannot be replayed as
  evidence for another session or another piece of work.
- Each turn names its actor (human or agent), its action, a digest of its
  content, the hash of the previous turn, its position, and whether it is the
  last turn. All of that is signed by the actor's key, in one canonical,
  length-prefixed binary encoding that rejects trailing bytes.
- A record verifies only if its last turn is marked as last and signed by the
  human's key. Because each turn includes the hash of the one before it, that
  final signature covers the whole session.
- Cutting a record short leaves it without a final turn, so it fails as
  malformed instead of verifying as a shorter session. The same idea is used
  for TLS `close_notify` and for the last-block flag in streaming encryption;
  the prototype explains it with the stop codon in a gene. Turns cannot be
  edited, reordered, removed, added after the seal, or moved in from another
  session.
- The structure does not depend on the signature algorithm. The prototype
  supports Ed25519, ML-DSA-65 (FIPS 204), and a hybrid that requires both to
  verify. Each signature adds 64 bytes with Ed25519 and 3.4 KB with the
  hybrid. The GRM crate adds ECDSA P-384 (see "Choice of signature
  schemes").

In GRM, the service builds each session's chain from the attribution records
it commits, so the chain is a signed view of what reached the workspace, not a
separate account kept beside it:

| Prototype | GRM |
| --- | --- |
| Context (session ID, bound-to) | `WorkSession` session ID, and the `workRef` of its attribution records |
| Agent turn | One `Attribution` record. The turn's content digest is the canonical digest of the record and its request. The turn declares how it is attested (change 3 below): by nothing yet, by a service receipt, or by the agent's delegated credential once delegation exists (open question 9) |
| Human turn in the middle of a session | A human-authored `Attribution` record, signed by the human's key |
| Closing human turn | One `session-seal` `Attestation`. Its `statementDigest` is the hash of the closing turn, and it is linked by `ATTESTS` to every `Attribution` the session covers |

Before GRM can rely on seals, the prototype needs five changes. Probe tests
against it confirmed the problems behind changes 1, 2 and 5.

1. The record must name its keys. At present the verifier is given the human
   and agent keys separately, and nothing signed says which keys they are. A
   record signed entirely by the agent verifies if the agent's key is passed
   as the human's. The starting hash must include the human's principal and
   key fingerprint, the agent's principal (for example `alice/agent/codex`)
   and its key fingerprint once it has one, the service's receipt key, and the
   signature algorithm. A record then verifies only for the parties, keys and
   scheme it names, and cannot be presented under a weaker scheme.
2. Verification has three outcomes, not two. The single checker reports
   `sealed` when the chain is intact and closed by the human's key, `open` when
   the chain is intact but not yet closed, and `invalid` when anything has been
   altered, removed, reordered, or spliced in. GRM writes are committed as they
   happen, and an agent can crash or abandon a session; that must not look
   like tampering. The records of an open session keep their phase-1
   assurance. Only `invalid` is an alarm. As a consequence, removing the
   closing turn of a sealed session leaves an intact chain that reports as
   `open`: never as sealed, but not as tampered either. The `session-seal`
   attestation is therefore stored apart from the chain, and a verifier that
   holds it checks that the chain ends in the closing turn it names, so a
   removed seal fails.
3. Every agent turn declares, inside its signed body, how it is attested:
   `none`, `service-receipt`, or `delegated`, with the key fingerprint for the
   last two. The declaration is in the body, and the signature travels beside
   the body, because a signature cannot sit inside the bytes it signs; the turn
   hash covers both. The checker has no optional path. A turn that declares
   `none` must carry no signature, and a turn that declares either of the
   others must carry one that verifies under the named key. Stripping a
   delegated signature therefore leaves a turn that contradicts its own
   declaration, and rewriting the declaration changes the body bytes and
   breaks the chain at the next signed turn. Either way it reports as
   `invalid`, not as a turn from before delegation existed. A session whose
   starting hash names an agent key cannot contain `none` turns, so records
   made before delegation stay distinguishable from new records that have
   been downgraded. This avoids the JWT `alg: none` mistake, where a token
   could switch off its own check: here what is required comes from signed
   data, never from what happens to be present. Until a signed turn follows
   it, a `none` turn is protected only by the store that holds it; the next
   service receipt, human turn, or the seal fixes it in place.
4. Turns carry no time, and the prototype has no service party. In GRM, time
   and position in workspace history come from the service: each turn's
   attribution record keeps the service-observed `recordedAt`, and a
   `service-receipt` binds the turn hash into workspace history, which also
   orders sessions from different agents that interleave.
5. Errors must name the actual failure. Any unreadable turn is currently
   reported as an unknown actor.

The README's own limit also applies. A seal proves that the holder of the human
key approved the session as recorded. It does not prove that the person read
every change, and if the human key is compromised, every check passes. The key
must therefore be kept where no agent can reach it, on a hardware token that
needs a touch to sign. Sessions are sealed per unit of work: a multi-day piece
of work is several sessions, each sealed when it ends.

#### Solo use and machine keys

Seals do not need a team. In a single-person workspace the owner holds the
human key and their agents are the agents. Solo use is where seals matter
first. An agent running as the owner can use every connection method the
owner can (Risk 597), so the connection cannot tell the owner's writes from
the agent's; only a key that needs the owner's touch can. A single-person
workspace is therefore not exempt from seals, but it pays one touch per
session and may leave a session unsealed, which leaves it `open`, not broken.
Records sealed while working solo keep their evidence if others join later.
Human turns in the middle of a session would each need a touch, so solo work
is expected to rely on the seal and leave direct writes at phase-1 assurance.
GRM project memory, a single-person workspace today, is the first test.

A machine can take part in two ways, and neither stands in for a person:

- As a witness. A key that cannot leave the device, such as one in the Mac
  Secure Enclave or a TPM, signs turns to show the device they came from. Each
  turn declares the device key in its signed body, or declares none, by the
  same rule as change 3, and the starting hash names the device. This shows
  where the work happened and exposes agent credentials used from another
  machine. It does not show who acted, because an agent on the same machine
  can use a device key that needs no presence. A Secure Enclave key that
  needs Touch ID for each use is evidence of presence, but Secure Enclave keys
  are P-256 only, so one is not used as the human key (see "Choice of
  signature schemes").
- As the closer of a session with no human in it, such as a CI job or a
  scheduled agent. Under section 1 that machine is a named service. Its seal
  names the service principal in the starting hash and raises the session's
  records to `service-attested`, never `human-approved`.

#### Choice of signature schemes

Each key's identifier includes its scheme, so the choice can change without
changing the record's structure. Human and service keys use a hybrid of ECDSA
P-384 and ML-DSA-65 (FIPS 204), and a hybrid signature counts only if both
halves verify. Agent keys may use Ed25519 alone while they are short-lived.

This is caution, not a response to a known attack:

- On 2 December 2026, the Office of the National Cyber Director, NSA and CISA
  said in a [joint statement](https://www.cisa.gov/news-events/news/joint-statement-recent-advances-cryptographic-and-cybersecurity-capabilities)
  that American AI companies had disclosed discoveries affecting the
  security of some cryptography in use. They assessed that this is not an
  immediate and widespread threat, and named no algorithm. NSA's advisory of
  the same day, as reported, asks operators of national security systems to
  move off every elliptic curve except P-384 and P-521. That includes P-256
  and Curve25519, which Ed25519 uses.
- On 5 December 2026, [Anthropic and OpenAI](https://www.anthropic.com/news/joint-statement-cryptography)
  said their researchers had found weaknesses in the underlying mathematics
  of some cryptography, that these are not an immediate threat to the public,
  and that NIST's post-quantum standards are not affected.
- Chrome stops trusting P-256 certificate authorities in the public web PKI
  from 15 March 2027 ([Google](https://blog.google/security/keeping-https-connections-safe-in-chrome/)).

ML-DSA-65 is the half those statements vouch for. P-384 is the classical
curve NSA still accepts, and the one YubiKey PIV can hold. Because no affected
algorithm has been named, P-384 is a best guess, not a guarantee; the hybrid
keeps a record sound while either half holds.

ECDSA signatures are malleable: if `(r, s)` is valid, so is `(r, n - s)`.
Anyone could turn a seal into a second valid seal with a different hash, so
signers return the low-s form and verifiers accept only that form, as
Ed25519's strict verification already does.

Hardware tokens limit what a seal proves. As far as we know, YubiKey PIV does
not sign with ML-DSA. The human's hybrid key is therefore a P-384 key on the
token, which needs a touch, and an ML-DSA-65 key in software. An outsider who
holds neither key must break both schemes to forge a seal. An agent on the
same machine may be able to reach the software half, so against that agent
the proof of presence rests on P-384 alone until tokens sign with ML-DSA.
Secure Enclave keys are P-256 only, so they witness which device a turn came
from but are not used as the human key.

#### What each kind of session proves

A session is named here by who took part and who closed it. This is separate
from "solo" above, which describes a workspace: a one-person workspace with
agents normally produces counter-signed sessions. Each row assumes the five
changes above. An `invalid` session proves nothing.

| Session | Closed by | Outcome and assurance | Proves before delegation | Adds once delegation exists | Does not prove |
| --- | --- | --- | --- | --- | --- |
| Agent only | Nobody | `open`; `asserted`, or `service-attested` with receipts | The service recorded these writes from this agent principal, with the actor fields as claimed; with receipts, when and in what order | Each turn was made under a named delegation from a named human, so a compromised credential's reach can be scoped afterwards | Authorisation, quality, or that no person watched. A missing seal means no one endorsed the session, not that it ran unsupervised |
| Service closed (CI, scheduled agent) | A named service's key | `sealed`; `service-attested` | That service closed this exact chain, in this order | As for agent only, for the agent turns | That any person saw or approved the work |
| Human only | The human's key | `sealed`; `human-approved` | A holder of the human key endorsed this record as recorded, in order | Nothing; there are no agent turns | That the person did the work: turns sent through a client are as honest as the client. What the approval screen showed. That every change was read |
| Counter-signed (agents, then human) | The human's key | `sealed`; `human-approved` | The service recorded these turns as the agent's, and afterwards a holder of the human key endorsed all of them, in that order | The named agent produced each turn under a named delegation, and the human endorsed them afterwards | That the person read each change, judged its quality, or saw an honest summary |

Order comes from the chain. The human's closing turn includes the hash of
everything before it, so a seal proves that endorsement followed the work. Two
detached signatures over the same record would not show which came first. A
per-change `human-approval` attestation is detached in exactly that way, and is
ordered only by service receipts and `recordedAt`. Seals are therefore
preferred wherever the order of work and approval matters.

Attestations depend on work that is still open: a canonical encoding for
requests and records (security open question 406; the prototype's
length-prefixed encoding is a candidate) and receipt-signing keys kept separate
from TLS keys (the accepted decision to separate key purposes).

### 4. Accountability is recorded in the profile, not inferred from records

Whoever sent a write is not necessarily accountable for it. An agent often
writes the `Decision` node for a choice a human made, and a human may paste an
agent's analysis. Project Memory profile 0.2.0 therefore adds a collaboration
domain (`Contributor`, `WorkSession`, `CodeChange`, and relationships such as
proposed-by, decided-by, assigned-to, and verified-by). The draft is in
[Project Memory profile 0.2.0](../soml/project-memory-schema-0.2-draft.md).

Profile records are editorial and grant nothing. A `Contributor` carries the
principal subject that attribution records use, and a `WorkSession` carries the
session ID, so the editorial record and the attribution record can be joined
and any disagreement between them can be detected.

The profile recommends, and each workspace may adopt as a `Policy`, that:

- agents may propose decisions and status changes;
- an accepted `Decision` or `SecurityDecision`, and any change to a root
  `ProductContext` status, names a human contributor as accountable.

Once human-approval attestations exist, those rules can be enforced by the
service instead of followed by convention.

## Consequences

Positive:

- From phase 1, "who changed this, through which agent, for whom, and why"
  becomes a read in a team workspace, not a log search across machines.
- The record is complete even before it is verified: every committed write has
  one, and its service-observed fields are authoritative.
- Attestation arrives as additional evidence on records that already exist, so
  phase 1 data stays useful and needs no migration when signing starts.
- Every entity has a creating attribution from the start, so queries never
  have to treat a missing one as a special case. Data from before attribution
  is visibly marked `legacy`, not silently presented as known.
- The rule that a service principal must not stand in for an end user is
  applied to every writer, including agents and automation.
- Code changes, documents, and memory changes made in the same session can be
  connected through the session ID.
- Session seals let an agent work without interruption while a person still
  gives a signed approval, once per session, without any harness integration.

Negative:

- Until attestations exist, the actor, on-behalf-of, and intent fields are
  only as honest as the client. A misbehaving client can claim to be a human.
  The principal field limits how far that claim reaches, but does not
  prevent it.
- Attribution records add a write per committed request and an
  `AttributedChange` per touched entity. Large batches need a measured cost
  and possibly a compact form.
- Envelope requirements change every client and the service protocol.
- Attribution pointers change how entities are stored, so the workspace format
  needs a version and a migration path first (ADR 0015).
- Readers of a workspace can see who did what. That is the purpose in a team,
  but exported or shared profiles may need principals pseudonymised.
- Editorial attribution can drift from attribution records if it is not
  maintained.

## Non-goals

- GRM does not become an OAuth or OIDC authorization server.
- Ownership-based or row-level authorization. Attribution records who did
  something. It does not decide who may do it next.
- Per-property change history, or storing old values. `AttributedChange`
  records that an entity changed, not what it changed from.
- Merge or conflict resolution for concurrent edits (see open questions).

## Open questions

1. Where do attribution records live: in a service-owned store like the
   GRM-native audit store (ADR 0009), or as read-only system models inside the
   workspace that ordinary queries can traverse? The service-owned store is
   preferred first, because clients must not be able to edit them.
2. Are `createdAttribution` and `updatedAttribution` returned as a separate
   metadata object on node and edge results, or under a reserved read-only
   property prefix? Separate metadata is preferred so that existing clients
   cannot write them back by accident.
3. Which envelope fields are required, and does `actorKind` need values beyond
   `human`, `agent`, `service`, and `unknown`?
4. Is a reconstruction job worth building at all, and if so, which fields does
   a `reconstructed` record need (for example `occurredAfter`,
   `occurredBefore`, and `evidence`)?
5. Must attribution history outlive audit retention and compaction? If so, its
   retention is set separately from the audit log's.
6. Should updates support a conditional version (compare-and-set on
   `updatedAttribution` or a revision counter), so that two agents changing the
   same `WorkSlice` status cannot silently overwrite each other?
7. Should `Contributor` records be derived from the service principal table
   rather than maintained by hand?
8. How are principals pseudonymised when a profile instance is exported or
   shared outside the team?
9. Which delegation credential format satisfies section 3 with the least new
   trusted code, and how does it relate to security open questions 560 and
   612?
10. Is a seal enough for the rules in section 4? For example, should accepting
    a `Decision` still need a `human-approval` of that change, or is it enough
    that the change sits in a sealed session?
11. Answered: the prototype becomes the `grm-attest` crate, with Ed25519,
    ECDSA P-384, ML-DSA-65 and hybrid backends, and the workspace moves to
    Rust 1.89, which ML-DSA needs. The `ml-dsa` crate has not been
    independently audited.
12. Are device keys worth adding, and where do they sit in the assurance
    ladder? They show where work happened but not who did it, so they may
    belong in a separate field rather than on the ladder.
13. Which hardware keys does the first version support? YubiKey PIV with
    P-384 is the target. Is ML-DSA-65 enough, or should human and service
    keys use ML-DSA-87, which NSA's CNSA 2.0 suite names, at about 4.6 KB per
    signature?
14. Should the context state each key's scheme, so the verifier can refuse a
    human or service key that is not a hybrid with ML-DSA? Today the scheme is
    part of the key's identifier, which is a hash the verifier cannot read
    back.
