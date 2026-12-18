//! Attacks on session records. Each test builds a genuine record, changes it
//! the way an attacker or a faulty store would, and checks what `verify`
//! reports.

use grm_attest::schemes::*;
use grm_attest::*;

/// A key pair of any scheme.
struct Key {
    signer: Box<dyn Signer>,
    verifier: Box<dyn Verifier>,
}

fn ed25519(seed: u8) -> (Ed25519Signer, Ed25519Verifier) {
    let sk = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    let vk = sk.verifying_key();
    (Ed25519Signer(sk), Ed25519Verifier(vk))
}

fn p384(seed: u8) -> (P384Signer, P384Verifier) {
    let sk = P384Signer(p384::ecdsa::SigningKey::from_slice(&[seed; 48]).unwrap());
    let vk = sk.verifier();
    (sk, vk)
}

fn ml_dsa(seed: u8) -> (MlDsaSigner, MlDsaVerifier) {
    let sk = MlDsaSigner::from_seed([seed; 32]);
    let vk = sk.verifier();
    (sk, vk)
}

impl Key {
    fn ed25519(seed: u8) -> Key {
        let (s, v) = ed25519(seed);
        Key {
            signer: Box::new(s),
            verifier: Box::new(v),
        }
    }

    fn p384(seed: u8) -> Key {
        let (s, v) = p384(seed);
        Key {
            signer: Box::new(s),
            verifier: Box::new(v),
        }
    }

    fn ml_dsa(seed: u8) -> Key {
        let (s, v) = ml_dsa(seed);
        Key {
            signer: Box::new(s),
            verifier: Box::new(v),
        }
    }

    /// P-384 with ML-DSA-65: the pairing recommended for human and service
    /// keys.
    fn hybrid(seed: u8) -> Key {
        let (ps, pv) = p384(seed);
        let (ms, mv) = ml_dsa(seed);
        Key {
            signer: Box::new(HybridSigner(ps, ms)),
            verifier: Box::new(HybridVerifier(pv, mv)),
        }
    }

    fn id(&self) -> KeyId {
        self.signer.key_id()
    }
}

struct Keys {
    human: Key,
    agent: Key,
    service: Key,
}

fn keys() -> Keys {
    Keys {
        human: Key::hybrid(1),
        agent: Key::ed25519(2),
        service: Key::p384(3),
    }
}

impl Keys {
    fn all(&self) -> [&dyn Verifier; 3] {
        [
            &*self.human.verifier,
            &*self.agent.verifier,
            &*self.service.verifier,
        ]
    }

    fn human_party(&self) -> Party<'static> {
        Party {
            principal: "alice",
            key: self.human.id(),
        }
    }

    fn service_party(&self) -> Party<'static> {
        Party {
            principal: "grm-service",
            key: self.service.id(),
        }
    }

    /// Before delegation: the agent has no key of its own.
    fn ctx(&self, id: u8, bound_to: &'static str) -> Context<'static> {
        Context {
            session_id: [id; 32],
            bound_to,
            human: Some(self.human_party()),
            agent: Some(AgentParty {
                principal: "alice/agent/codex",
                key: None,
            }),
            service: Some(self.service_party()),
        }
    }

    /// After delegation: the context names the agent's key.
    fn delegated_ctx(&self) -> Context<'static> {
        Context {
            agent: Some(AgentParty {
                principal: "alice/agent/codex",
                key: Some(self.agent.id()),
            }),
            ..self.ctx(9, "grm-memory@slice-538")
        }
    }
}

/// `n` agent turns attested by `attest`, then the human's seal.
fn sealed(
    k: &Keys,
    ctx: &Context,
    n: usize,
    attest: fn(&Keys) -> AgentAttestation<'_>,
) -> Vec<Turn> {
    let mut w = Writer::new(ctx);
    let mut chain: Vec<Turn> = (0..n)
        .map(|i| w.agent("wrote", format!("step {i}").as_bytes(), attest(k)))
        .collect();
    chain.push(w.seal_human("approved", b"session approved", &*k.human.signer));
    chain
}

