//! Four validators of one hub, on a network without loss: they attest the
//! escrow and a deposit, take a member's operations, agree on every block,
//! and tell the member what happened in statements it trusts once f + 1
//! of them signed the same.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::VecDeque;

use dassie_hub::client::{Agreement, Request, Statement};
use dassie_hub::consensus::{Config, PeerId, Stored};
use dassie_hub::digest::Digest;
use dassie_hub::escrow::{ValidatorKeys, escrow_master};
use dassie_hub::ledger::Outcome;
use dassie_hub::ledger::{Ledger, TESTNET_NETWORK};
use dassie_hub::operation::{
    AccountNumber, Deposit, Destination, MemberOperation, Operation, SignedMemberOperation,
    ValidatorOperation,
};
use dassie_hub::rules::{Acceptance, Fees, Limits, Rules, Terms, Timers};
use dassie_hub::service::payload::Payload;
use dassie_hub::service::wire::Message;
use dassie_hub::service::{Action, ResumeError, Validator, genesis_block};
use dassie_identity::{Ed25519Signatures, IdentityKey, NodeIdentity, NodeKey, SlhDsaPublicKey};
use dassie_oer::{Decode, Encode};

const NONCE: [u8; 32] = [7; 32];
const START: u64 = 1_700_000_000_000;
const MEMBER: PeerId = PeerId(100);

fn terms(sponsor: &IdentityKey) -> Terms {
    Terms {
        version: dassie_hub::rules::HUB_VERSION,
        nonce: NONCE,
        sponsor: sponsor.identity(),
        network: 1,
        escrow: escrow_master(sponsor, TESTNET_NETWORK, &NONCE).account().0,
        asset: dassie_hub::rules::Asset::Xrp,
        fees: Fees {
            operation: 10,
            ledger: 100,
            gas: 0,
            reserve_share_ppm: 100_000,
            account_reserve: 2_000_000,
            hold_reserve: 200_000,
            starting_balance: 1_000,
            least_payout: 1_000_000,
        },
        limits: Limits {
            accounts: 100,
            holds: 100,
            holds_per_account: 8,
            withdrawals: 16,
            pending_deposits: 64,
            recent_deposits: 256,
            block_operations: 64,
            deadline_operations: 16,
            claimed_per_hold: 1_100,
            commitments_per_claim: 16,
            vote_window: 32,
        },
        timers: Timers {
            hold_notice: 60_000,
            shutdown_notice: 60_000,
            reconfigure_notice: 120_000,
            absence: 86_400_000,
            stall: 3_600_000,
            margin: 600,
            allowance: 300,
        },
    }
}

struct Network {
    validators: Vec<Validator>,
    /// What each validator's host persisted: its consensus state, and the
    /// state after its last final block.
    stored: Vec<(Stored, Vec<u8>)>,
    node_keys: Vec<NodeKey>,
    nodes: Vec<NodeIdentity>,
    /// Each validator's consensus key, by its place in the network.
    consensus: Vec<dassie_identity::PublicKey>,
    rules: Rules,
    queue: VecDeque<(usize, PeerId, Vec<u8>)>,
    member: Vec<Vec<u8>>,
    submitted: Vec<(usize, Vec<u8>)>,
    /// Whether shares to validator 0 wait in `held` until released.
    hold_shares: bool,
    held: Vec<(PeerId, Vec<u8>)>,
    /// Whether shares to every validator wait in `held_all` until released.
    hold_every_share: bool,
    held_all: Vec<(usize, PeerId, Vec<u8>)>,
    /// How many escrow signatures of withdrawals each validator shared.
    shares_sent: Vec<usize>,
    payouts: usize,
    /// A validator cut off from the others: nothing reaches it or leaves it.
    cut: Option<usize>,
    /// Validators that are behind, with the final block whose state they
    /// asked for.
    behind: Vec<(usize, Box<dassie_hub::consensus::Finalized>)>,
    /// States taken that way.
    caught_up: usize,
    /// Evidence each validator reported.
    evidence: Vec<(usize, dassie_hub::consensus::Evidence)>,
    /// How many operations of its own each validator passed on.
    operations: Vec<usize>,
    /// The height of each payout set each validator signed, in order.
    payout_heights: Vec<(usize, u64)>,
    /// Whether every vote to finalize, finalization and catch-up is lost,
    /// so blocks are notarized and none becomes final.
    no_finality: bool,
    /// Whether a member asks every validator for a block every interval,
    /// as on a busy hub: a hub of version 3 makes one only when wanted
    /// (spec/decisions/blocks-when-wanted.md).
    busy: bool,
    now: u64,
}

impl Network {
    fn new() -> Self {
        Self::with_terms(|_| {})
    }

    /// A network of a hub whose terms `adjust` changes.
    fn with_terms(adjust: impl FnOnce(&mut Terms)) -> Self {
        let sponsor = dassie_identity::TableKeygen::identity_key(&[100; 32]);
        let mut terms = terms(&sponsor);
        adjust(&mut terms);
        let nodes: Vec<IdentityKey> = (1..=4)
            .map(|i| dassie_identity::TableKeygen::identity_key(&[i; 32]))
            .collect();
        let acceptances: Vec<Acceptance> = nodes
            .iter()
            .enumerate()
            .map(|(i, node)| {
                ValidatorKeys::derive(node, TESTNET_NETWORK, &NONCE)
                    .unwrap()
                    .accept(node, &terms, format!("v{i}.example:443"))
                    .unwrap()
            })
            .collect();
        let rules = Rules {
            terms,
            validators: acceptances,
        };
        let validators: Vec<Validator> = nodes
            .iter()
            .map(|node| {
                let keys = ValidatorKeys::derive(node, TESTNET_NETWORK, &NONCE).unwrap();
                Validator::genesis(rules.clone(), keys, &Ed25519Signatures, START, START).unwrap()
            })
            .collect();
        let set = rules.validator_set().unwrap();
        let genesis = Stored::genesis(genesis_block(&rules, START), set);
        let stored = validators
            .iter()
            .map(|v| (genesis.clone(), v.ledger().snapshot()))
            .collect();
        Self {
            validators,
            stored,
            node_keys: nodes
                .iter()
                .map(|n| NodeKey::from_bytes(n.as_bytes()))
                .collect(),
            nodes: nodes.iter().map(IdentityKey::identity).collect(),
            consensus: rules.validators.iter().map(|a| a.consensus).collect(),
            rules,
            queue: VecDeque::new(),
            member: Vec::new(),
            submitted: Vec::new(),
            hold_shares: false,
            held: Vec::new(),
            hold_every_share: false,
            held_all: Vec::new(),
            shares_sent: vec![0; 4],
            payouts: 0,
            cut: None,
            behind: Vec::new(),
            caught_up: 0,
            evidence: Vec::new(),
            operations: vec![0; 4],
            payout_heights: Vec::new(),
            no_finality: false,
            busy: false,
            now: START,
        }
    }

    fn collect(&mut self, from: usize) {
        while let Some(action) = self.validators[from].poll() {
            let sender = PeerId(u64::try_from(from).unwrap());
            match action {
                Action::Validators(bytes) => {
                    match Message::decode_exact(&bytes) {
                        Ok(Message::Operation(_)) => self.operations[from] += 1,
                        Ok(Message::Share { .. }) => self.shares_sent[from] += 1,
                        _ => {}
                    }
                    for to in (0..self.validators.len()).filter(|to| *to != from) {
                        self.queue.push_back((to, sender, bytes.clone()));
                    }
                }
                Action::Validator(key, bytes) => {
                    let to = self.consensus.iter().position(|k| *k == key).unwrap();
                    self.queue.push_back((to, sender, bytes));
                }
                Action::Peer(peer, bytes) if peer == MEMBER => self.member.push(bytes),
                Action::Peer(peer, bytes) => {
                    self.queue
                        .push_back((usize::try_from(peer.0).unwrap(), sender, bytes));
                }
                Action::Submit(blob) => self.submitted.push((from, blob)),
                Action::Payout(set, _) => {
                    self.payouts += 1;
                    self.payout_heights.push((from, set.height));
                }
                Action::Behind(finalized) => self.behind.push((from, finalized)),
                Action::Evidence(evidence) => self.evidence.push((from, *evidence)),
            }
        }
        self.persist(from);
    }

