//! Session seals for GRM attribution (ADR 0014, section 3).
//!
//! A work session is a chain of turns. Each turn states its actor, how it is
//! attested, its action, a digest of its content, the hash of the turn before
//! it, its position, and whether it closes the session. The chain starts from a
//! hash of the session's context, which names the session, the work it is bound
//! to, and every party and key that may take part.
//!
//! [`verify`] has three outcomes:
//!
//! - [`Outcome::Sealed`]: the chain is intact and its last turn, signed by the
//!   human or a named service, closes it. That signature covers every turn
//!   before it, in order.
//! - [`Outcome::Open`]: the chain is intact but nobody has closed it yet. An
//!   agent may still be working, or may have crashed. This is not an alarm.
//! - [`Invalid`]: something was altered, removed, reordered, spliced in, or
//!   signed by a key the context does not name for that role.
//!
//! Removing the closing turn of a sealed session leaves an intact, shorter
//! chain, which reports as open: never as sealed, but not as tampered either.
//! Whoever holds a seal for the session must therefore check it with
//! [`verify_sealed`], which also requires the closing turn to be the one the
//! seal names. In GRM that is the `session-seal` attestation's digest.
//!
//! The adaptation follows the prototype `attestation` crate, with the changes
//! ADR 0014 lists: the context names its keys, verification reports open
//! sessions, every agent turn declares how it is attested, and errors name the
//! actual failure. Time and position in workspace history come from the GRM
//! service, not from this crate.
//!
//! Signatures are pluggable; see [`schemes`]. Every key is identified by a hash
//! of its scheme and public key, so a record names the scheme it must be
//! checked under. Use a hybrid of ECDSA P-384 and ML-DSA-65 for human and
//! service keys: the record stays sound if either scheme is broken, including
//! by a quantum computer, and P-384 is the curve hardware tokens such as
//! YubiKey PIV can hold.
//!
//! A signature proves which key signed, never that a person read what they
//! approved. The human key must live where no agent can reach it, on a
//! hardware token that needs a touch to sign. This crate does not yet talk to
//! hardware tokens.

pub mod schemes;

use sha2::{Digest, Sha256};

/// Identifies one public key of one scheme. See [`key_id`].
pub type KeyId = [u8; 32];

/// The signature scheme of a key. It is part of every [`KeyId`], so a record
/// cannot be checked under a scheme other than the one its context names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Ed25519,
    /// ML-DSA-65 (FIPS 204), post-quantum.
    MlDsa65,
    /// ECDSA over NIST P-384 with SHA-384, low-s form only.
    EcdsaP384,
}

impl Scheme {
    fn tag(self) -> u8 {
        match self {
            Scheme::Ed25519 => 1,
            Scheme::MlDsa65 => 2,
            Scheme::EcdsaP384 => 3,
        }
    }
}

/// The identifier of a public key: a hash of its scheme and encoded bytes.
pub fn key_id(scheme: Scheme, public_key: &[u8]) -> KeyId {
    let mut e = Enc::new(b"GRM-ATTEST-key-v1");
    e.u8(scheme.tag());
    e.bytes(public_key);
    sha256(&e.0)
}

/// The identifier of a hybrid key made of two component keys, in order. It
/// differs from both components' identifiers, so a context naming a hybrid key
/// cannot be satisfied by a signature from either component alone.
pub fn hybrid_key_id(first: &KeyId, second: &KeyId) -> KeyId {
    let mut e = Enc::new(b"GRM-ATTEST-hybrid-v1");
    e.raw(first);
    e.raw(second);
    sha256(&e.0)
}

/// Produces signatures. Implemented by whatever holds the private key: a
/// software key, a hardware token, or the service's receipt key.
pub trait Signer {
    fn key_id(&self) -> KeyId;
    fn sign(&self, msg: &[u8]) -> Vec<u8>;
}

/// Checks signatures made by one public key.
pub trait Verifier {
    fn key_id(&self) -> KeyId;
    fn verify(&self, msg: &[u8], sig: &[u8]) -> bool;
}

/// A principal and the key that signs for it.
#[derive(Clone, Copy, Debug)]
pub struct Party<'a> {
    pub principal: &'a str,
    pub key: KeyId,
}