fn receipts(k: &Keys) -> AgentAttestation<'_> {
    AgentAttestation::ServiceReceipt(&*k.service.signer)
}

fn unsigned(_: &Keys) -> AgentAttestation<'_> {
    AgentAttestation::None
}

fn delegated(k: &Keys) -> AgentAttestation<'_> {
    AgentAttestation::Delegated(&*k.agent.signer)
}

fn check(chain: &[Turn], ctx: &Context, k: &Keys) -> Result<Outcome, Invalid> {
    verify(chain, ctx, &k.all())
}

fn human_sealed(turns: usize) -> Result<Outcome, Invalid> {
    Ok(Outcome::Sealed {
        by: Closer::Human,
        turns,
    })
}

// ---------- Genuine records ----------

#[test]
fn genuine_records_verify_in_every_attestation_mode() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    assert_eq!(
        check(&sealed(&k, &ctx, 5, unsigned), &ctx, &k),
        human_sealed(6)
    );
    assert_eq!(
        check(&sealed(&k, &ctx, 5, receipts), &ctx, &k),
        human_sealed(6)
    );
    let dctx = k.delegated_ctx();
    assert_eq!(
        check(&sealed(&k, &dctx, 5, delegated), &dctx, &k),
        human_sealed(6)
    );
}

#[test]
fn human_turns_may_appear_mid_session() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut w = Writer::new(&ctx);
    let chain = vec![
        w.agent("drafted", b"a", receipts(&k)),
        w.human("edited", b"b", &*k.human.signer),
        w.agent("drafted", b"c", receipts(&k)),
        w.seal_human("approved", b"d", &*k.human.signer),
    ];
    assert_eq!(check(&chain, &ctx, &k), human_sealed(4));
}

#[test]
fn a_service_can_close_a_session_with_no_human() {
    let k = keys();
    let ctx = Context {
        human: None,
        ..k.ctx(9, "ci@build-77")
    };
    let mut w = Writer::new(&ctx);
    let mut chain = vec![w.agent("ran", b"tests", receipts(&k))];
    chain.push(w.seal_service("closed", b"done", &*k.service.signer));
    assert_eq!(
        check(&chain, &ctx, &k),
        Ok(Outcome::Sealed {
            by: Closer::Service,
            turns: 2
        })
    );
}

// ---------- Open sessions ----------

#[test]
fn an_unclosed_session_is_open_not_invalid() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 4, receipts);
    chain.pop();
    assert_eq!(check(&chain, &ctx, &k), Ok(Outcome::Open { turns: 4 }));
}

#[test]
fn removing_the_seal_fails_for_a_verifier_holding_it() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 4, receipts);
    let seal = chain.last().unwrap().hash();
    assert_eq!(
        verify_sealed(&chain, &ctx, &k.all(), &seal),
        Ok(Closer::Human)
    );
    chain.pop();
    assert_eq!(
        verify_sealed(&chain, &ctx, &k.all(), &seal),
        Err(Invalid::SealMissing)
    );
}

#[test]
fn a_different_seal_does_not_match() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let chain = sealed(&k, &ctx, 4, receipts);
    let other = sealed(&k, &ctx, 3, receipts);
    let wrong = other.last().unwrap().hash();
    assert_eq!(
        verify_sealed(&chain, &ctx, &k.all(), &wrong),
        Err(Invalid::SealMismatch)
    );
}

// ---------- Tampering ----------

#[test]
fn content_cannot_be_edited() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 6, receipts);
    chain[3].content.push(b'!');
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::ContentAltered { at: 3 })
    );
}

#[test]
fn turns_cannot_be_reordered() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 6, receipts);
    chain.swap(2, 3);
    assert!(check(&chain, &ctx, &k).is_err());
}

#[test]
fn no_turn_before_the_seal_can_be_removed() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    for i in 0..6 {
        let mut chain = sealed(&k, &ctx, 6, unsigned);
        chain.remove(i);
        assert!(
            check(&chain, &ctx, &k).is_err(),
            "removal at {i} went undetected"
        );
    }
}