    /// Persists a step as a host does: its batches folded into the stored
    /// consensus state, and the ledger after each final block.
    fn persist(&mut self, from: usize) {
        let (stored, snapshot) = &mut self.stored[from];
        for batch in self.validators[from].take_batches() {
            stored.apply(batch);
        }
        let ledger = self.validators[from].ledger();
        assert_eq!(
            ledger.height(),
            stored.tip.block.height,
            "the ledger and the stored tip are at one height after a step"
        );
        *snapshot = ledger.snapshot();
    }

    /// Restarts validator `index` from what its host persisted, its stored
    /// state read back from its encoding, and its ledger restored against
    /// the root its tip names.
    fn restart(&mut self, index: usize) {
        let (stored, snapshot) = &self.stored[index];
        let stored = Stored::decode_exact(&stored.to_vec()).unwrap();
        assert_eq!(
            &stored, &self.stored[index].0,
            "the stored state round-trips"
        );
        let keys = ValidatorKeys::derive(&self.node_keys[index], TESTNET_NETWORK, &NONCE).unwrap();
        let ledger = if stored.tip.block.height == 0 {
            Ledger::genesis(self.rules.clone(), START).unwrap()
        } else {
            let root = Payload::decode_exact(&stored.tip.block.payload)
                .unwrap()
                .state;
            Ledger::restore(snapshot, &root).unwrap()
        };
        self.validators[index] =
            Validator::resume(keys, &Ed25519Signatures, stored, ledger, self.now).unwrap();
        self.collect(index);
    }

    /// Runs the network for `ms` of time, a millisecond at a time, or at
    /// once to the next timer while nothing is on its way.
    fn run(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            if !self.busy && self.queue.is_empty() {
                let next = self
                    .validators
                    .iter()
                    .filter_map(Validator::poll_timeout)
                    .min()
                    .unwrap_or(end);
                self.now = self.now.max(next.min(end).saturating_sub(1));
            }
            self.now += 1;
            if self.busy && self.now.is_multiple_of(Config::DEFAULT.block_interval_ms) {
                self.wake();
            }
            for i in 0..self.validators.len() {
                if self.validators[i]
                    .poll_timeout()
                    .is_some_and(|at| at <= self.now)
                {
                    self.validators[i].tick(self.now);
                }
                self.collect(i);
            }
            while let Some((to, from, bytes)) = self.queue.pop_front() {
                let sender = usize::try_from(from.0).ok();
                if self.cut.is_some() && (self.cut == Some(to) || self.cut == sender) {
                    continue;
                }
                if self.no_finality && carries_finality(&bytes) {
                    continue;
                }
                let share = matches!(Message::decode_exact(&bytes), Ok(Message::Share { .. }));
                if self.hold_shares && to == 0 && share {
                    self.held.push((from, bytes));
                    continue;
                }
                if self.hold_every_share && share {
                    self.held_all.push((to, from, bytes));
                    continue;
                }
                let node = self.nodes.get(usize::try_from(from.0).unwrap()).copied();
                self.validators[to].handle(self.now, from, node.as_ref(), &bytes);
                self.collect(to);
            }
        }
        for validator in &self.validators {
            validator.check_invariants();
        }
    }

    /// Hands each validator that is behind the state it asked for, from a
    /// validator whose final state is at that block, as a host fetches it.
    fn serve_states(&mut self) {
        for (to, finalized) in core::mem::take(&mut self.behind) {
            let height = finalized.block.height;
            let from = (0..self.validators.len())
                .find(|i| *i != to && self.validators[*i].ledger().height() == height);
            if let Some(from) = from {
                let snapshot = self.validators[from].ledger().snapshot();
                self.validators[to]
                    .catch_up(self.now, *finalized, &snapshot)
                    .unwrap();
                self.caught_up += 1;
                self.collect(to);
            }
        }
    }

    fn attest_all(&mut self, operation: &ValidatorOperation) {
        for i in 0..self.validators.len() {
            self.validators[i].attest(self.now, operation.clone());
            self.collect(i);
        }
    }

    /// A member asks every validator it reaches for a block stamped now.
    fn wake(&mut self) {
        let bytes = Message::Request(Request::Wake { at: self.now }).to_vec();
        let cut = self.cut;
        for i in (0..self.validators.len()).filter(|i| cut != Some(*i)) {
            self.validators[i].handle(self.now, MEMBER, None, &bytes);
            self.collect(i);
        }
    }

    fn request(&mut self, request: &Request) {
        let bytes = Message::Request(request.clone()).to_vec();
        for i in 0..self.validators.len() {
            self.validators[i].handle(self.now, MEMBER, None, &bytes);
            self.collect(i);
        }
    }
}

#[test]
fn validators_agree_and_tell_the_member() {
    let mut net = Network::new();
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(2_000);
    assert!(net.validators.iter().all(|v| v.ledger().escrow().checked));
    let alice = NodeKey::from_bytes(&[31; 32]);
    let deposit = Deposit {
        transaction: Digest([1; 32]),
        ledger: 10,
        amount: 50_000_000,
        sender: [3; 20],
        tag: 0,
        key: Some(alice.public_key()),
    };
    net.attest_all(&ValidatorOperation::AttestDeposit(deposit));
    net.run(2_000);
    let number = net.validators[0]
        .ledger()
        .account_of(&alice.public_key())
        .unwrap();
    assert_eq!(number, AccountNumber(5));

    // Alice asks what touches her account, and sets her disbursal address.
    net.request(&Request::Since {
        account: number,
        from: 1,
    });
    let hub = *net.validators[0].ledger().hub();
    let disbursal = Operation::Member(SignedMemberOperation::sign(
        &hub,
        number,
        0,
        10,
        MemberOperation::SetDisbursal(Destination {
            account: [9; 20],
            tag: None,
        }),
        &alice,
    ));
    net.request(&Request::Submit(disbursal.clone()));
    net.run(2_000);

    // Every validator executed it, and validators at one height agree.
    for validator in &net.validators {
        let account = validator.ledger().account(number).unwrap();
        assert!(account.disbursal.is_some(), "the operation was executed");
        assert!(validator.ledger().height() > 3, "blocks keep coming");
    }
    let top = net
        .validators
        .iter()
        .map(|v| v.ledger().height())
        .min()
        .unwrap();
    let roots: Vec<Digest> = net
        .validators
        .iter()
        .filter(|v| v.ledger().height() == top)
        .map(|v| v.ledger().state_root())
        .collect();
    assert!(
        roots.windows(2).all(|w| w[0] == w[1]),
        "validators disagree"
    );

    // Alice asks again, as her account polls; what three validators
    // signed, she believes.
    net.request(&Request::Since {
        account: number,
        from: 1,
    });
    let set = net.validators[0].ledger().validators().clone();
    let mut agreement = Agreement::new(hub, set, &Ed25519Signatures, 4096);
    let mut agreed = Vec::new();
    for bytes in &net.member {
        let Ok(Message::Statements(list)) = Message::decode_exact(bytes) else {
            panic!("not statements");
        };
        for signed in list {
            if let Some(statement) = agreement.add(signed) {
                agreed.push(statement);
            }
        }
    }
    let executed = agreed.iter().any(|statement| {
        matches!(statement, Statement::Executed { operation, outcome: Outcome::Applied { .. }, .. }
            if *operation == disbursal)
    });
    assert!(executed, "the member learned its operation applied");
    assert!(agreed.iter().any(|s| matches!(s, Statement::Final { .. })));
    assert!(
        !agreed.iter().any(|s| matches!(s, Statement::Issuer { .. })),
        "an XRP hub has no issuer to state"
    );
}