/// The agent taking part in a session. `key` is its delegated credential, and
/// is `None` until delegation exists.
#[derive(Clone, Copy, Debug)]
pub struct AgentParty<'a> {
    pub principal: &'a str,
    pub key: Option<KeyId>,
}

/// What a session is bound to and who may take part in it.
///
/// The verifier must take the context from a trusted source, such as the
/// `WorkSession` record and the enrolled key of each principal, never from
/// whoever presents the record. A context naming the wrong key for a
/// principal makes a record verify for the wrong person.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    /// Fresh and random for each session.
    pub session_id: [u8; 32],
    /// The work the session is bound to, such as a workspace and work
    /// reference, or a repository and commit.
    pub bound_to: &'a str,
    pub human: Option<Party<'a>>,
    pub agent: Option<AgentParty<'a>>,
    /// The service whose receipt key may attest agent turns and which may
    /// close a session that has no human in it.
    pub service: Option<Party<'a>>,
}

impl Context<'_> {
    /// The chain's starting hash. It covers every field of the context, so a
    /// record cannot be moved to another session, piece of work, or set of
    /// parties.
    pub fn root(&self) -> [u8; 32] {
        let mut e = Enc::new(b"GRM-ATTEST-root-v1");
        e.raw(&self.session_id);
        e.bytes(self.bound_to.as_bytes());
        e.opt_party(self.human.as_ref());
        match &self.agent {
            None => e.u8(0),
            Some(agent) => {
                e.u8(1);
                e.bytes(agent.principal.as_bytes());
                e.opt_key(agent.key.as_ref());
            }
        }
        e.opt_party(self.service.as_ref());
        sha256(&e.0)
    }

    fn keys(&self) -> impl Iterator<Item = KeyId> + '_ {
        self.human
            .map(|p| p.key)
            .into_iter()
            .chain(self.agent.and_then(|a| a.key))
            .chain(self.service.map(|p| p.key))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor {
    Human,
    Agent,
    Service,
}

impl Actor {
    fn tag(self) -> u8 {
        match self {
            Actor::Human => 1,
            Actor::Agent => 2,
            Actor::Service => 3,
        }
    }

    fn from_tag(tag: u8) -> Option<Actor> {
        match tag {
            1 => Some(Actor::Human),
            2 => Some(Actor::Agent),
            3 => Some(Actor::Service),
            _ => None,
        }
    }
}

/// How a turn is attested, declared inside its signed body.
///
/// Absence of a signature is stated, never inferred: a turn declaring
/// [`Declared::None`] must carry no signature, and any other declaration must
/// carry a signature that verifies under the named key. A stripped signature
/// therefore reports as tampering, not as a turn from before delegation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Declared {
    /// An agent turn with no signature of its own. Allowed only while the
    /// context names no agent key.
    None,
    /// An agent turn signed by the service's receipt key. Allowed only while
    /// the context names no agent key.
    ServiceReceipt(KeyId),
    /// An agent turn signed by the agent's delegated credential.
    Delegated(KeyId),
    /// A human or service turn, signed by that party's own key.
    Own(KeyId),
}

impl Declared {
    fn write(self, e: &mut Enc) {
        match self {
            Declared::None => e.u8(0),
            Declared::ServiceReceipt(k) => {
                e.u8(1);
                e.raw(&k);
            }
            Declared::Delegated(k) => {
                e.u8(2);
                e.raw(&k);
            }
            Declared::Own(k) => {
                e.u8(3);
                e.raw(&k);
            }
        }
    }

    fn read(d: &mut Dec) -> Option<Declared> {
        Some(match d.u8()? {
            0 => Declared::None,
            1 => Declared::ServiceReceipt(d.array()?),
            2 => Declared::Delegated(d.array()?),
            3 => Declared::Own(d.array()?),
            _ => return None,
        })
    }
}