#[test]
fn work_cannot_be_appended_after_the_seal() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 4, receipts);
    let spec = TurnSpec {
        actor: Actor::Agent,
        declared: Declared::ServiceReceipt(k.service.id()),
        action: "wrote",
        content: b"extra",
        prev: chain.last().unwrap().hash(),
        seq: 5,
        final_turn: false,
    };
    chain.push(make_turn(&spec, Some(&*k.service.signer)));
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::TerminatorMisplaced { at: 4 })
    );
}

#[test]
fn a_seal_cannot_be_spliced_from_another_session() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let other_ctx = k.ctx(10, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 4, receipts);
    let other = sealed(&k, &other_ctx, 4, receipts);
    chain.pop();
    chain.push(other.last().unwrap().clone());
    assert_eq!(check(&chain, &ctx, &k), Err(Invalid::BrokenChain { at: 4 }));
}

#[test]
fn trailing_bytes_and_bad_flags_are_malformed() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 2, unsigned);
    chain[0].body.push(0);
    assert_eq!(check(&chain, &ctx, &k), Err(Invalid::Malformed { at: 0 }));

    let mut chain = sealed(&k, &ctx, 2, unsigned);
    *chain[0].body.last_mut().unwrap() = 2; // the final flag must be 0 or 1
    assert_eq!(check(&chain, &ctx, &k), Err(Invalid::Malformed { at: 0 }));

    let mut chain = sealed(&k, &ctx, 2, unsigned);
    chain[1].body[0] ^= 1; // bad magic
    assert_eq!(check(&chain, &ctx, &k), Err(Invalid::Malformed { at: 1 }));
}

// ---------- Context binding ----------

#[test]
fn a_record_cannot_be_replayed_into_another_session_or_work() {
    let k = keys();
    let monday = k.ctx(1, "grm-memory@slice-538");
    let chain = sealed(&k, &monday, 4, receipts);
    assert_eq!(
        check(&chain, &k.ctx(2, "grm-memory@slice-538"), &k),
        Err(Invalid::WrongContext)
    );
    assert_eq!(
        check(&chain, &k.ctx(1, "grm-memory@slice-539"), &k),
        Err(Invalid::WrongContext)
    );
}

#[test]
fn a_record_cannot_be_moved_to_other_parties() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let chain = sealed(&k, &ctx, 4, receipts);
    let other_agent = Context {
        agent: Some(AgentParty {
            principal: "alice/agent/claude",
            key: None,
        }),
        ..ctx
    };
    assert_eq!(check(&chain, &other_agent, &k), Err(Invalid::WrongContext));
    let other_human = Context {
        human: Some(Party {
            principal: "bob",
            key: k.human.id(),
        }),
        ..ctx
    };
    assert_eq!(check(&chain, &other_human, &k), Err(Invalid::WrongContext));
}

// ---------- Change 1: the context names its keys ----------

#[test]
fn one_key_cannot_hold_two_roles() {
    // The prototype accepted an agent-only record when the agent's key was
    // passed as the human's. Here the context names keys per role, and the
    // same key may not appear twice.
    let k = keys();
    let ctx = Context {
        human: Some(Party {
            principal: "alice",
            key: k.agent.id(),
        }),
        agent: Some(AgentParty {
            principal: "alice/agent/codex",
            key: Some(k.agent.id()),
        }),
        ..k.ctx(9, "grm-memory@slice-538")
    };
    let mut w = Writer::new(&ctx);
    let chain = vec![
        w.agent("wrote", b"a", delegated(&k)),
        w.seal_human("approved", b"b", &*k.agent.signer),
    ];
    assert_eq!(check(&chain, &ctx, &k), Err(Invalid::SharedKey));
}