/// What f + 1 validators agreed of the issuer's hold in their answers to
/// the member's `Since`, newest last, read from the messages since the
/// last time.
fn issuer_heard(net: &mut Network, number: AccountNumber) -> Vec<(u64, Option<u64>, bool)> {
    net.member.clear();
    net.request(&Request::Since {
        account: number,
        from: 1,
    });
    let hub = *net.validators[0].ledger().hub();
    let set = net.validators[0].ledger().validators().clone();
    let mut agreement = Agreement::new(hub, set, &Ed25519Signatures, 4096);
    let mut heard = Vec::new();
    for bytes in &net.member {
        let Ok(Message::Statements(list)) = Message::decode_exact(bytes) else {
            panic!("not statements");
        };
        // Each answer ends with the issuer's hold, the hub's version, the
        // escrow state, then its final block.
        let kinds: Vec<&Statement> = list.iter().map(|s| &s.statement).collect();
        let [
            ..,
            Statement::Issuer { height, .. },
            Statement::Protocol { .. },
            Statement::Escrow { .. },
            Statement::Final { height: last, .. },
        ] = kinds.as_slice()
        else {
            panic!("an answer that does not end with the issuer's hold: {kinds:?}");
        };
        assert!(height >= last, "the hold as of the tip");
        for signed in list {
            if let Some(Statement::Issuer {
                height,
                frozen,
                held,
                ..
            }) = agreement.add(signed)
            {
                heard.push((height, frozen, held));
            }
        }
    }
    heard
}

/// A funded member with a disbursal address.
fn member(net: &mut Network, seed: u8) -> (AccountNumber, NodeKey) {
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(1_000);
    let key = NodeKey::from_bytes(&[seed; 32]);
    let deposit = Deposit {
        transaction: Digest([seed; 32]),
        ledger: 10,
        amount: 50_000_000,
        sender: [3; 20],
        tag: 0,
        key: Some(key.public_key()),
    };
    net.attest_all(&ValidatorOperation::AttestDeposit(deposit));
    net.run(1_000);
    let number = net.validators[0]
        .ledger()
        .account_of(&key.public_key())
        .unwrap();
    let hub = *net.validators[0].ledger().hub();
    let disbursal = MemberOperation::SetDisbursal(Destination {
        account: [9; 20],
        tag: None,
    });
    let op = Operation::Member(SignedMemberOperation::sign(
        &hub, number, 0, 10, disbursal, &key,
    ));
    net.request(&Request::Submit(op));
    net.run(1_000);
    (number, key)
}

// spec/designs/settlement-hubs.md#10-consensus: what the engine proves
// against validators that broke the rules reaches the host, to publish. A
// validator that votes for two blocks in one view is named, and no other.
#[test]
fn a_validator_reports_the_evidence_its_engine_finds() {
    use dassie_hub::consensus::wire::Message as Consensus;
    use dassie_hub::consensus::{Vote, VoteKind};
    use dassie_hub::validators::ValidatorIndex;

    let mut net = Network::new();
    let hub = net.rules.id().0;
    let liar = ValidatorKeys::derive(&net.node_keys[2], TESTNET_NETWORK, &NONCE)
        .unwrap()
        .consensus;
    let signer = ValidatorIndex::new(2).unwrap();
    for block in [Digest([1; 32]), Digest([2; 32])] {
        let vote = Vote::sign(
            &Ed25519Signatures,
            &hub,
            &liar,
            signer,
            VoteKind::Notarize,
            (0, 1),
            block,
        );
        let bytes = Message::Consensus(Consensus::Vote(vote).to_vec()).to_vec();
        let node = net.nodes[2];
        net.validators[0].handle(net.now, PeerId(2), Some(&node), &bytes);
        net.collect(0);
    }
    let named: Vec<_> = net
        .evidence
        .iter()
        .map(|(by, evidence)| (*by, evidence.culprits()))
        .collect();
    assert_eq!(
        named,
        [(0, dassie_hub::validators::Signers::NONE.with(signer))]
    );
}

// A validator's operations reach the others each on its own, in any order.
// Should a leader take a later one of a validator's alone, the earlier one,
// a deposit's attestation here, can never execute: each validator attests
// it again, above its last executed sequence, and the deposit is credited.
#[test]
fn an_attestation_a_later_one_passed_is_attested_again() {
    let mut net = Network::new();
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(2_000);
    let deposit = |seed: u8| Deposit {
        transaction: Digest([seed; 32]),
        ledger: 10,
        amount: 50_000_000,
        sender: [3; 20],
        tag: 0,
        key: Some(NodeKey::from_bytes(&[seed; 32]).public_key()),
    };
    // Every validator's attestation of the first deposit is lost on its way
    // to the others; that of the second is not.
    for i in 0..net.validators.len() {
        let now = net.now;
        assert!(net.validators[i].attest(now, ValidatorOperation::AttestDeposit(deposit(41))));
        while net.validators[i].poll().is_some() {}
        net.persist(i);
        net.validators[i].attest(now, ValidatorOperation::AttestDeposit(deposit(42)));
        net.collect(i);
    }
    net.run(4_000);
    let ledger = net.validators[0].ledger();
    for seed in [41, 42] {
        let key = NodeKey::from_bytes(&[seed; 32]).public_key();
        assert!(
            ledger.account_of(&key).is_some(),
            "the deposit of {seed} was credited"
        );
    }
}

/// A deposit to attest, crediting the account of `seed`'s key.
fn deposit_of(seed: u8) -> Deposit {
    Deposit {
        transaction: Digest([seed; 32]),
        ledger: 10,
        amount: 50_000_000,
        sender: [3; 20],
        tag: 0,
        key: Some(NodeKey::from_bytes(&[seed; 32]).public_key()),
    }
}

// A validator that takes a peer's state skips the blocks below it, and
// with them what of its own they executed: done, it is not attested
// again, where it would only take the validator's room in its own pool.
#[test]
fn what_a_caught_up_validator_s_skipped_blocks_executed_is_not_attested_again() {
    let mut net = Network::new();
    net.busy = true;
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(1_000);
    for i in 0..4 {
        let now = net.now;
        assert!(net.validators[i].attest(now, ValidatorOperation::AttestDeposit(deposit_of(51))));
        net.collect(i);
    }
    // Every attestation reaches the others but validator 3, which hears
    // nothing more.
    while let Some((to, from, bytes)) = net.queue.pop_front() {
        if to != 3 {
            let node = net.nodes[usize::try_from(from.0).unwrap()];
            net.validators[to].handle(net.now, from, Some(&node), &bytes);
            net.collect(to);
        }
    }
    net.cut = Some(3);
    let mut runs = 0;
    while net.validators[0].ledger().height() < net.validators[3].ledger().height() + 200 {
        net.run(500);
        runs += 1;
        assert!(runs < 100, "the three others go on alone");
    }
    assert!(
        net.validators[0]
            .ledger()
            .account_of(&NodeKey::from_bytes(&[51; 32]).public_key())
            .is_some(),
        "the others executed its attestation"
    );
    let before = net.operations[3];
    net.cut = None;
    let mut runs = 0;
    while net.validators[3].ledger().height() + 2 < net.validators[0].ledger().height() {
        net.run(100);
        net.serve_states();
        runs += 1;
        assert!(runs < 200, "it catches up");
    }
    assert!(net.caught_up > 0, "through a peer's state");
    net.run(1_000);
    assert_eq!(net.operations[3], before, "nothing of its own signed again");
}

#[test]
fn a_validator_whose_place_moves_still_attests() {
    let mut net = Network::new();
    net.busy = true;
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(1_000);
    // The same validators, in the reverse order: each one's index moves.
    let mut rules = net.rules.clone();
    rules.validators.reverse();
    net.attest_all(&ValidatorOperation::Reconfigure(rules.clone()));
    net.run(1_000);
    let notice = net.validators[0].ledger().terms().timers.reconfigure_notice;
    net.run(notice + 2_000);
    for validator in &net.validators {
        assert_eq!(validator.ledger().rules(), &rules, "the change is in force");
    }
    let key = NodeKey::from_bytes(&[31; 32]);
    let deposit = Deposit {
        transaction: Digest([31; 32]),
        ledger: 10,
        amount: 50_000_000,
        sender: [3; 20],
        tag: 0,
        key: Some(key.public_key()),
    };
    net.attest_all(&ValidatorOperation::AttestDeposit(deposit));
    net.run(1_000);
    for validator in &net.validators {
        assert!(
            validator.ledger().account_of(&key.public_key()).is_some(),
            "attestations count after the change"
        );
    }
}