/// Which party closed a sealed session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closer {
    Human,
    Service,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Intact, and closed by the human or a named service.
    Sealed { by: Closer, turns: usize },
    /// Intact, but not closed.
    Open { turns: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    /// The chain has no turns.
    Empty,
    /// The context names one key for two roles.
    SharedKey,
    /// A turn's body cannot be read.
    Malformed {
        at: usize,
    },
    WrongPosition {
        at: usize,
        claims: u32,
    },
    /// A turn before the last one claims to close the session.
    TerminatorMisplaced {
        at: usize,
    },
    /// The first turn does not start from this context.
    WrongContext,
    BrokenChain {
        at: usize,
    },
    ContentAltered {
        at: usize,
    },
    /// The turn's actor is not a party to this session.
    ActorNotInSession {
        at: usize,
    },
    /// The declaration is not allowed for this actor in this session.
    AttestationNotAllowed {
        at: usize,
    },
    /// The declared key is not the one the context names for that role.
    KeyMismatch {
        at: usize,
    },
    /// No verifier was supplied for the declared key.
    UnknownKey {
        at: usize,
    },
    /// A turn declaring no signature carries one.
    UndeclaredSignature {
        at: usize,
    },
    BadSignature {
        at: usize,
    },
    /// An agent turn claims to close the session.
    AgentCannotClose {
        at: usize,
    },
    /// A seal is held for the session but the chain is open.
    SealMissing,
    /// The chain is sealed, but not by the closing turn the seal names.
    SealMismatch,
}

/// One turn: its signed body, the signature beside it, and its content.
#[derive(Clone, Debug)]
pub struct Turn {
    pub body: Vec<u8>,
    pub sig: Vec<u8>,
    pub content: Vec<u8>,
}

impl Turn {
    /// The hash the next turn links to. It covers the body and the signature.
    pub fn hash(&self) -> [u8; 32] {
        let mut e = Enc::new(b"GRM-ATTEST-hash-v1");
        e.bytes(&self.body);
        e.bytes(&self.sig);
        sha256(&e.0)
    }
}

/// Everything a turn's body states.
#[derive(Clone, Copy, Debug)]
pub struct TurnSpec<'a> {
    pub actor: Actor,
    pub declared: Declared,
    pub action: &'a str,
    pub content: &'a [u8],
    pub prev: [u8; 32],
    pub seq: u32,
    pub final_turn: bool,
}

/// Builds a turn exactly as specified. It does not check that the
/// declaration, signer, or position make sense; [`verify`] does. Use
/// [`Writer`] to build a well-formed chain.
pub fn make_turn(spec: &TurnSpec, signer: Option<&dyn Signer>) -> Turn {
    let body = encode_body(spec);
    let sig = signer.map(|s| s.sign(&body)).unwrap_or_default();
    Turn {
        body,
        sig,
        content: spec.content.to_vec(),
    }
}