#[test]
fn an_agent_cannot_seal_with_its_own_key() {
    let k = keys();
    let ctx = k.delegated_ctx();
    let mut chain = sealed(&k, &ctx, 3, delegated);
    let prev = chain[2].hash();
    // Declares its own key as the human's key: the context names another.
    chain[3] = make_turn(
        &TurnSpec {
            actor: Actor::Human,
            declared: Declared::Own(k.agent.id()),
            action: "approved",
            content: b"session approved",
            prev,
            seq: 3,
            final_turn: true,
        },
        Some(&*k.agent.signer),
    );
    assert_eq!(check(&chain, &ctx, &k), Err(Invalid::KeyMismatch { at: 3 }));
    // Declares the human's key but signs with its own.
    chain[3] = make_turn(
        &TurnSpec {
            actor: Actor::Human,
            declared: Declared::Own(k.human.id()),
            action: "approved",
            content: b"session approved",
            prev,
            seq: 3,
            final_turn: true,
        },
        Some(&*k.agent.signer),
    );
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::BadSignature { at: 3 })
    );
}

#[test]
fn an_agent_cannot_close_a_session() {
    let k = keys();
    let ctx = k.delegated_ctx();
    let mut chain = sealed(&k, &ctx, 3, delegated);
    chain[3] = make_turn(
        &TurnSpec {
            actor: Actor::Agent,
            declared: Declared::Delegated(k.agent.id()),
            action: "approved",
            content: b"done",
            prev: chain[2].hash(),
            seq: 3,
            final_turn: true,
        },
        Some(&*k.agent.signer),
    );
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::AgentCannotClose { at: 3 })
    );
}

#[test]
fn an_agent_cannot_fabricate_a_whole_record() {
    let k = keys();
    let ctx = k.delegated_ctx();
    let mut w = Writer::new(&ctx);
    let chain = vec![
        w.agent("wrote", b"a", delegated(&k)),
        w.seal_human("approved", b"b", &*k.agent.signer),
    ];
    assert_eq!(check(&chain, &ctx, &k), Err(Invalid::KeyMismatch { at: 1 }));
}

#[test]
fn a_missing_verifier_is_reported_not_skipped() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let chain = sealed(&k, &ctx, 2, receipts);
    let only_human: [&dyn Verifier; 1] = [&*k.human.verifier];
    assert_eq!(
        verify(&chain, &ctx, &only_human),
        Err(Invalid::UnknownKey { at: 0 })
    );
}

#[test]
fn an_actor_outside_the_session_is_rejected() {
    let k = keys();
    let ctx = Context {
        human: None,
        ..k.ctx(9, "ci@build-77")
    };
    let mut w = Writer::new(&ctx);
    let chain = vec![
        w.agent("ran", b"tests", receipts(&k)),
        w.seal_human("approved", b"done", &*k.human.signer),
    ];
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::ActorNotInSession { at: 1 })
    );
}

// ---------- Change 3: agent turns declare how they are attested ----------

#[test]
fn a_stripped_delegated_signature_is_tampering() {
    let k = keys();
    let ctx = k.delegated_ctx();
    let mut chain = sealed(&k, &ctx, 4, delegated);
    chain[2].sig.clear();
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::BadSignature { at: 2 })
    );
}

#[test]
fn a_delegated_session_cannot_contain_unsigned_or_receipt_turns() {
    let k = keys();
    let ctx = k.delegated_ctx();
    for attest in [unsigned as fn(&Keys) -> AgentAttestation<'_>, receipts] {
        let chain = sealed(&k, &ctx, 3, attest);
        assert_eq!(
            check(&chain, &ctx, &k),
            Err(Invalid::AttestationNotAllowed { at: 0 })
        );
    }
}

#[test]
fn rewriting_a_declaration_breaks_the_chain() {
    // Before delegation, rewrite a receipt turn as unsigned and drop its
    // signature. The body bytes change, so the next turn no longer links.
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 4, receipts);
    let forged = make_turn(
        &TurnSpec {
            actor: Actor::Agent,
            declared: Declared::None,
            action: "wrote",
            content: b"step 1",
            prev: chain[0].hash(),
            seq: 1,
            final_turn: false,
        },
        None,
    );
    chain[1] = forged;
    assert_eq!(check(&chain, &ctx, &k), Err(Invalid::BrokenChain { at: 2 }));
}

#[test]
fn an_unsigned_turn_cannot_carry_a_signature() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 3, unsigned);
    chain.pop();
    chain[2].sig = vec![0; 64];
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::UndeclaredSignature { at: 2 })
    );
}