#[test]
fn shares_from_anyone_but_the_escrow_keys_count_for_nothing() {
    use dassie_xrpl::codec::{Payment, Transact};
    use dassie_xrpl::keys::Wallet;
    let mut net = Network::new();
    let (number, key) = member(&mut net, 31);
    let hub = *net.validators[0].ledger().hub();
    let withdraw = MemberOperation::Withdraw {
        amount: 5_000_000,
        to: Destination {
            account: [9; 20],
            tag: None,
        },
    };
    let op = Operation::Member(SignedMemberOperation::sign(
        &hub, number, 1, 10, withdraw, &key,
    ));
    net.hold_shares = true;
    net.request(&Request::Submit(op));
    net.run(1_000);
    // The withdrawal is final; only validator 0's own share is in. Anyone
    // can sign the payment: q − 1 throwaway keys do.
    let ledger = net.validators[0].ledger();
    let (sequence, withdrawal) = ledger.withdrawals().next().unwrap();
    let payment = dassie_hub::escrow::withdrawal_payment(ledger.rules(), sequence, withdrawal);
    let quorum = ledger.validators().quorum();
    for seed in 0..quorum - 1 {
        let wallet = Wallet::from_seed([u8::try_from(seed).unwrap() + 1; 16]);
        let signer = payment.multi_sign(wallet.account(), &wallet);
        let bytes = Message::Share { sequence, signer }.to_vec();
        net.validators[0].handle(net.now, MEMBER, None, &bytes);
        net.collect(0);
    }
    net.hold_shares = false;
    for (from, bytes) in std::mem::take(&mut net.held) {
        net.queue.push_back((0, from, bytes));
    }
    net.run(100);
    let escrow_keys: Vec<[u8; 33]> = net.validators[0]
        .ledger()
        .rules()
        .validators
        .iter()
        .map(|a| a.escrow)
        .collect();
    let mine: Vec<&Vec<u8>> = net
        .submitted
        .iter()
        .filter(|(from, _)| *from == 0)
        .map(|(_, blob)| blob)
        .collect();
    assert_eq!(mine.len(), 1, "validator 0 gathered a quorum once");
    let payment = Payment::decode(mine[0]).unwrap();
    assert!(payment.signatures_valid());
    let dassie_xrpl::codec::Signing::Multi(signers) = payment.signing() else {
        panic!("not multi-signed");
    };
    assert_eq!(signers.len(), quorum);
    assert!(
        signers
            .iter()
            .all(|s| escrow_keys.contains(s.signing_pub_key.as_bytes())),
        "only validators' escrow keys sign"
    );
}

#[test]
fn a_withdrawal_is_signed_by_a_quorum_and_the_hub_pays_out_at_its_end() {
    let mut net = Network::new();
    let (number, key) = member(&mut net, 31);
    let hub = *net.validators[0].ledger().hub();
    let withdraw = MemberOperation::Withdraw {
        amount: 5_000_000,
        to: Destination {
            account: [9; 20],
            tag: None,
        },
    };
    let op = Operation::Member(SignedMemberOperation::sign(
        &hub, number, 1, 10, withdraw, &key,
    ));
    net.request(&Request::Submit(op));
    net.run(1_000);
    assert!(
        !net.submitted.is_empty(),
        "no validator gathered a quorum of signatures"
    );
    // Validators that gathered different quorums submit the same
    // transaction with different signers; the ledger applies one.
    use dassie_xrpl::codec::{Payment, Transact};
    let payloads: Vec<Vec<u8>> = net
        .submitted
        .iter()
        .map(|(_, blob)| {
            let payment = Payment::decode(blob).unwrap();
            assert!(payment.signatures_valid());
            payment.multi_signing_payload(dassie_xrpl::AccountId([0; 20]))
        })
        .collect();
    assert!(payloads.windows(2).all(|w| w[0] == w[1]));

    net.attest_all(&ValidatorOperation::Shutdown);
    net.run(1_000);
    let notice = net.validators[0].ledger().terms().timers.shutdown_notice;
    net.run(notice + 1_000);
    assert_eq!(
        net.validators[0].ledger().phase(),
        dassie_hub::ledger::Phase::Ended
    );
    assert_eq!(net.payouts, 4, "every validator signs the payout set once");
}

/// How many messages validator 0 sends back to `from` for `bytes`.
fn answers(net: &mut Network, from: PeerId, node: Option<&NodeIdentity>, bytes: &[u8]) -> usize {
    net.validators[0].handle(net.now, from, node, bytes);
    let mut count = 0;
    while let Some(action) = net.validators[0].poll() {
        if matches!(action, Action::Peer(to, _) if to == from) {
            count += 1;
        }
    }
    count
}

#[test]
fn only_validators_are_served_catch_up() {
    let mut net = Network::new();
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(1_000);
    let fetch = dassie_hub::consensus::wire::Message::Fetch(dassie_hub::consensus::wire::Fetch {
        height: 0,
        epoch: 0,
        view: 1,
    });
    let bytes = Message::Consensus(fetch.to_vec()).to_vec();
    let stranger = NodeIdentity::new(
        NodeKey::from_bytes(&[99; 32]).public_key(),
        SlhDsaPublicKey::from_bytes([99; 32]),
    );
    assert_eq!(answers(&mut net, MEMBER, None, &bytes), 0);
    assert_eq!(answers(&mut net, MEMBER, Some(&stranger), &bytes), 0);
    let validator = net.nodes[1];
    assert!(answers(&mut net, PeerId(1), Some(&validator), &bytes) > 0);
}

// A validator further behind than peers keep blocks takes the state after
// a final block from a peer, checked against the block's root, and goes on
// from there (spec/areas/hubs.md#the-validators-service).
#[test]
fn a_validator_far_behind_takes_a_peers_state_and_goes_on() {
    let mut net = Network::new();
    net.busy = true;
    net.run(100);
    net.cut = Some(3);
    // The others finalize more blocks than they keep for catching up.
    let mut runs = 0;
    while net.validators[0].ledger().height() < net.validators[3].ledger().height() + 200 {
        net.run(500);
        runs += 1;
        assert!(runs < 100, "the three others go on alone");
    }
    let behind_at = net.validators[3].ledger().height();
    net.cut = None;
    let mut runs = 0;
    while net.validators[3].ledger().height() + 2 < net.validators[0].ledger().height() {
        net.run(100);
        net.serve_states();
        runs += 1;
        assert!(runs < 200, "it catches up");
    }
    assert!(net.validators[3].ledger().height() > behind_at + 200);
    assert!(net.caught_up > 0, "through a peer's state");
    // It takes part again: blocks keep becoming final with it in step.
    let height = net.validators[0].ledger().height();
    net.cut = Some(0);
    net.run(3_000);
    assert!(
        net.validators[3].ledger().height() > height,
        "a quorum with it"
    );
}