/// How an agent turn is attested when written with [`Writer`].
pub enum AgentAttestation<'a> {
    None,
    ServiceReceipt(&'a dyn Signer),
    Delegated(&'a dyn Signer),
}

/// Appends well-formed turns to a session's chain. Closing the session
/// consumes the writer, so nothing can be written after the seal.
pub struct Writer {
    prev: [u8; 32],
    seq: u32,
}

impl Writer {
    pub fn new(ctx: &Context) -> Self {
        Writer {
            prev: ctx.root(),
            seq: 0,
        }
    }

    pub fn agent(&mut self, action: &str, content: &[u8], attest: AgentAttestation) -> Turn {
        let (declared, signer) = match attest {
            AgentAttestation::None => (Declared::None, None),
            AgentAttestation::ServiceReceipt(s) => (Declared::ServiceReceipt(s.key_id()), Some(s)),
            AgentAttestation::Delegated(s) => (Declared::Delegated(s.key_id()), Some(s)),
        };
        self.push(Actor::Agent, declared, action, content, false, signer)
    }

    pub fn human(&mut self, action: &str, content: &[u8], signer: &dyn Signer) -> Turn {
        self.push(
            Actor::Human,
            Declared::Own(signer.key_id()),
            action,
            content,
            false,
            Some(signer),
        )
    }

    /// Closes the session with the human's key.
    pub fn seal_human(mut self, action: &str, content: &[u8], signer: &dyn Signer) -> Turn {
        self.push(
            Actor::Human,
            Declared::Own(signer.key_id()),
            action,
            content,
            true,
            Some(signer),
        )
    }

    /// Closes a session that has no human in it with the named service's key.
    pub fn seal_service(mut self, action: &str, content: &[u8], signer: &dyn Signer) -> Turn {
        self.push(
            Actor::Service,
            Declared::Own(signer.key_id()),
            action,
            content,
            true,
            Some(signer),
        )
    }

    fn push(
        &mut self,
        actor: Actor,
        declared: Declared,
        action: &str,
        content: &[u8],
        final_turn: bool,
        signer: Option<&dyn Signer>,
    ) -> Turn {
        let turn = make_turn(
            &TurnSpec {
                actor,
                declared,
                action,
                content,
                prev: self.prev,
                seq: self.seq,
                final_turn,
            },
            signer,
        );
        self.prev = turn.hash();
        self.seq += 1;
        turn
    }
}

/// The only checker. It takes no options: what each turn must carry comes from
/// the context and from the turn's own signed declaration, never from what
/// happens to be present.
pub fn verify(chain: &[Turn], ctx: &Context, keys: &[&dyn Verifier]) -> Result<Outcome, Invalid> {
    if chain.is_empty() {
        return Err(Invalid::Empty);
    }
    let named: Vec<KeyId> = ctx.keys().collect();
    for (i, k) in named.iter().enumerate() {
        if named[i + 1..].contains(k) {
            return Err(Invalid::SharedKey);
        }
    }

    let last = chain.len() - 1;
    let mut prev = ctx.root();
    let mut closer = None;
    for (at, turn) in chain.iter().enumerate() {
        let body = parse_body(&turn.body).ok_or(Invalid::Malformed { at })?;
        if body.seq as usize != at {
            return Err(Invalid::WrongPosition {
                at,
                claims: body.seq,
            });
        }
        if body.final_turn && at != last {
            return Err(Invalid::TerminatorMisplaced { at });
        }
        if body.prev != prev {
            return Err(if at == 0 {
                Invalid::WrongContext
            } else {
                Invalid::BrokenChain { at }
            });
        }
        if body.content_hash != content_hash(&turn.content) {
            return Err(Invalid::ContentAltered { at });
        }

        let required = required_key(ctx, body.actor, body.declared, at)?;
        if body.final_turn {
            closer = Some(match body.actor {
                Actor::Human => Closer::Human,
                Actor::Service => Closer::Service,
                Actor::Agent => return Err(Invalid::AgentCannotClose { at }),
            });
        }
        match required {
            None if !turn.sig.is_empty() => return Err(Invalid::UndeclaredSignature { at }),
            None => {}
            Some(k) => {
                let v = keys
                    .iter()
                    .find(|v| v.key_id() == k)
                    .ok_or(Invalid::UnknownKey { at })?;
                if !v.verify(&turn.body, &turn.sig) {
                    return Err(Invalid::BadSignature { at });
                }
            }
        }
        prev = turn.hash();
    }

    let turns = chain.len();
    Ok(match closer {
        Some(by) => Outcome::Sealed { by, turns },
        None => Outcome::Open { turns },
    })
}

/// For a verifier that holds a seal for the session: the chain must be sealed,
/// and its closing turn must be the one whose hash the seal names. Removing
/// the seal from the chain fails here instead of reporting the session as
/// open.
pub fn verify_sealed(
    chain: &[Turn],
    ctx: &Context,
    keys: &[&dyn Verifier],
    seal: &[u8; 32],
) -> Result<Closer, Invalid> {
    match verify(chain, ctx, keys)? {
        Outcome::Open { .. } => Err(Invalid::SealMissing),
        Outcome::Sealed { by, .. } => match chain.last() {
            Some(t) if t.hash() == *seal => Ok(by),
            _ => Err(Invalid::SealMismatch),
        },
    }
}

/// The key that must have signed a turn, or `None` if the turn must carry no
/// signature, given its actor, its declaration, and the context.
fn required_key(
    ctx: &Context,
    actor: Actor,
    declared: Declared,
    at: usize,
) -> Result<Option<KeyId>, Invalid> {
    let expect = |named: KeyId, declared: KeyId| {
        if named == declared {
            Ok(Some(declared))
        } else {
            Err(Invalid::KeyMismatch { at })
        }
    };
    match actor {
        Actor::Human => {
            let human = ctx.human.ok_or(Invalid::ActorNotInSession { at })?;
            match declared {
                Declared::Own(k) => expect(human.key, k),
                _ => Err(Invalid::AttestationNotAllowed { at }),
            }
        }
        Actor::Service => {
            let service = ctx.service.ok_or(Invalid::ActorNotInSession { at })?;
            match declared {
                Declared::Own(k) => expect(service.key, k),
                _ => Err(Invalid::AttestationNotAllowed { at }),
            }
        }
        Actor::Agent => {
            let agent = ctx.agent.ok_or(Invalid::ActorNotInSession { at })?;
            match (agent.key, declared) {
                // Once the context names an agent key, every agent turn must
                // be signed with it, so new records cannot be downgraded.
                (Some(named), Declared::Delegated(k)) => expect(named, k),
                (None, Declared::None) => Ok(None),
                (None, Declared::ServiceReceipt(k)) => {
                    let service = ctx.service.ok_or(Invalid::AttestationNotAllowed { at })?;
                    expect(service.key, k)
                }
                _ => Err(Invalid::AttestationNotAllowed { at }),
            }
        }
    }
}

struct Body {
    actor: Actor,
    declared: Declared,
    content_hash: [u8; 32],
    prev: [u8; 32],
    seq: u32,
    final_turn: bool,
}

const TURN_MAGIC: &[u8] = b"GRM-ATTEST-turn-v1";

/// One canonical, length-prefixed encoding: exactly one byte string per turn,
/// so two verifiers cannot disagree about what was signed.
fn encode_body(spec: &TurnSpec) -> Vec<u8> {
    let mut e = Enc::new(TURN_MAGIC);
    e.u8(spec.actor.tag());
    spec.declared.write(&mut e);
    e.bytes(spec.action.as_bytes());
    e.raw(&content_hash(spec.content));
    e.raw(&spec.prev);
    e.raw(&spec.seq.to_be_bytes());
    e.u8(u8::from(spec.final_turn));
    e.0
}

fn parse_body(body: &[u8]) -> Option<Body> {
    let mut d = Dec(body);
    if d.take(TURN_MAGIC.len())? != TURN_MAGIC {
        return None;
    }
    let actor = Actor::from_tag(d.u8()?)?;
    let declared = Declared::read(&mut d)?;
    let action_len = u32::from_be_bytes(d.array()?) as usize;
    std::str::from_utf8(d.take(action_len)?).ok()?;
    let content_hash = d.array()?;
    let prev = d.array()?;
    let seq = u32::from_be_bytes(d.array()?);
    let final_turn = match d.u8()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    // Trailing bytes would give one turn two encodings.
    if !d.0.is_empty() {
        return None;
    }
    Some(Body {
        actor,
        declared,
        content_hash,
        prev,
        seq,
        final_turn,
    })
}

fn content_hash(content: &[u8]) -> [u8; 32] {
    let mut e = Enc::new(b"GRM-ATTEST-content-v1");
    e.raw(content);
    sha256(&e.0)
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

struct Enc(Vec<u8>);

impl Enc {
    fn new(magic: &[u8]) -> Self {
        Enc(magic.to_vec())
    }

    fn raw(&mut self, b: &[u8]) {
        self.0.extend_from_slice(b);
    }

    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    fn bytes(&mut self, b: &[u8]) {
        let len = u32::try_from(b.len()).expect("field longer than 4 GiB");
        self.raw(&len.to_be_bytes());
        self.raw(b);
    }

    fn opt_key(&mut self, k: Option<&KeyId>) {
        match k {
            None => self.u8(0),
            Some(k) => {
                self.u8(1);
                self.raw(k);
            }
        }
    }

    fn opt_party(&mut self, p: Option<&Party>) {
        match p {
            None => self.u8(0),
            Some(p) => {
                self.u8(1);
                self.bytes(p.principal.as_bytes());
                self.raw(&p.key);
            }
        }
    }
}

struct Dec<'a>(&'a [u8]);

impl<'a> Dec<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
}