#[test]
fn receipts_need_a_service_in_the_session() {
    let k = keys();
    let ctx = Context {
        service: None,
        ..k.ctx(9, "grm-memory@slice-538")
    };
    let chain = sealed(&k, &ctx, 2, receipts);
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::AttestationNotAllowed { at: 0 })
    );
}

#[test]
fn an_empty_chain_is_invalid() {
    let k = keys();
    assert_eq!(
        check(&[], &k.ctx(9, "grm-memory@slice-538"), &k),
        Err(Invalid::Empty)
    );
}

// ---------- Signature schemes ----------

#[test]
fn a_hybrid_seal_needs_both_signatures() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 2, receipts);
    let seal = chain.last_mut().unwrap();
    let first_len = u32::from_be_bytes(seal.sig[..4].try_into().unwrap()) as usize;
    assert!(
        4 + first_len < seal.sig.len(),
        "the corruption must land in the ML-DSA half"
    );
    *seal.sig.last_mut().unwrap() ^= 0xff;
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::BadSignature { at: 2 })
    );
}

#[test]
fn a_hybrid_key_cannot_be_satisfied_by_one_component() {
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let chain = sealed(&k, &ctx, 2, receipts);
    let (p384_signer, p384_verifier) = p384(1); // the P-384 half of the human key
    let spec = |declared| TurnSpec {
        actor: Actor::Human,
        declared,
        action: "approved",
        content: b"session approved",
        prev: chain[1].hash(),
        seq: 2,
        final_turn: true,
    };
    let verifiers: [&dyn Verifier; 4] = [
        &*k.human.verifier,
        &*k.agent.verifier,
        &*k.service.verifier,
        &p384_verifier,
    ];

    // Declares the hybrid key but signs with P-384 alone.
    let mut forged = chain.clone();
    forged[2] = make_turn(&spec(Declared::Own(k.human.id())), Some(&p384_signer));
    assert_eq!(
        verify(&forged, &ctx, &verifiers),
        Err(Invalid::BadSignature { at: 2 })
    );

    // Declares the P-384 half as if it were the human's key.
    forged[2] = make_turn(
        &spec(Declared::Own(p384_signer.key_id())),
        Some(&p384_signer),
    );
    assert_eq!(
        verify(&forged, &ctx, &verifiers),
        Err(Invalid::KeyMismatch { at: 2 })
    );
}

#[test]
fn an_ml_dsa_agent_key_works_alone() {
    let k = Keys {
        agent: Key::ml_dsa(4),
        ..keys()
    };
    let ctx = k.delegated_ctx();
    let chain = sealed(&k, &ctx, 3, delegated);
    assert_eq!(check(&chain, &ctx, &k), human_sealed(4));
}

#[test]
fn key_ids_differ_by_scheme() {
    let ids = [
        ed25519(5).0.key_id(),
        p384(5).0.key_id(),
        ml_dsa(5).0.key_id(),
        HybridSigner(p384(5).0, ml_dsa(5).0).key_id(),
        HybridSigner(ml_dsa(5).0, p384(5).0).key_id(),
    ];
    for (i, a) in ids.iter().enumerate() {
        for b in &ids[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

#[test]
fn a_high_s_seal_is_rejected() {
    // Rewrites the P-384 half of the human's hybrid seal into its high-s twin,
    // which plain ECDSA would accept. The rewritten seal would have a
    // different hash, so it must not verify.
    let k = keys();
    let ctx = k.ctx(9, "grm-memory@slice-538");
    let mut chain = sealed(&k, &ctx, 2, receipts);
    let seal = chain.last_mut().unwrap();
    let first_len = u32::from_be_bytes(seal.sig[..4].try_into().unwrap()) as usize;
    assert_eq!(first_len, 96);
    let low = p384::ecdsa::Signature::from_slice(&seal.sig[4..100]).unwrap();
    let (r, s) = low.split_scalars();
    let high = p384::ecdsa::Signature::from_scalars(r, -s).unwrap();
    seal.sig[4..100].copy_from_slice(&high.to_bytes());
    assert_eq!(
        check(&chain, &ctx, &k),
        Err(Invalid::BadSignature { at: 2 })
    );
}