// spec/designs/settlement-hubs.md#9-shutdown, "Passing views around": a
// validator that stalled behind the others learns of their later final
// block from them, though none of them votes any more, and signs that
// block's payout set too, so that they all come to sign one.
#[test]
fn validators_that_stalled_apart_come_to_sign_one_payout_set() {
    let mut net = Network::new();
    net.busy = true;
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(2_000);
    // Validator 3 falls behind; the others go on without it.
    net.cut = Some(3);
    net.run(2_000);
    let behind = net.validators[3].ledger().height();
    let ahead = net.validators[0].ledger().height();
    assert!(ahead > behind + 3, "{behind} {ahead}");
    // Then the hub stalls: nothing is final for longer than the rules'
    // stall, and every validator declares it.
    let stall = net.rules.terms.timers.stall;
    net.no_finality = true;
    net.now += stall + 1;
    net.run(1);
    assert!(net.validators.iter().all(|v| v.engine().is_stalled()));
    assert!(net.payout_heights.contains(&(3, behind)));
    // Once validator 3 hears from the others again, it learns of their
    // last final block, and signs that block's payout set too.
    net.cut = None;
    net.no_finality = false;
    let mut runs = 0;
    while net.validators[3].ledger().height() < ahead {
        net.run(500);
        runs += 1;
        assert!(runs < 100, "it learns of the later final block");
    }
    net.run(100);
    let top = net.validators[0].ledger().height();
    assert_eq!(net.validators[3].ledger().height(), top);
    let signed: Vec<u64> = net
        .payout_heights
        .iter()
        .filter(|(index, _)| *index == 3)
        .map(|(_, height)| *height)
        .collect();
    assert_eq!(signed, [behind, top], "never an earlier one after a later");
    for v in &net.validators {
        v.check_invariants();
    }
}

// A validator that stalled alone and hears again from a hub that carries
// on without it signs no later payout set while the hub goes on: each
// would be a whole set, and a bundle written, at every block it learns of.
// Once the hub stops too, it signs the set of the hub's last block, once.
#[test]
fn a_validator_that_stalled_alone_signs_no_set_while_the_hub_goes_on() {
    let mut net = Network::new();
    net.busy = true;
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(2_000);
    net.cut = Some(3);
    net.run(1_000);
    // Its clock alone runs past the stall: it declares the hub stalled.
    let stall = net.rules.terms.timers.stall;
    let later = net.now + stall + 1;
    net.validators[3].tick(later);
    net.collect(3);
    assert!(net.validators[3].engine().is_stalled());
    let signed = |net: &Network| net.payout_heights.iter().filter(|(v, _)| *v == 3).count();
    assert_eq!(signed(&net), 1);
    // The others carry on, and it hears from them again.
    net.cut = None;
    let height = net.validators[0].ledger().height();
    net.run(5_000);
    assert!(
        net.validators[0].ledger().height() > height + 10,
        "the hub goes on"
    );
    assert!(
        net.validators[3].ledger().height() > height + 10,
        "it learns of their blocks"
    );
    assert_eq!(signed(&net), 1, "no set while the hub goes on");
    // The hub stops: its last block grows older than the stall.
    net.no_finality = true;
    net.now += stall + 1;
    net.run(1);
    let top = net.validators[3].ledger().height();
    assert_eq!(
        net.payout_heights.iter().rfind(|(v, _)| *v == 3),
        Some(&(3, top)),
        "the set of the hub's last block"
    );
    assert_eq!(signed(&net), 2);
}

/// A delivery that shows validator `to` another block finalized at its own
/// last final height, signed by a quorum of the others: what a validator
/// on one side of a fork is shown of the other.
fn another_finalized_at_the_tip(net: &Network, to: usize) -> Vec<u8> {
    use dassie_hub::consensus::wire::{Certified, Delivery, Message as Consensus};
    use dassie_hub::consensus::{Certificate, Vote, VoteKind};
    use dassie_hub::validators::{Signers, ValidatorIndex};

    let hub = net.rules.id().0;
    let tip = net.validators[to].engine().tip().clone();
    assert!(tip.finalization.is_some(), "finalized by its own votes");
    let mut other = tip.block.clone();
    other.timestamp_ms += 1;
    let digest = other.digest(&hub);
    let mut signers = Signers::NONE;
    let mut signatures = Vec::new();
    for index in (0..4).filter(|index| *index != to) {
        let key = ValidatorKeys::derive(&net.node_keys[index], TESTNET_NETWORK, &NONCE)
            .unwrap()
            .consensus;
        let signer = ValidatorIndex::new(index).unwrap();
        let view = (other.epoch, other.view);
        let vote = Vote::sign(
            &Ed25519Signatures,
            &hub,
            &key,
            signer,
            VoteKind::Finalize,
            view,
            digest,
        );
        signers = signers.with(signer);
        signatures.push(vote.signature);
    }
    let finalization = Certificate {
        kind: VoteKind::Finalize,
        epoch: other.epoch,
        view: other.view,
        block: digest,
        signers,
        signatures,
    };
    let delivery = Consensus::Delivery(Delivery {
        certified: vec![Certified {
            certificate: finalization,
            block: Some(other),
        }],
        ..Delivery::default()
    });
    Message::Consensus(delivery.to_vec()).to_vec()
}

// A validator that knows of a fork and falls further behind than peers keep
// blocks loads no later state while it runs, which may be of the other
// side; a restart lifts that, as one on the side the hub goes on with
// needs, and it catches up. That it signs no payout set outlives the
// restart.
#[test]
fn a_validator_that_knows_of_a_fork_catches_up_after_a_restart() {
    let mut net = Network::new();
    net.busy = true;
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(2_000);
    let bytes = another_finalized_at_the_tip(&net, 3);
    let node = net.nodes[0];
    net.validators[3].handle(net.now, PeerId(0), Some(&node), &bytes);
    net.collect(3);
    assert!(net.validators[3].engine().is_forked());
    net.cut = Some(3);
    let mut runs = 0;
    while net.validators[0].ledger().height() < net.validators[3].ledger().height() + 200 {
        net.run(500);
        runs += 1;
        assert!(runs < 100, "the three others go on alone");
    }
    let behind_at = net.validators[3].ledger().height();
    net.cut = None;
    for _ in 0..2_000 {
        net.run(1);
        net.serve_states();
    }
    assert_eq!(net.caught_up, 0, "no state while it runs");
    assert_eq!(net.validators[3].ledger().height(), behind_at);
    net.restart(3);
    // A millisecond at a time, so a peer is still at the block it named
    // when its state is served.
    let mut runs = 0;
    while net.validators[3].ledger().height() + 2 < net.validators[0].ledger().height() {
        net.run(1);
        net.serve_states();
        runs += 1;
        assert!(runs < 20_000, "it catches up");
    }
    assert!(net.caught_up > 0, "through a peer's state");
    assert!(net.validators[3].engine().is_forked());
    // The hub stalls: the others sign its payout set, it does not.
    let stall = net.rules.terms.timers.stall;
    net.no_finality = true;
    net.now += stall + 1;
    net.run(1);
    assert!(net.validators.iter().all(|v| v.engine().is_stalled()));
    let signed: Vec<usize> = net.payout_heights.iter().map(|(v, _)| *v).collect();
    assert!(signed.contains(&0));
    assert!(!signed.contains(&3), "no payout set from it");
}

// spec/areas/hubs.md#consensus, "A fork leaves evidence when a validator
// catches up": a validator shown another block finalized at its own final
// height is on one side of a fork that more than f faulty validators made.
// It reports it once however often it is shown it, and signs no payout set
// when it stalls, not even after a restart: with the colluders' signatures
// its own would make a quorum for a block the hub did not go on from.
#[test]
fn a_validator_on_a_fork_signs_no_payout_set() {
    let mut net = Network::new();
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(2_000);
    let bytes = another_finalized_at_the_tip(&net, 0);
    net.cut = Some(0);
    let node = net.nodes[1];
    let reported = |net: &Network| net.evidence.iter().filter(|(by, _)| *by == 0).count();
    net.validators[0].handle(net.now, PeerId(1), Some(&node), &bytes);
    net.collect(0);
    assert!(net.validators[0].engine().is_forked());
    // Two finalizations of one height, and two certificates of one view.
    let first = reported(&net);
    assert_eq!(first, 2);
    for _ in 0..3 {
        net.validators[0].handle(net.now, PeerId(1), Some(&node), &bytes);
        net.collect(0);
    }
    assert_eq!(reported(&net), first, "reported once");
    // It finalizes nothing more, and declares the hub stalled.
    let stall = net.rules.terms.timers.stall;
    net.now += stall + 1;
    net.validators[0].tick(net.now);
    net.collect(0);
    assert!(net.validators[0].engine().is_stalled());
    let signed = |net: &Network| net.payout_heights.iter().any(|(v, _)| *v == 0);
    assert!(!signed(&net), "no payout set of its side of the fork");
    // A restart keeps that it is on a fork.
    net.restart(0);
    net.now += 1;
    net.validators[0].tick(net.now);
    net.collect(0);
    assert!(net.validators[0].engine().is_forked());
    assert!(!signed(&net), "not after a restart either");
}

// A state that is not the one the block names is refused, and nothing
// changes.
#[test]
fn a_state_that_is_not_the_blocks_is_refused() {
    let mut net = Network::new();
    net.busy = true;
    net.run(100);
    net.cut = Some(3);
    let mut runs = 0;
    while net.validators[0].ledger().height() < net.validators[3].ledger().height() + 200 {
        net.run(500);
        runs += 1;
        assert!(runs < 100);
    }
    net.cut = None;
    let mut runs = 0;
    while net.behind.is_empty() {
        net.run(100);
        runs += 1;
        assert!(runs < 200, "it learns it is behind");
    }
    let (to, finalized) = net.behind.remove(0);
    let before = net.validators[to].ledger().clone();
    // The state of another height.
    let wrong = before.snapshot();
    assert_eq!(
        net.validators[to].catch_up(net.now, *finalized, &wrong),
        Err(dassie_hub::service::CatchUpError::State)
    );
    assert_eq!(net.validators[to].ledger(), &before);
}

/// Whether a message is a vote to finalize, a finalization, or catch-up,
/// which carries finalizations.
fn carries_finality(bytes: &[u8]) -> bool {
    use dassie_hub::consensus::VoteKind;
    use dassie_hub::consensus::wire::Message as Consensus;
    let Ok(Message::Consensus(inner)) = Message::decode_exact(bytes) else {
        return false;
    };
    match Consensus::decode_message(&inner) {
        Ok(Consensus::Vote(vote)) => vote.kind == VoteKind::Finalize,
        Ok(Consensus::Certificate(certificate)) => certificate.kind == VoteKind::Finalize,
        Ok(Consensus::Fetch(_) | Consensus::Delivery(_)) => true,
        _ => false,
    }
}

// Validators keep the states of a bounded number of blocks not yet final
// (`MAX_EXECUTED`), and the engine verifies again what they let go of: a
// long run of notarized blocks none of which became final ends once votes
// to finalize arrive again (spec/areas/hubs.md#consensus).
#[test]
fn finality_returns_after_more_blocks_than_validators_keep_states_of() {
    let mut net = Network::new();
    net.busy = true;
    net.run(100);
    let final_height = net.validators[0].ledger().height();
    let view = net.validators[0].engine().view();
    net.no_finality = true;
    // A hundred views: more than the states a validator keeps, fewer than
    // the rounds the engine keeps.
    net.run(10_000);
    assert_eq!(
        net.validators[0].ledger().height(),
        final_height,
        "nothing became final"
    );
    let views = net.validators[0].engine().view() - view;
    assert!(
        views > 70,
        "more blocks notarized than states kept: {views} views"
    );
    net.no_finality = false;
    net.run(5_000);
    for validator in &net.validators {
        assert!(
            validator.ledger().height() > final_height + 70,
            "final again: {}",
            validator.ledger().height()
        );
    }
}

#[test]
fn a_validator_resumes_from_what_its_host_persisted() {
    let mut net = Network::new();
    net.busy = true;
    let (number, key) = member(&mut net, 31);
    let before = net.validators[2].ledger().height();
    assert!(before > 3, "blocks became final");
    // Validator 2 crashes: whatever it had not persisted is gone. It comes
    // back from its stored state and its last snapshot.
    net.restart(2);
    assert_eq!(net.validators[2].ledger().height(), before);
    net.run(1_000);
    let hub = *net.validators[0].ledger().hub();
    let disbursal = MemberOperation::SetDisbursal(Destination {
        account: [8; 20],
        tag: None,
    });
    let op = Operation::Member(SignedMemberOperation::sign(
        &hub, number, 1, 10, disbursal, &key,
    ));
    net.request(&Request::Submit(op));
    net.run(1_000);
    for validator in &net.validators {
        let account = validator.ledger().account(number).unwrap();
        assert_eq!(account.disbursal.unwrap().account, [8; 20]);
    }
    assert!(net.validators[2].ledger().height() > before + 3);

    // Every validator restarts at once, from what each persisted, and the
    // hub goes on.
    for index in 0..4 {
        net.restart(index);
    }
    let height = net.validators[0].ledger().height();
    net.run(2_000);
    assert!(
        net.validators
            .iter()
            .all(|v| v.ledger().height() > height + 3)
    );

    // A restarted validator vouches for nothing from before it: a member
    // reads its state anew.
    net.member.clear();
    net.request(&Request::Since {
        account: number,
        from: 1,
    });
    assert_eq!(net.member.len(), 4);
    for bytes in &net.member {
        let Ok(Message::Statements(list)) = Message::decode_exact(bytes) else {
            panic!("not statements");
        };
        // Nothing but that, the hub's version, and the escrow state.
        assert!(list.iter().all(|s| matches!(
            s.statement,
            Statement::Trimmed { .. }
                | Statement::Protocol { .. }
                | Statement::Escrow { .. }
        )));
    }
}

#[test]
fn what_a_host_did_not_write_together_does_not_resume() {
    let mut net = Network::new();
    member(&mut net, 31);
    let (stored, snapshot) = net.stored[1].clone();
    let root = Payload::decode_exact(&stored.tip.block.payload)
        .unwrap()
        .state;
    let ledger = Ledger::restore(&snapshot, &root).unwrap();
    let keys = || ValidatorKeys::derive(&net.node_keys[1], TESTNET_NETWORK, &NONCE).unwrap();
    // A snapshot of another height than the tip's.
    let mut ahead = stored.clone();
    ahead.tip.block.height += 1;
    assert_eq!(
        Validator::resume(keys(), &Ed25519Signatures, ahead, ledger.clone(), net.now).err(),
        Some(ResumeError::Height)
    );
    // Of the same height, but another state.
    let mut other = stored.clone();
    other.tip.block.payload = Vec::new();
    assert_eq!(
        Validator::resume(keys(), &Ed25519Signatures, other, ledger.clone(), net.now).err(),
        Some(ResumeError::State)
    );
    // Keys that are no validator's of the hub.
    let stranger =
        ValidatorKeys::derive(&NodeKey::from_bytes(&[99; 32]), TESTNET_NETWORK, &NONCE).unwrap();
    assert_eq!(
        Validator::resume(stranger, &Ed25519Signatures, stored, ledger, net.now).err(),
        Some(ResumeError::NotAValidator)
    );
}

/// `terms` as a DSUSD hub's: the token, no ledger fee but the least gas in
/// its place, and a least payout of a millionth.
fn token(terms: &mut Terms) {
    terms.asset = dassie_hub::rules::Asset::Token {
        currency: dassie_xrpl::dsusd::CURRENCY,
        issuer: dassie_xrpl::dsusd::ISSUER,
    };
    terms.fees.gas = dassie_hub::rules::LEAST_TOKEN_GAS_DROPS;
    terms.fees.ledger = 0;
    terms.fees.least_payout = 1;
}

/// The issuer's hold on the escrow as of `ledger`: frozen or not.
fn issuer(ledger: u32, frozen: bool) -> ValidatorOperation {
    ValidatorOperation::AttestIssuer(dassie_hub::operation::Issuer {
        ledger,
        frozen,
        fee: false,
    })
}

/// A quorum of the validators (every one) attests that the issuer froze
/// the escrow's line, or thawed it, and the hub runs until it is final.
fn attest_issuer(net: &mut Network, ledger: u32, frozen: bool) {
    net.attest_all(&issuer(ledger, frozen));
    net.run(1_000);
    for validator in &net.validators {
        assert_eq!(validator.ledger().issuer().holds(), frozen);
        assert_eq!(validator.ledger().frozen().is_some(), frozen);
    }
}

/// The issuer's hold each validator's answer to `Since` ends with, before
/// the hub's version and its final block.
fn issuer_told(net: &mut Network, account: AccountNumber) -> Vec<Statement> {
    net.member.clear();
    net.request(&Request::Since { account, from: 1 });
    assert_eq!(net.member.len(), 4, "each answers in one message");
    net.member
        .iter()
        .map(|bytes| {
            let Ok(Message::Statements(list)) = Message::decode_exact(bytes) else {
                panic!("not statements");
            };
            let [.., issuer, version, escrow, last] = list.as_slice() else {
                panic!("too short");
            };
            assert!(matches!(version.statement, Statement::Protocol { .. }));
            assert!(matches!(escrow.statement, Statement::Escrow { .. }));
            assert!(matches!(last.statement, Statement::Final { .. }));
            issuer.statement.clone()
        })
        .collect()
}

// spec/areas/hubs.md#a-frozen-hub: a token hub's validators state the
// issuer's hold in every answer to `Since`, so members read a freeze and
// its thaw from what f + 1 of them sign alike.
#[test]
fn a_token_hubs_validators_tell_members_of_a_freeze() {
    let mut net = Network::with_terms(token);
    let (number, _) = member(&mut net, 31);
    for told in issuer_told(&mut net, number) {
        assert!(matches!(
            told,
            Statement::Issuer {
                frozen: None,
                held: false,
                ..
            }
        ));
    }
    attest_issuer(&mut net, 20, true);
    let frozen = net.validators[0].ledger().frozen();
    let told = issuer_told(&mut net, number);
    assert!(told.iter().all(|t| *t == told[0]), "all alike");
    assert!(matches!(
        told[0],
        Statement::Issuer { frozen: f, held: true, .. } if f == frozen && f.is_some()
    ));
    attest_issuer(&mut net, 21, false);
    for told in issuer_told(&mut net, number) {
        assert!(matches!(
            told,
            Statement::Issuer {
                frozen: None,
                held: false,
                ..
            }
        ));
    }
}

// spec/areas/hubs.md#a-frozen-hub: a token hub's validators end every
// answer to `Since` with the issuer's hold as of the tip, so a member hears
// of a freeze, and since which block's stamp, from what f + 1 of them sign,
// and of the thaw alike.
#[test]
fn a_member_hears_of_a_freeze_and_the_thaw_in_its_answers() {
    let mut net = Network::with_terms(token);
    let (number, _) = member(&mut net, 31);
    let before = issuer_heard(&mut net, number);
    assert_eq!(before.last().map(|h| (h.1, h.2)), Some((None, false)));

    attest_issuer(&mut net, 20, true);
    let stamp = net.validators[0].ledger().frozen();
    assert!(stamp.is_some());
    let frozen = issuer_heard(&mut net, number);
    let (height, since, held) = *frozen.last().expect("the freeze agreed");
    assert_eq!(
        (since, held),
        (stamp, true),
        "frozen since the block's stamp"
    );
    assert!(height >= before.last().unwrap().0);

    attest_issuer(&mut net, 21, false);
    let thawed = issuer_heard(&mut net, number);
    let (later, since, held) = *thawed.last().expect("the thaw agreed");
    assert_eq!((since, held), (None, false), "thawed");
    assert!(later > height);
}

// spec/decisions/token-hubs.md: while the issuer holds a token hub's
// escrow, no validator signs a withdrawal or submits one a quorum signed,
// shares signed before the freeze included: its Payment would fail on the
// frozen line and use the escrow's sequence. After the thaw each signs
// what it had not, and the withdrawal goes to the XRP Ledger.
#[test]
fn a_frozen_token_hub_signs_and_submits_no_withdrawal_until_the_thaw() {
    let mut net = Network::with_terms(token);
    let (number, key) = member(&mut net, 31);
    let hub = *net.validators[0].ledger().hub();
    let withdraw = MemberOperation::Withdraw {
        amount: 5_000_000,
        to: Destination {
            account: [9; 20],
            tag: None,
        },
    };
    let op = Operation::Member(SignedMemberOperation::sign(
        &hub, number, 1, 10, withdraw, &key,
    ));
    // Each validator signs the withdrawal it sequenced, but its share
    // reaches no other before the freeze.
    net.hold_every_share = true;
    net.request(&Request::Submit(op));
    net.run(1_000);
    assert_eq!(net.validators[0].ledger().withdrawals().count(), 1);
    assert_eq!(net.shares_sent, [1; 4], "each signed it once");
    attest_issuer(&mut net, 20, true);

    // The shares arrive during the freeze, and validator 3 forgets its own
    // in a restart: nothing is submitted, and nothing signed again.
    net.restart(3);
    for (to, from, bytes) in std::mem::take(&mut net.held_all) {
        net.queue.push_back((to, from, bytes));
    }
    net.hold_every_share = false;
    net.run(2_000);
    assert!(net.submitted.is_empty(), "nothing submitted while frozen");
    assert_eq!(net.shares_sent, [1; 4], "nothing signed while frozen");

    // The thaw: validator 3 signs again, and the withdrawal goes out.
    attest_issuer(&mut net, 21, false);
    assert_eq!(net.shares_sent, [1, 1, 1, 2]);
    assert!(!net.submitted.is_empty(), "submitted after the thaw");
    use dassie_xrpl::codec::{Payment, Transact};
    for (_, blob) in &net.submitted {
        assert!(Payment::decode(blob).unwrap().signatures_valid());
    }
    let mut who: Vec<usize> = net.submitted.iter().map(|(from, _)| *from).collect();
    who.sort_unstable();
    who.dedup();
    assert_eq!(who.len(), net.submitted.len(), "each submits it once");
}

// spec/decisions/token-hubs.md: a stall while the issuer holds the escrow
// pays out after the thaw. Validators that stall together at a frozen
// block sign no payout set; one that stalled alone at a frozen block signs
// none until it learns of a block that thawed the hub.
#[test]
fn a_stall_while_frozen_signs_no_payout_set_until_a_thaw() {
    let stall = Network::with_terms(token).rules.terms.timers.stall;

    // The whole hub stalls while frozen.
    let mut net = Network::with_terms(token);
    net.busy = true;
    member(&mut net, 31);
    attest_issuer(&mut net, 20, true);
    net.no_finality = true;
    net.now += stall + 1;
    net.run(1_000);
    assert!(net.validators.iter().all(|v| v.engine().is_stalled()));
    assert!(net.payout_heights.is_empty(), "no set while frozen");

    // Validator 3 stalls alone while frozen; the others thaw the hub.
    let mut net = Network::with_terms(token);
    net.busy = true;
    member(&mut net, 31);
    attest_issuer(&mut net, 20, true);
    net.cut = Some(3);
    net.run(1_000);
    let later = net.now + stall + 1;
    net.validators[3].tick(later);
    net.collect(3);
    assert!(net.validators[3].engine().is_stalled());
    assert!(net.payout_heights.is_empty(), "no set while frozen");
    for i in 0..3 {
        net.validators[i].attest(net.now, issuer(21, false));
        net.collect(i);
    }
    net.run(1_000);
    assert!(!net.validators[0].ledger().issuer().holds());
    assert!(net.validators[3].ledger().issuer().holds());
    assert!(net.payout_heights.is_empty());
    net.cut = None;
    net.run(5_000);
    assert!(
        !net.validators[3].ledger().issuer().holds(),
        "it learns of the thaw"
    );
    let signed: Vec<u64> = net
        .payout_heights
        .iter()
        .filter(|(v, _)| *v == 3)
        .map(|(_, height)| *height)
        .collect();
    assert_eq!(signed.len(), 1, "one set, of a thawed block: {signed:?}");
    assert_eq!(net.payout_heights.len(), 1, "the others carry on");
}

// spec/areas/hubs.md#the-validators-service: a freeze credits no deposit,
// so each validator's share of the pending table fills and the deposits
// after it fail for want of room. Each validator attests them again after
// the thaw, and every deposit is credited once.
#[test]
fn deposits_a_freeze_left_without_room_are_credited_once_after_the_thaw() {
    let mut net = Network::with_terms(token);
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(1_000);
    attest_issuer(&mut net, 20, true);
    let share = usize::try_from(net.rules.terms.limits.pending_deposits).unwrap() / 4;
    let count = share + 6;
    let amount = 50_000_000;
    let keys: Vec<NodeKey> = (0..count)
        .map(|i| NodeKey::from_bytes(&[u8::try_from(i).unwrap() + 40; 32]))
        .collect();
    for (i, key) in keys.iter().enumerate() {
        let deposit = Deposit {
            transaction: Digest([u8::try_from(i).unwrap() + 40; 32]),
            ledger: 30,
            amount,
            sender: [3; 20],
            tag: 0,
            key: Some(key.public_key()),
        };
        net.attest_all(&ValidatorOperation::AttestDeposit(deposit));
        net.run(200);
    }
    net.run(1_000);
    let ledger = net.validators[0].ledger();
    assert_eq!(ledger.supply(), 0, "nothing credited while frozen");
    assert_eq!(
        ledger.deposit_room(dassie_hub::validators::ValidatorIndex::new(0).unwrap()),
        0,
        "the share is full"
    );

    attest_issuer(&mut net, 21, false);
    net.run(2_000);
    for validator in &net.validators {
        let ledger = validator.ledger();
        for key in &keys {
            assert!(ledger.account_of(&key.public_key()).is_some());
        }
        assert_eq!(
            ledger.supply(),
            amount * u64::try_from(count).unwrap(),
            "each credited once"
        );
    }
}

// spec/decisions/blocks-when-wanted.md: a hub of version 3 makes a block
// only when one is wanted, and at least every heartbeat, so a quiet hub
// is never judged stalled.
#[test]
fn a_quiet_hub_makes_a_block_every_heartbeat_and_never_stalls() {
    let mut net = Network::new();
    let stall = net.rules.terms.timers.stall;
    net.run(stall + 60_000);
    let beats = (stall + 60_000) / Config::DEFAULT.heartbeat_ms;
    for v in &net.validators {
        assert!(!v.engine().is_stalled());
        let height = v.ledger().height();
        assert!(
            height + 1 >= beats && height <= beats,
            "{height} of {beats}"
        );
        assert_eq!(v.engine().stats().nullifies, 0);
    }
    assert_eq!(net.payouts, 0);
}

#[test]
fn a_wake_brings_one_block_stamped_at_or_after_it() {
    let mut net = Network::new();
    net.run(15_000);
    let before = net.validators[0].ledger().height();
    let at = net.now;
    net.request(&Request::Wake { at });
    net.run(Config::DEFAULT.block_interval_ms + 3 * Config::DEFAULT.max_delay_ms);
    for v in &net.validators {
        assert_eq!(v.ledger().height(), before + 1);
        assert!(v.ledger().timestamp() >= at);
    }
    // That block is all it asked for.
    net.run(5_000);
    for v in &net.validators {
        assert_eq!(v.ledger().height(), before + 1);
    }
}

#[test]
fn work_after_a_quiet_spell_is_final_at_once() {
    let mut net = Network::new();
    net.run(600_000);
    let before = net.validators[0].ledger().height();
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    // The block's parent is long past its interval: it is proposed at once,
    // and final three message delays later.
    net.run(3 * Config::DEFAULT.max_delay_ms);
    for v in &net.validators {
        assert_eq!(v.ledger().height(), before + 1);
    }
}

#[test]
fn a_hub_of_version_2_makes_a_block_every_interval() {
    let mut net = Network::with_terms(|terms| terms.version = 2);
    net.run(10_000);
    for v in &net.validators {
        assert!(v.ledger().height() >= 80, "{}", v.ledger().height());
    }
}

#[test]
fn a_validator_restarted_in_a_quiet_hub_times_out_no_view() {
    let mut net = Network::new();
    net.run(15_000);
    // It lost the states of blocks not final, and asks nothing of them.
    net.restart(2);
    net.run(30_000);
    for v in &net.validators {
        assert_eq!(v.engine().stats().nullifies, 0);
        assert!(v.ledger().height() >= 4, "{}", v.ledger().height());
    }
}

/// Sends `request` to validators `to` only, as a member that reaches some
/// of them, or an adversary, does.
fn request_some(net: &mut Network, to: &[usize], request: &Request) {
    let bytes = Message::Request(request.clone()).to_vec();
    for &i in to {
        net.validators[i].handle(net.now, MEMBER, None, &bytes);
        net.collect(i);
    }
}

/// The two validators of a quiet hub that do not lead its view, and are
/// more than n − q: what a wake or an operation sent to them alone arms.
fn not_leading(net: &Network) -> Vec<usize> {
    let engine = net.validators[0].engine();
    let leader = engine.leader(engine.view()).unwrap().get();
    (0..4).filter(|i| *i != leader).take(2).collect()
}

fn nullifies(net: &Network) -> u64 {
    net.validators
        .iter()
        .map(|v| v.engine().stats().nullifies)
        .sum()
}

// spec/decisions/blocks-when-wanted.md: a wake that reaches some validators
// only, not the leader, never kills the quiet view: they pass it on to the
// leader, which proposes before their timers run out.
#[test]
fn a_wake_to_some_validators_reaches_the_leader_and_costs_no_view() {
    let mut net = Network::new();
    net.run(15_000);
    let before = net.validators[0].ledger().height();
    let to = not_leading(&net);
    let at = net.now;
    request_some(&mut net, &to, &Request::Wake { at });
    net.run(Config::DEFAULT.block_interval_ms + 3 * Config::DEFAULT.max_delay_ms);
    for v in &net.validators {
        assert_eq!(v.ledger().height(), before + 1);
    }
    assert_eq!(nullifies(&net), 0);
}

#[test]
fn an_operation_sent_to_some_validators_reaches_the_leader_and_costs_no_view() {
    let mut net = Network::new();
    let (number, key) = member(&mut net, 41);
    net.run(15_000);
    let before = net.validators[0].ledger().height();
    let hub = *net.validators[0].ledger().hub();
    let sequence = net.validators[0].ledger().account(number).unwrap().sequence;
    let disbursal = MemberOperation::SetDisbursal(Destination {
        account: [8; 20],
        tag: None,
    });
    let op = Operation::Member(SignedMemberOperation::sign(
        &hub, number, sequence, 10, disbursal, &key,
    ));
    let to = not_leading(&net);
    request_some(&mut net, &to, &Request::Submit(op));
    net.run(Config::DEFAULT.block_interval_ms + 3 * Config::DEFAULT.max_delay_ms);
    for v in &net.validators {
        assert_eq!(v.ledger().height(), before + 1);
        assert_eq!(v.ledger().account(number).unwrap().sequence, sequence + 1);
    }
    assert_eq!(nullifies(&net), 0);
}

// spec/decisions/blocks-when-wanted.md: wakes that keep coming to the same
// two validators, which carry over from one view into the next, kill no
// view either: whoever wants a block tells each view's leader.
#[test]
fn wakes_that_keep_coming_to_some_validators_kill_no_view() {
    let mut net = Network::new();
    net.run(15_000);
    let to = not_leading(&net);
    for _ in 0..600 {
        let at = net.now;
        request_some(&mut net, &to, &Request::Wake { at });
        net.run(5);
    }
    assert_eq!(nullifies(&net), 0);
    let before = net.validators[0].ledger().height();
    assert!(before > 2, "{before}");
    // Real work after it is final at once.
    net.attest_all(&ValidatorOperation::AttestEscrow { sequence: 5 });
    net.run(Config::DEFAULT.block_interval_ms + 3 * Config::DEFAULT.max_delay_ms);
    for v in &net.validators {
        assert!(v.ledger().height() > before);
    }
    assert_eq!(nullifies(&net), 0);
}
