//! A hub's escrow on the fake XRP Ledger, from founding to payout
//! (spec/designs/settlement-hubs.md#2-founding-a-hub,
//! spec/designs/settlement-hubs.md#6-deposits-and-withdrawals,
//! spec/designs/settlement-hubs.md#9-shutdown): the sponsor sets it up and
//! the validators check it; a member deposits and withdraws; the hub shuts
//! down and the escrow pays out exactly the final balances, with
//! signatures the validators give alone; and a payout set for another
//! block can no longer pay once one has.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines
)]

use dassie_hub::escrow::{
    EscrowFault, EscrowSeen, OPEN_MEMO_TYPE, PayoutBundle, PayoutError, PayoutTransaction,
    SetupStep, ValidatorKeys, assemble, check_escrow, check_escrow_line, check_proven_escrow,
    deposit_of, escrow_keys, escrow_master, outcome_of, payout_set, setup, setup_step,
    sign_payout_set, signer_list_set, withdrawal_outcome, withdrawal_payment,
};
use dassie_hub::ledger::Failure;
use dassie_hub::ledger::TESTNET_NETWORK;
use dassie_hub::ledger::{Block, Detail, Outcome, Phase};
use dassie_hub::member::{Payouts, Taken};
use dassie_hub::operation::{
    AccountNumber, Destination, MemberOperation, Operation, SignedMemberOperation,
    SignedValidatorOperation, ValidatorOperation,
};
use dassie_hub::rules::{
    Acceptance, Asset, Fees, LEAST_TOKEN_GAS_DROPS, Limits, Rules, Terms, Timers,
};
use dassie_hub::service::wire::PayoutPage;
use dassie_hub::validators::{Signers, ValidatorIndex};
use dassie_hub::{Ledger, Millis};
use dassie_identity::IdentityKey;
use dassie_xrpl::amount::IssuedAsset;
use dassie_xrpl::api::{self, TxRecord};
use dassie_xrpl::codec::{Amount, Memo, Payment, Signer, Signing, TokenValue, Transact, TrustSet};
use dassie_xrpl::fake::{FEE_BASE, FakeLedger};
use dassie_xrpl::{AccountId, Wallet};
use serde_json::Value;

const CONNECTION: u64 = 1;
const NONCE: [u8; 32] = [7; 32];
const LEDGER_FEE: u64 = 100;
/// A DSUSD hub's gas: the least a token hub names.
const GAS: u64 = LEAST_TOKEN_GAS_DROPS;

fn request(ledger: &mut FakeLedger, bytes: &[u8]) -> Value {
    match api::parse(&ledger.request(CONNECTION, bytes)) {
        api::Message::Response { outcome, .. } => outcome.unwrap(),
        other => panic!("not a response: {other:?}"),
    }
}

fn sequence(ledger: &mut FakeLedger, account: AccountId) -> u32 {
    let result = request(ledger, &api::account_info(1, account));
    api::account_info_result(&result).unwrap().sequence
}

fn submit(ledger: &mut FakeLedger, blob: &[u8]) -> String {
    let result = request(ledger, &api::submit(3, blob));
    api::submit_result(&result).unwrap()
}

fn record(ledger: &mut FakeLedger, hash: &[u8; 32]) -> TxRecord {
    let result = request(ledger, &api::tx_anywhere(4, hash));
    api::tx_result(&result).unwrap()
}

/// What the ledger shows of the escrow, as the sponsor reads it: `None`
/// while it has no account.
fn seen(ledger: &mut FakeLedger, escrow: AccountId) -> Option<EscrowSeen> {
    let info = match api::parse(&ledger.request(CONNECTION, &api::account_info(1, escrow))) {
        api::Message::Response {
            outcome: Ok(result),
            ..
        } => result,
        _ => return None,
    };
    let objects = request(ledger, &api::account_objects(2, escrow, None));
    Some(EscrowSeen {
        sequence: api::account_info_result(&info)?.sequence,
        settings: api::account_settings_result(&info)?,
        objects: api::account_objects_result(&objects)?,
    })
}

/// The sponsor sets the escrow up as `setup_step` says, step by step,
/// until it is done: funded, then what is missing of the setup.
fn set_up(xrpl: &mut FakeLedger, rules: &Rules, master: &Wallet) -> usize {
    for steps in 0..4 {
        match setup_step(
            rules,
            master,
            seen(xrpl, master.account()).as_ref(),
            FEE_BASE,
        ) {
            SetupStep::Fund => xrpl.fund(master.account()),
            SetupStep::Submit(transactions) => {
                for transaction in transactions {
                    assert_eq!(submit(xrpl, transaction.blob()), "tesSUCCESS");
                }
            }
            SetupStep::Done => return steps,
            other => panic!("{other:?}"),
        }
        xrpl.close();
    }
    panic!("the escrow is not set up");
}

fn terms(sponsor: &IdentityKey, escrow: AccountId) -> Terms {
    Terms {
        version: dassie_hub::rules::HUB_VERSION,
        nonce: NONCE,
        sponsor: sponsor.identity(),
        network: 1,
        escrow: escrow.0,
        asset: Asset::Xrp,
        fees: Fees {
            operation: 10,
            ledger: LEDGER_FEE,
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

/// The terms of a DSUSD hub: the same, in millionths of DSUSD, its
/// escrow's fees gas in XRP and no ledger fee in DSUSD
/// (spec/areas/hubs.md#the-escrow).
fn dsusd_terms(sponsor: &IdentityKey, escrow: AccountId) -> Terms {
    let mut terms = terms(sponsor, escrow);
    terms.asset = Asset::Token {
        currency: IssuedAsset::DSUSD.currency,
        issuer: IssuedAsset::DSUSD.issuer,
    };
    terms.fees.gas = GAS;
    terms.fees.ledger = 0;
    terms.fees.least_payout = 1_000;
    terms
}

/// A founded hub: its validators' keys, its ledger and the XRP Ledger.
struct Hub {
    xrpl: FakeLedger,
    validators: Vec<ValidatorKeys>,
    ledger: Ledger,
    rules: Rules,
    sequence: u64,
}

impl Hub {
    /// The sponsor founds the hub and sets up its escrow; the validators
    /// check it and attest its next sequence.
    fn found() -> Self {
        Self::found_with(terms)
    }

    /// The same, for the terms `terms` makes of the sponsor and the
    /// escrow: an XRP hub's, or a token hub's.
    fn found_with(terms: fn(&IdentityKey, AccountId) -> Terms) -> Self {
        let mut xrpl = FakeLedger::new();
        let sponsor = dassie_identity::TableKeygen::identity_key(&[100; 32]);
        let master = escrow_master(&sponsor, TESTNET_NETWORK, &NONCE);
        let terms = terms(&sponsor, master.account());
        let nodes: Vec<IdentityKey> = (1..=4)
            .map(|i| dassie_identity::TableKeygen::identity_key(&[i; 32]))
            .collect();
        let validators: Vec<ValidatorKeys> = nodes
            .iter()
            .map(|node| ValidatorKeys::derive(node, TESTNET_NETWORK, &NONCE).unwrap())
            .collect();
        let acceptances: Vec<Acceptance> = validators
            .iter()
            .zip(&nodes)
            .enumerate()
            .map(|(i, (keys, node))| {
                keys.accept(node, &terms, format!("v{i}.example:443"))
                    .unwrap()
            })
            .collect();
        let rules = Rules {
            terms,
            validators: acceptances,
        };
        rules.check().unwrap();
        // The escrow is created by funding it, then set up by its master
        // key, which it disables last.
        assert_eq!(
            set_up(&mut xrpl, &rules, &master),
            3,
            "funded, prerequisites set up, then master key disabled"
        );
        let escrow = master.account();
        let settings =
            api::account_settings_result(&request(&mut xrpl, &api::account_info(1, escrow)))
                .unwrap();
        let objects = api::account_objects_result(&request(
            &mut xrpl,
            &api::account_objects(2, escrow, None),
        ))
        .unwrap();
        check_escrow(&rules, &settings, &objects).unwrap();
        let ledger = Ledger::genesis(rules.clone(), 1_000_000).unwrap();
        let mut hub = Self {
            xrpl,
            validators,
            ledger,
            rules,
            sequence: 0,
        };
        let next = sequence(&mut hub.xrpl, escrow);
        hub.attest(|_| ValidatorOperation::AttestEscrow { sequence: next });
        assert!(hub.ledger.escrow().checked);
        hub
    }

    fn escrow(&self) -> AccountId {
        AccountId(self.rules.terms.escrow)
    }

    fn block_at(&mut self, timestamp: Millis, operations: Vec<Operation>) -> Vec<Outcome> {
        let height = self.ledger.height() + 1;
        let votes: Vec<(u64, Signers)> = if height > 1 {
            vec![(height - 1, Signers::from_bits(0b1111))]
        } else {
            vec![]
        };
        let block = Block {
            height,
            timestamp,
            operations: &operations,
            votes: &votes,
        };
        self.ledger.apply(&block).unwrap()
    }

    fn block(&mut self, operations: Vec<Operation>) -> Vec<Outcome> {
        let timestamp = self.ledger.timestamp() + 10;
        self.block_at(timestamp, operations)
    }

    /// Three of the four validators attest what `operation` says.
    fn attest(&mut self, operation: impl Fn(usize) -> ValidatorOperation) {
        let ops = (0..3)
            .map(|i| {
                self.sequence += 1;
                Operation::Validator(SignedValidatorOperation::sign(
                    self.ledger.hub(),
                    ValidatorIndex::new(i).unwrap(),
                    self.sequence,
                    operation(i),
                    &self.validators[i].consensus,
                ))
            })
            .collect();
        self.block(ops);
    }

    fn member(
        &mut self,
        account: AccountNumber,
        key: &IdentityKey,
        operation: MemberOperation,
    ) -> Outcome {
        let sequence = self.ledger.account(account).unwrap().sequence;
        let op = Operation::Member(SignedMemberOperation::sign(
            self.ledger.hub(),
            account,
            sequence,
            10,
            operation,
            key,
        ));
        self.block(vec![op])[0]
    }

    /// Submits a transaction the validators multi-signed, with the
    /// signatures of the first three.
    fn submit_signed<T: Transact>(&mut self, transaction: T, signers: Vec<Signer>) -> [u8; 32] {
        let signed = transaction.with_signers(signers).unwrap();
        assert_eq!(submit(&mut self.xrpl, &signed.blob), "tesSUCCESS");
        signed.hash
    }
}

/// Alice deposits from her own XRP Ledger account, naming her hub key in
/// the memo, with tag 0 for a new account.
fn deposit(hub: &mut Hub, alice: &Wallet, alice_key: &IdentityKey, drops: u64) -> AccountNumber {
    let payment = Payment {
        account: alice.account(),
        destination: hub.escrow(),
        destination_tag: Some(0),
        amount: Amount::Xrp(drops),
        send_max: None,
        fee: FEE_BASE,
        sequence: sequence(&mut hub.xrpl, alice.account()),
        last_ledger_sequence: None,
        flags: 0,
        network_id: None,
        memos: vec![Memo {
            memo_type: OPEN_MEMO_TYPE.to_vec(),
            memo_data: alice_key.public_key().as_bytes().to_vec(),
        }],
        signing: Signing::by(alice.public_key()),
    };
    let signed = payment.sign(alice);
    assert_eq!(submit(&mut hub.xrpl, &signed.blob), "tesSUCCESS");
    hub.xrpl.close();
    let seen = record(&mut hub.xrpl, &signed.hash);
    let deposit = deposit_of(&seen, &hub.rules.terms).unwrap();
    hub.attest(|_| ValidatorOperation::AttestDeposit(deposit));
    hub.ledger.account_of(&alice_key.public_key()).unwrap()
}

#[test]
fn a_hub_from_founding_to_payout() {
    let mut hub = Hub::found();
    let alice = Wallet::from_seed([31; 16]);
    hub.xrpl.fund(alice.account());
    hub.xrpl.close();
    let alice_key = dassie_identity::TableKeygen::identity_key(&[32; 32]);
    let number = deposit(&mut hub, &alice, &alice_key, 50_000_000);
    let to = Destination {
        account: alice.account().0,
        tag: None,
    };
    hub.member(number, &alice_key, MemberOperation::SetDisbursal(to));

    // A withdrawal: each validator builds the same Payment and signs alone.
    let outcome = hub.member(
        number,
        &alice_key,
        MemberOperation::Withdraw {
            amount: 5_000_000,
            to,
        },
    );
    let Outcome::Applied {
        detail: Detail::Withdrawal(sequence),
        ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    let (_, withdrawal) = hub.ledger.withdrawals().next().unwrap();
    let payment = withdrawal_payment(&hub.rules, sequence, withdrawal);
    let signers: Vec<Signer> = hub.validators[..3]
        .iter()
        .map(|keys| payment.multi_sign(keys.escrow.account(), &keys.escrow))
        .collect();
    let before = hub.xrpl.balance(alice.account()).unwrap();
    let hash = hub.submit_signed(payment, signers);
    hub.xrpl.close();
    let (seen, delivered) = outcome_of(&record(&mut hub.xrpl, &hash), hub.escrow()).unwrap();
    assert_eq!((seen, delivered), (sequence, true));
    hub.attest(|_| ValidatorOperation::AttestWithdrawal {
        escrow_sequence: sequence,
        delivered: true,
    });
    assert_eq!(hub.ledger.withdrawals().count(), 0);
    assert_eq!(
        hub.xrpl.balance(alice.account()).unwrap(),
        before + 5_000_000
    );

    // Shutdown by vote, then the last block once its notice passed.
    hub.attest(|_| ValidatorOperation::Shutdown);
    let Phase::ShuttingDown { ends } = hub.ledger.phase() else {
        panic!("not shutting down");
    };
    let earlier = hub.ledger.clone();
    hub.block_at(ends, vec![]);
    assert_eq!(hub.ledger.phase(), Phase::Ended);

    // Each validator builds the payout set alone, and signs it alone.
    let set = payout_set(&hub.ledger).unwrap();
    assert_eq!(
        set,
        payout_set(&hub.ledger.clone()).unwrap(),
        "built the same by everyone"
    );
    let signatures: Vec<Vec<Signer>> = hub.validators[1..]
        .iter()
        .map(|keys| sign_payout_set(&set, keys).unwrap())
        .collect();
    let owed = hub.ledger.account(number).unwrap();
    let alice_total = owed.balance + owed.reserve - LEDGER_FEE;
    let before = hub.xrpl.balance(alice.account()).unwrap();
    let alice_paid = set.transactions.iter().any(|transaction| {
        matches!(transaction, PayoutTransaction::Payout(payment)
            if payment.destination == alice.account())
    });
    assert!(alice_paid);
    // A member reads each validator's bundle, checks and keeps it; with a
    // quorum's, it submits the set itself, in order.
    let mut payouts = Payouts::new(hub.rules.clone());
    for (offset, signed) in signatures.iter().enumerate() {
        let bundle = PayoutBundle::of(&set, signed);
        let page = PayoutPage::of(bundle.height, &bundle.entries, 0);
        let taken = payouts.take(offset + 1, page.clone()).unwrap();
        assert_eq!(taken, Taken::Kept(set.height));
        assert_eq!(payouts.take(offset + 1, page).unwrap(), Taken::Nothing);
        if offset < 1 {
            assert!(payouts.assembled().is_none(), "not a quorum yet");
        }
    }
    let (height, blobs) = payouts.assembled().unwrap();
    assert_eq!(height, set.height);
    assert_eq!(blobs.len(), set.transactions.len());
    for blob in &blobs {
        assert_eq!(submit(&mut hub.xrpl, blob), "tesSUCCESS");
        hub.xrpl.close();
    }
    assert_eq!(
        hub.xrpl.balance(alice.account()).unwrap(),
        before + alice_total
    );

    // A set for an earlier block was signed too, by validators that had
    // not heard of the last one: its selector's sequence is used, and its
    // payouts are signed by keys no longer on the list.
    let stale = payout_set(&earlier).unwrap();
    let stale_signatures: Vec<Vec<Signer>> = hub.validators[..3]
        .iter()
        .map(|keys| sign_payout_set(&stale, keys).unwrap())
        .collect();
    let escrow_before = hub.xrpl.balance(hub.escrow());
    for (i, transaction) in stale.transactions.iter().enumerate() {
        if let PayoutTransaction::Payout(payment) = transaction {
            let signers: Vec<Signer> = stale_signatures.iter().map(|s| s[i]).collect();
            let signed = payment.clone().with_signers(signers).unwrap();
            let result = submit(&mut hub.xrpl, &signed.blob);
            assert_ne!(result, "tesSUCCESS", "a stale set paid out");
        }
    }
    hub.xrpl.close();
    assert_eq!(hub.xrpl.balance(hub.escrow()), escrow_before);
}

#[test]
fn a_deposit_without_a_key_attests_no_key_and_is_paid_back() {
    let mut hub = Hub::found();
    hub.xrpl.deposit_tagged(hub.escrow(), 3_000_000, Some(0));
    hub.xrpl.close();
    let escrow = hub.escrow();
    let result = request(
        &mut hub.xrpl,
        &api::account_tx(5, escrow, 0, u32::MAX, None),
    );
    let records = api::account_tx_result(&result).unwrap();
    let deposit = records
        .transactions
        .iter()
        .find_map(|record| deposit_of(record, &hub.rules.terms))
        .unwrap();
    assert_eq!(deposit.key, None);
    hub.attest(|_| ValidatorOperation::AttestDeposit(deposit));
    assert_eq!(hub.ledger.withdrawals().count(), 1, "paid back");
}

#[test]
fn a_payout_set_keeps_withdrawals_still_out_in_sequence() {
    let mut hub = Hub::found();
    let alice = Wallet::from_seed([31; 16]);
    hub.xrpl.fund(alice.account());
    hub.xrpl.close();
    let alice_key = dassie_identity::TableKeygen::identity_key(&[32; 32]);
    let number = deposit(&mut hub, &alice, &alice_key, 50_000_000);
    let to = Destination {
        account: alice.account().0,
        tag: None,
    };
    hub.member(number, &alice_key, MemberOperation::SetDisbursal(to));
    hub.member(
        number,
        &alice_key,
        MemberOperation::Withdraw {
            amount: 5_000_000,
            to,
        },
    );
    hub.attest(|_| ValidatorOperation::Shutdown);
    let Phase::ShuttingDown { ends } = hub.ledger.phase() else {
        panic!("not shutting down");
    };
    hub.block_at(ends, vec![]);
    let set = payout_set(&hub.ledger).unwrap();
    assert!(matches!(
        set.transactions[0],
        PayoutTransaction::Withdrawal(_)
    ));
    assert!(matches!(
        set.transactions[1],
        PayoutTransaction::Selector(_)
    ));
    let first = set.transactions[0].sequence();
    for (i, transaction) in set.transactions.iter().enumerate() {
        assert_eq!(transaction.sequence(), first + u32::try_from(i).unwrap());
    }
}

impl Hub {
    fn settings_and_objects(&mut self) -> (api::AccountSettings, api::AccountObjects) {
        let escrow = self.escrow();
        let settings =
            api::account_settings_result(&request(&mut self.xrpl, &api::account_info(1, escrow)))
                .unwrap();
        let objects = api::account_objects_result(&request(
            &mut self.xrpl,
            &api::account_objects(2, escrow, None),
        ))
        .unwrap();
        (settings, objects)
    }
}

#[test]
fn a_change_of_validators_reaches_the_escrows_signer_list() {
    let mut hub = Hub::found();
    let newcomer = dassie_identity::TableKeygen::identity_key(&[9; 32]);
    let keys = ValidatorKeys::derive(&newcomer, TESTNET_NETWORK, &NONCE).unwrap();
    let mut rules = hub.rules.clone();
    rules.validators[3] = keys
        .accept(&newcomer, &rules.terms, "v9.example:443".into())
        .unwrap();
    rules.check().unwrap();
    let votes = rules.clone();
    hub.attest(move |_| ValidatorOperation::Reconfigure(votes.clone()));
    let at = hub.ledger.timestamp() + hub.rules.terms.timers.reconfigure_notice;
    hub.block_at(at, vec![]);
    // The new set takes over two blocks after its notice passed.
    hub.block(vec![]);
    hub.block(vec![]);
    let sequence = hub.ledger.escrow().signer_list.unwrap();
    // The old set signs the change of signers it owes.
    let list = signer_list_set(&rules, sequence);
    let signers: Vec<Signer> = hub.validators[..3]
        .iter()
        .map(|keys| list.multi_sign(keys.escrow.account(), &keys.escrow))
        .collect();
    let hash = hub.submit_signed(list, signers);
    hub.xrpl.close();
    let (seen, applied) = outcome_of(&record(&mut hub.xrpl, &hash), hub.escrow()).unwrap();
    assert_eq!((seen, applied), (sequence, true));
    let reserve = hub.ledger.reserve_account();
    hub.attest(move |_| ValidatorOperation::AttestSignerList { sequence });
    assert_eq!(hub.ledger.escrow().signer_list, None);
    assert_eq!(
        hub.ledger.reserve_account(),
        reserve.saturating_sub(LEDGER_FEE)
    );
    // The escrow now checks against the new rules.
    let (settings, objects) = hub.settings_and_objects();
    check_escrow(&rules, &settings, &objects).unwrap();
    assert_eq!(
        check_escrow(&hub.rules, &settings, &objects),
        Err(EscrowFault::SignerList)
    );
}

#[test]
fn the_check_refuses_an_escrow_with_a_way_in() {
    let mut hub = Hub::found();
    let (settings, objects) = hub.settings_and_objects();
    check_escrow(&hub.rules, &settings, &objects).unwrap();
    let rules = hub.rules.clone();
    let check = |settings: &api::AccountSettings, objects: &api::AccountObjects| {
        check_escrow(&rules, settings, objects)
    };
    let mut master = settings;
    master.flags &= !api::account_flags::DISABLE_MASTER;
    assert_eq!(check(&master, &objects), Err(EscrowFault::MasterKey));
    let mut regular = settings;
    regular.regular_key = Some(AccountId([5; 20]));
    assert_eq!(check(&regular, &objects), Err(EscrowFault::RegularKey));
    let mut open = settings;
    open.flags &= !api::account_flags::REQUIRE_DEST_TAG;
    assert_eq!(check(&open, &objects), Err(EscrowFault::NoRequireDest));
    let mut more = objects.clone();
    more.others = 1;
    assert_eq!(check(&settings, &more), Err(EscrowFault::Objects));
    let mut list = objects.clone();
    list.signer_list.as_mut().unwrap().quorum = 2;
    assert_eq!(check(&settings, &list), Err(EscrowFault::SignerList));
    let mut earlier = objects.clone();
    earlier.ledger_index = settings.ledger_index - 1;
    assert_eq!(check(&settings, &earlier), Err(EscrowFault::NotValidated));
    let mut unvalidated = settings;
    unvalidated.validated = false;
    assert_eq!(
        check(&unvalidated, &objects),
        Err(EscrowFault::NotValidated)
    );
}

/// What a state proof of the escrow's setup at the server's validated
/// ledger holds, its branches checked against the ledger's header: as a
/// validator's verifier proves it, but for the anchor.
fn proven_escrow(xrpl: &mut FakeLedger, terms: &Terms) -> dassie_xrpl::anchor::ProvenState {
    let keys = escrow_keys(terms);
    let answer = request(xrpl, &api::state_proof(5, &keys, None));
    let answer = api::state_proof_result(&answer).unwrap();
    dassie_xrpl::anchor::prove_state(&answer, &keys, None).unwrap()
}

// spec/areas/hubs.md#what-validators-attest: validators check the escrow
// from a state proof of its account root, signer list and a token hub's
// line, at one validated ledger: what the escrow owns is what its owner
// count says, so what others make that names it does not count, and what
// it made itself does.
#[test]
fn the_check_from_proofs_counts_what_the_escrow_owns() {
    for terms in [terms as fn(&IdentityKey, AccountId) -> Terms, dsusd_terms] {
        let mut hub = Hub::found_with(terms);
        let escrow = hub.escrow();
        let next = sequence(&mut hub.xrpl, escrow);
        let proven = proven_escrow(&mut hub.xrpl, &hub.rules.terms);
        assert_eq!(check_proven_escrow(&hub.rules, &proven), Ok(next));

        // A line someone else opens to the escrow is theirs.
        let stranger = Wallet::from_seed([41; 16]);
        hub.xrpl.deposit(stranger.account(), 50_000_000);
        hub.xrpl.close();
        let trust = TrustSet {
            account: stranger.account(),
            limit: dassie_xrpl::codec::TokenAmount {
                value: TokenValue::parse("10").unwrap(),
                currency: IssuedAsset::DSUSD.currency,
                issuer: escrow,
            },
            fee: FEE_BASE,
            sequence: sequence(&mut hub.xrpl, stranger.account()),
            last_ledger_sequence: None,
            flags: 0,
            network_id: None,
            memos: Vec::new(),
            signing: Signing::by(stranger.public_key()),
        }
        .sign(&stranger);
        assert_eq!(submit(&mut hub.xrpl, &trust.blob), "tesSUCCESS");
        hub.xrpl.close();
        let proven = proven_escrow(&mut hub.xrpl, &hub.rules.terms);
        assert_eq!(check_proven_escrow(&hub.rules, &proven), Ok(next));

        // Its flags as the setup leaves them, or the check fails.
        let flags = hub.xrpl.account_flags(escrow).unwrap();
        for (cleared, fault) in [
            (api::account_flags::DISABLE_MASTER, EscrowFault::MasterKey),
            (
                api::account_flags::REQUIRE_DEST_TAG,
                EscrowFault::NoRequireDest,
            ),
        ] {
            hub.xrpl.set_account_flags(escrow, flags & !cleared);
            hub.xrpl.close();
            let proven = proven_escrow(&mut hub.xrpl, &hub.rules.terms);
            assert_eq!(check_proven_escrow(&hub.rules, &proven), Err(fault));
        }
        hub.xrpl.set_account_flags(escrow, flags);
        hub.xrpl.close();

        // Another set's signer list is not the rules'.
        let mut other = hub.rules.clone();
        other.validators.pop();
        let proven = proven_escrow(&mut hub.xrpl, &hub.rules.terms);
        assert_eq!(
            check_proven_escrow(&other, &proven),
            Err(EscrowFault::SignerList)
        );
    }

    // An escrow whose master key made a line of its own before the setup
    // owns one object more than the setup leaves it.
    let mut xrpl = FakeLedger::new();
    let sponsor = dassie_identity::TableKeygen::identity_key(&[101; 32]);
    let master = escrow_master(&sponsor, TESTNET_NETWORK, &NONCE);
    let hub_terms = terms(&sponsor, master.account());
    let nodes: Vec<IdentityKey> = (1..=4)
        .map(|i| dassie_identity::TableKeygen::identity_key(&[i; 32]))
        .collect();
    let acceptances: Vec<Acceptance> = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            ValidatorKeys::derive(node, TESTNET_NETWORK, &NONCE)
                .unwrap()
                .accept(node, &hub_terms, format!("v{i}.example:443"))
                .unwrap()
        })
        .collect();
    let rules = Rules {
        terms: hub_terms,
        validators: acceptances,
    };
    xrpl.fund(master.account());
    xrpl.close();
    let kept = TrustSet {
        account: master.account(),
        limit: IssuedAsset::DSUSD.amount(TokenValue::parse("10").unwrap()),
        fee: FEE_BASE,
        sequence: sequence(&mut xrpl, master.account()),
        last_ledger_sequence: None,
        flags: 0,
        network_id: None,
        memos: Vec::new(),
        signing: Signing::by(master.public_key()),
    }
    .sign(&master);
    assert_eq!(submit(&mut xrpl, &kept.blob), "tesSUCCESS");
    xrpl.close();
    let next = sequence(&mut xrpl, master.account());
    for transaction in setup(&rules, &master, next, FEE_BASE) {
        assert_eq!(submit(&mut xrpl, transaction.blob()), "tesSUCCESS");
    }
    xrpl.close();
    let proven = proven_escrow(&mut xrpl, &rules.terms);
    assert_eq!(
        check_proven_escrow(&rules, &proven),
        Err(EscrowFault::Objects)
    );
}

/// `line`, a `RippleState` in rippled's binary form, with the `UInt32`
/// fields `qualities` added, all in canonical order.
fn with_qualities(line: &[u8], qualities: &[(u8, u32)]) -> Vec<u8> {
    use dassie_xrpl::binary::{FieldId, Fields, Type, write_field};
    let mut fields: Vec<(FieldId, Vec<u8>)> = Fields::new(line)
        .map(|field| {
            let field = field.unwrap();
            (field.id, field.value.to_vec())
        })
        .collect();
    for (code, quality) in qualities {
        fields.push((
            FieldId::new(Type::UInt32, *code),
            quality.to_be_bytes().to_vec(),
        ));
    }
    fields.sort_by_key(|(id, _)| *id);
    let mut out = Vec::new();
    for (id, value) in fields {
        write_field(&mut out, id, &value);
    }
    out
}

// spec/decisions/token-hubs.md: a hub takes only a token whose issuer
// charges no transfer fee; the check from proofs reads the issuer's account
// root at the same ledger, and takes the escrow once the fee is gone.
#[test]
fn the_check_from_proofs_refuses_an_issuer_that_charges_a_fee() {
    let mut hub = Hub::found_with(dsusd_terms);
    let escrow = hub.escrow();
    let next = sequence(&mut hub.xrpl, escrow);
    let issuer = IssuedAsset::DSUSD.issuer;
    for (rate, checked) in [
        (1_002_000_000, Err(EscrowFault::Issuer)),
        (api::TRANSFER_RATE_PAR, Ok(next)),
        (2_000_000_000, Err(EscrowFault::Issuer)),
        (0, Ok(next)),
    ] {
        hub.xrpl.set_transfer_rate(issuer, rate).unwrap();
        hub.xrpl.close();
        let proven = proven_escrow(&mut hub.xrpl, &hub.rules.terms);
        assert_eq!(check_proven_escrow(&hub.rules, &proven), checked, "{rate}");
    }
}

// spec/areas/hubs.md#the-escrow: a token hub's escrow line is at par on
// both sides. A quality on either side, which its master key could set
// before the setup disables it, would skew what withdrawals deliver and
// deposits add, so the validators' check from proofs refuses it as the
// check from JSON does.
#[test]
fn the_check_from_proofs_takes_the_escrow_line_only_at_par() {
    let mut hub = Hub::found_with(dsusd_terms);
    let terms = hub.rules.terms.clone();
    let proven = proven_escrow(&mut hub.xrpl, &terms);
    let line = proven.object(&escrow_keys(&terms)[2]).unwrap().unwrap();
    assert_eq!(with_qualities(line, &[]), line);
    assert_eq!(check_escrow_line(&terms, line), Ok(()));
    // HighQualityIn, HighQualityOut, LowQualityIn and LowQualityOut, as
    // rippled numbers a line's fields.
    for code in 16..=19 {
        for par in [0, 1_000_000_000] {
            let line = with_qualities(line, &[(code, par)]);
            assert_eq!(check_escrow_line(&terms, &line), Ok(()), "{code} {par}");
        }
        for off in [1, 999_999_999, 1_000_000_001, u32::MAX] {
            let line = with_qualities(line, &[(code, off)]);
            assert_eq!(
                check_escrow_line(&terms, &line),
                Err(EscrowFault::TrustLine),
                "{code} {off}"
            );
        }
    }
    let both = with_qualities(line, &[(16, 1_000_000_000), (19, 1_100_000_000)]);
    assert_eq!(
        check_escrow_line(&terms, &both),
        Err(EscrowFault::TrustLine)
    );
}

#[test]
fn only_what_reaches_the_escrow_is_a_deposit() {
    let mut hub = Hub::found();
    let alice = Wallet::from_seed([31; 16]);
    hub.xrpl.fund(alice.account());
    hub.xrpl.close();
    let alice_key = dassie_identity::TableKeygen::identity_key(&[32; 32]);
    deposit(&mut hub, &alice, &alice_key, 50_000_000);
    let escrow = hub.escrow();
    let terms = hub.rules.terms.clone();
    let result = request(
        &mut hub.xrpl,
        &api::account_tx(5, escrow, 0, u32::MAX, None),
    );
    let records = api::account_tx_result(&result).unwrap();
    let real = records
        .transactions
        .into_iter()
        .find(|record| deposit_of(record, &terms).is_some())
        .unwrap();
    let not = |change: &dyn Fn(&mut TxRecord)| {
        let mut record = real.clone();
        change(&mut record);
        deposit_of(&record, &terms)
    };
    assert_eq!(not(&|r| r.validated = false), None);
    assert_eq!(not(&|r| r.result = "tecPATH_PARTIAL".into()), None);
    assert_eq!(not(&|r| r.destination = Some(AccountId([1; 20]))), None);
    assert_eq!(not(&|r| r.destination_tag = None), None);
    assert_eq!(
        not(&|r| r.delivered = None),
        None,
        "a token is not the hub's asset"
    );
    assert_eq!(
        not(&|r| r.account = escrow),
        None,
        "the escrow paying itself"
    );
    // A partial payment counts for what it delivered.
    let partial = not(&|r| r.delivered = Some(7)).unwrap();
    assert_eq!(partial.amount, 7);
    // Only a memo of the open type names the new account's key: one of any
    // other type attests none, whatever its data, and the hub pays the
    // deposit back.
    let (_, key) = real.memo.clone().unwrap();
    assert!(deposit_of(&real, &terms).unwrap().key.is_some());
    let other = not(&|r| {
        r.memo = Some((
            b"https://dassie.land/owner-payment/v1".to_vec(),
            key.clone(),
        ))
    });
    assert_eq!(other.unwrap().key, None);
    assert_eq!(not(&|r| r.memo = None).unwrap().key, None);
}

#[test]
fn the_escrow_and_the_zero_account_are_no_destinations() {
    let mut hub = Hub::found();
    let alice = Wallet::from_seed([31; 16]);
    hub.xrpl.fund(alice.account());
    hub.xrpl.close();
    let alice_key = dassie_identity::TableKeygen::identity_key(&[32; 32]);
    let number = deposit(&mut hub, &alice, &alice_key, 50_000_000);
    let refused = Outcome::Failed {
        fee: 10,
        reason: Failure::Destination,
    };
    for account in [hub.rules.terms.escrow, [0; 20]] {
        let to = Destination {
            account,
            tag: Some(1),
        };
        assert_eq!(
            hub.member(number, &alice_key, MemberOperation::SetDisbursal(to)),
            refused
        );
    }
    let home = Destination {
        account: alice.account().0,
        tag: None,
    };
    hub.member(number, &alice_key, MemberOperation::SetDisbursal(home));
    for account in [hub.rules.terms.escrow, [0; 20]] {
        let to = Destination { account, tag: None };
        let withdraw = MemberOperation::Withdraw {
            amount: 5_000_000,
            to,
        };
        assert_eq!(hub.member(number, &alice_key, withdraw), refused);
        let close = MemberOperation::Close(dassie_hub::operation::CloseTo::Ledger(to));
        assert_eq!(hub.member(number, &alice_key, close), refused);
    }
}

#[test]
fn a_withdrawals_outcome_is_its_own_payment() {
    let mut hub = Hub::found();
    let alice = Wallet::from_seed([31; 16]);
    hub.xrpl.fund(alice.account());
    hub.xrpl.close();
    let alice_key = dassie_identity::TableKeygen::identity_key(&[32; 32]);
    let number = deposit(&mut hub, &alice, &alice_key, 50_000_000);
    let to = Destination {
        account: alice.account().0,
        tag: Some(5),
    };
    hub.member(number, &alice_key, MemberOperation::SetDisbursal(to));
    let outcome = hub.member(
        number,
        &alice_key,
        MemberOperation::Withdraw {
            amount: 5_000_000,
            to,
        },
    );
    let Outcome::Applied {
        detail: Detail::Withdrawal(sequence),
        ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    let (_, withdrawal) = hub.ledger.withdrawals().next().unwrap();
    let withdrawal = withdrawal.clone();
    let payment = withdrawal_payment(&hub.rules, sequence, &withdrawal);
    let signers: Vec<Signer> = hub.validators[..3]
        .iter()
        .map(|keys| payment.multi_sign(keys.escrow.account(), &keys.escrow))
        .collect();
    let hash = hub.submit_signed(payment, signers);
    hub.xrpl.close();
    let seen = record(&mut hub.xrpl, &hash);
    assert_eq!(
        withdrawal_outcome(&seen, &hub.rules.terms, sequence, &withdrawal),
        Some(true)
    );
    let mut elsewhere = seen.clone();
    elsewhere.destination_tag = Some(6);
    assert_eq!(
        withdrawal_outcome(&elsewhere, &hub.rules.terms, sequence, &withdrawal),
        None
    );
    let mut short = seen;
    short.delivered = Some(1);
    assert_eq!(
        withdrawal_outcome(&short, &hub.rules.terms, sequence, &withdrawal),
        None
    );
}

/// A node's own XRPL testnet account and the `xrpl-testnet-xrp` scheme on it,
/// on the hub's XRP Ledger, as the node runs them: what the account asks
/// goes to the ledger and the answer comes back, and what the scheme books
/// is added up.
struct Node {
    account: dassie_xrpl::XrplAccount,
    scheme: dassie_xrpl::XrplScheme,
    /// The owner's funds on the XRP Ledger, as the scheme booked them.
    owner: i128,
    fees: i128,
    /// The owner's payments held while on their way, as the node holds
    /// them: by ID, what each pays.
    held: std::collections::BTreeMap<dassie_ledger::Name, u64>,
}

/// The node's connection to the fake ledger.
const NODE_CONNECTION: u64 = 2;

impl Node {
    fn new(xrpl: &mut FakeLedger) -> Self {
        use dassie_settlement::{ExternalAsset, LedgerInput};

        let scheme_id = dassie_ledger::Name::new(dassie_xrpl::scheme::SCHEME_ID).unwrap();
        // It trusts the fake ledger's validators.
        let config = dassie_xrpl::fake::with_publishers(
            r#"{"server":"ws://ledger.test","faucet":null}"#,
            &dassie_xrpl::network::TESTNET,
        );
        let mut account = dassie_xrpl::XrplAccount::new(
            dassie_xrpl::account::FIRST,
            &[scheme_id],
            &config,
            &[61; 32],
            &[],
        )
        .unwrap();
        xrpl.fund(account.account());
        xrpl.close();
        let scheme = dassie_xrpl::XrplScheme::new(&account, None, &[]).unwrap();
        account.on_ledger(xrpl.now_ms(), LedgerInput::Connected);
        let mut node = Self {
            account,
            scheme,
            owner: 0,
            fees: 0,
            held: std::collections::BTreeMap::new(),
        };
        node.follow(xrpl);
        node
    }

    /// Tells the scheme what the account learnt, books it, and carries
    /// what the account asks to the ledger, until it asks nothing more.
    fn follow(&mut self, xrpl: &mut FakeLedger) {
        use dassie_settlement::{
            AssetEffect, Effect, ExternalAsset, LedgerInput, SettlementScheme,
        };

        for _ in 0..50 {
            let mut effects = Vec::new();
            self.scheme.on_asset(0, &mut self.account, &mut effects);
            self.account.told();
            for effect in effects {
                match effect {
                    Effect::Deposit { amount } => self.owner += i128::from(amount),
                    Effect::Withdrawal { amount } => self.owner -= i128::from(amount),
                    Effect::OwnerPaid { id, applied } => {
                        let amount = self.held.remove(&id).unwrap();
                        if applied {
                            self.owner -= i128::from(amount);
                        }
                    }
                    Effect::Fee { amount, .. } => self.fees += i128::from(amount),
                    Effect::Reconcile { .. } => panic!("nothing to reconcile: {effect:?}"),
                    other => panic!("not the owner's: {other:?}"),
                }
            }
            self.scheme.check_invariants();
            let mut asked = Vec::new();
            self.account.take_effects(&mut asked);
            if asked.is_empty() {
                return;
            }
            for effect in asked {
                match effect {
                    AssetEffect::Send { message } => {
                        let reply = xrpl.request(NODE_CONNECTION, &message);
                        let now = xrpl.now_ms();
                        self.account.on_ledger(now, LedgerInput::Message(&reply));
                    }
                    AssetEffect::Fetch { url, .. } => {
                        let body = xrpl.fetch(&url);
                        let fetched = LedgerInput::Fetched {
                            url: &url,
                            body: body.as_deref(),
                        };
                        self.account.on_ledger(xrpl.now_ms(), fetched);
                    }
                    _ => {}
                }
            }
        }
        panic!("the account kept talking");
    }

    /// Closes a ledger, and tells the account what its stream says.
    fn close(&mut self, xrpl: &mut FakeLedger) {
        use dassie_settlement::{ExternalAsset, LedgerInput};

        for (connection, message) in xrpl.close() {
            if connection == NODE_CONNECTION {
                let now = xrpl.now_ms();
                self.account.on_ledger(now, LedgerInput::Message(&message));
            }
        }
        self.follow(xrpl);
    }

    /// The owner pays `drops` to `destination`, with a tag and a memo.
    fn pay(
        &mut self,
        xrpl: &mut FakeLedger,
        destination: AccountId,
        tag: u32,
        memo: Option<dassie_settlement::OwnerMemo>,
        drops: u64,
    ) -> [u8; 32] {
        use dassie_settlement::{OwnerPayment, OwnerPaymentState, SettlementScheme};

        let payment = OwnerPayment {
            destination: destination.to_address(),
            tag: Some(tag),
            memo,
            amount: drops * dassie_xrpl::UNITS_PER_DROP,
        };
        let id = self
            .scheme
            .pay_owner(Some(&mut self.account), &payment)
            .unwrap();
        self.held.insert(id, payment.amount);
        self.follow(xrpl);
        let before = xrpl.balance(destination).unwrap();
        self.close(xrpl);
        assert_eq!(self.scheme.owner_payment(id), OwnerPaymentState::Applied);
        assert_eq!(xrpl.balance(destination).unwrap(), before + drops);
        let escrow_txs = request(xrpl, &api::account_tx(5, destination, 0, u32::MAX, None));
        let records = api::account_tx_result(&escrow_txs).unwrap();
        records
            .transactions
            .iter()
            .filter(|record| record.account == self.account.account())
            .map(|record| record.hash)
            .next_back()
            .unwrap()
    }
}

// spec/areas/hubs.md#in-the-node: a node moves its own funds into its hub
// and out again. Its first deposit pays the escrow with tag 0 and its hub
// key as the memo, which the validators read as a deposit that opens its
// account; later ones name the account by its tag. A withdrawal pays the
// node's own XRPL account, which the `xrpl-testnet-xrp` scheme books as the
// owner's deposit, as any payment from an address no peer gave; each
// payment into the hub is the owner's withdrawal there.
#[test]
fn a_node_moves_its_funds_into_the_hub_and_out() {
    let mut hub = Hub::found();
    let mut node = Node::new(&mut hub.xrpl);
    let funded = node.owner;
    assert!(funded > 0);
    let member = dassie_identity::TableKeygen::identity_key(&[62; 32]);
    let escrow = hub.escrow();
    let memo = dassie_settlement::OwnerMemo {
        memo_type: OPEN_MEMO_TYPE.to_vec(),
        data: member.public_key().as_bytes().to_vec(),
    };
    let hash = node.pay(&mut hub.xrpl, escrow, 0, Some(memo), 20_000_000);
    let deposit = deposit_of(&record(&mut hub.xrpl, &hash), &hub.rules.terms).unwrap();
    assert_eq!((deposit.tag, deposit.key), (0, Some(member.public_key())));
    assert_eq!(deposit.amount, 20_000_000);
    hub.attest(|_| ValidatorOperation::AttestDeposit(deposit));
    let number = hub.ledger.account_of(&member.public_key()).unwrap();
    let hash = node.pay(&mut hub.xrpl, escrow, number.0, None, 5_000_000);
    let deposit = deposit_of(&record(&mut hub.xrpl, &hash), &hub.rules.terms).unwrap();
    assert_eq!((deposit.tag, deposit.key), (number.0, None));
    hub.attest(|_| ValidatorOperation::AttestDeposit(deposit));
    let account = hub.ledger.account(number).unwrap();
    assert_eq!(account.deposited, 25_000_000);
    let units = |drops: u64| i128::from(drops * dassie_xrpl::UNITS_PER_DROP);
    assert_eq!(node.owner, funded - units(25_000_000));
    assert_eq!(node.fees, units(2 * FEE_BASE));

    let to = Destination {
        account: node.account.account().0,
        tag: None,
    };
    hub.member(number, &member, MemberOperation::SetDisbursal(to));
    let outcome = hub.member(
        number,
        &member,
        MemberOperation::Withdraw {
            amount: 8_000_000,
            to,
        },
    );
    let Outcome::Applied {
        detail: Detail::Withdrawal(sequence),
        ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    let (_, withdrawal) = hub.ledger.withdrawals().next().unwrap();
    let payment = withdrawal_payment(&hub.rules, sequence, withdrawal);
    let signers: Vec<Signer> = hub.validators[..3]
        .iter()
        .map(|keys| payment.multi_sign(keys.escrow.account(), &keys.escrow))
        .collect();
    hub.submit_signed(payment, signers);
    node.close(&mut hub.xrpl);
    assert_eq!(
        node.owner,
        funded - units(25_000_000) + units(8_000_000),
        "the withdrawal is the owner's deposit on the XRP Ledger"
    );
    let account = hub.ledger.account(number).unwrap();
    assert_eq!(account.withdrawn, 8_000_000 + LEDGER_FEE);
}

// spec/designs/settlement-hubs.md#2-founding-a-hub: the sponsor's setup goes
// on from where it stopped, each missing transaction at the account's
// next sequence, the master key disabled last; once disabled, nothing is
// left for the master key to do.
#[test]
fn the_sponsor_sets_up_what_is_missing() {
    let mut xrpl = FakeLedger::new();
    let sponsor = dassie_identity::TableKeygen::identity_key(&[100; 32]);
    let master = escrow_master(&sponsor, TESTNET_NETWORK, &NONCE);
    let terms = terms(&sponsor, master.account());
    let nodes: Vec<IdentityKey> = (1..=4)
        .map(|i| dassie_identity::TableKeygen::identity_key(&[i; 32]))
        .collect();
    let validators = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            ValidatorKeys::derive(node, TESTNET_NETWORK, &NONCE)
                .unwrap()
                .accept(node, &terms, format!("v{i}.example:443"))
                .unwrap()
        })
        .collect();
    let rules = Rules { terms, validators };
    assert!(matches!(
        setup_step(&rules, &master, None, FEE_BASE),
        SetupStep::Fund
    ));
    xrpl.fund(master.account());
    xrpl.close();
    // Only the signer list made it before the sponsor stopped.
    let first = sequence(&mut xrpl, master.account());
    let setup = setup(&rules, &master, first, FEE_BASE);
    let list = &setup[0];
    assert_eq!(submit(&mut xrpl, list.blob()), "tesSUCCESS");
    xrpl.close();
    let Some(now) = seen(&mut xrpl, master.account()) else {
        panic!("funded");
    };
    let SetupStep::Submit(rest) = setup_step(&rules, &master, Some(&now), FEE_BASE) else {
        panic!("more to do");
    };
    assert_eq!(rest.len(), 1, "RequireDest before disabling the master key");
    let mut unvalidated = now.clone();
    unvalidated.settings.validated = false;
    assert!(matches!(
        setup_step(&rules, &master, Some(&unvalidated), FEE_BASE),
        SetupStep::Wait
    ));
    assert_eq!(set_up(&mut xrpl, &rules, &master), 2);
    // Set up by another list, the master key disabled: the sponsor can no
    // longer mend it, and the validators never take it.
    let Some(done) = seen(&mut xrpl, master.account()) else {
        panic!("funded");
    };
    let mut other = rules.clone();
    other.validators.swap(0, 3);
    other.validators[0].escrow = other.validators[1].escrow;
    assert!(matches!(
        setup_step(&other, &master, Some(&done), FEE_BASE),
        SetupStep::Broken(EscrowFault::SignerList)
    ));
}

// spec/designs/settlement-hubs.md#9-shutdown: a member takes a validator's
// payout set only as that validator signed it, page by page, and keeps
// the highest; a bundle signed by another key, or a set changed after it
// was signed, is refused.
#[test]
fn members_keep_only_payout_sets_their_validators_signed() {
    let mut hub = Hub::found();
    let alice = Wallet::from_seed([31; 16]);
    hub.xrpl.fund(alice.account());
    hub.xrpl.close();
    let alice_key = dassie_identity::TableKeygen::identity_key(&[32; 32]);
    let number = deposit(&mut hub, &alice, &alice_key, 50_000_000);
    let to = Destination {
        account: alice.account().0,
        tag: None,
    };
    hub.member(number, &alice_key, MemberOperation::SetDisbursal(to));
    let set = payout_set(&hub.ledger).unwrap();
    assert!(
        set.transactions.len() >= 2,
        "the selector and alice's payout"
    );
    let signed = sign_payout_set(&set, &hub.validators[2]).unwrap();
    let bundle = PayoutBundle::of(&set, &signed);
    bundle.verify(&hub.rules, 2).unwrap();
    assert_eq!(bundle.verify(&hub.rules, 1), Err(PayoutError::Signature(0)));
    // A set whose payout was changed after it was signed.
    let mut changed = bundle.clone();
    let last = changed.entries.len() - 1;
    let PayoutTransaction::Payout(mut payment) = set.transactions[last].clone() else {
        panic!("a payout last");
    };
    payment.amount = Amount::Xrp(1_000_000_000);
    changed.entries[last].transaction = payment.blob();
    assert_eq!(
        changed.verify(&hub.rules, 2),
        Err(PayoutError::Signature(last))
    );
    // A payout signed with the escrow key rather than the set's own key.
    let mut escrow_signed = bundle.clone();
    let PayoutTransaction::Payout(payout) = &set.transactions[last] else {
        panic!("a payout last");
    };
    let keys = &hub.validators[2];
    escrow_signed.entries[last].signer = payout.multi_sign(keys.escrow.account(), &keys.escrow);
    assert_eq!(
        escrow_signed.verify(&hub.rules, 2),
        Err(PayoutError::Signature(last))
    );
    // Page by page, in order; a page out of place is asked for again.
    let mut payouts = Payouts::new(hub.rules.clone());
    let page = |first: u32, count: usize| PayoutPage {
        height: bundle.height,
        total: u32::try_from(bundle.entries.len()).unwrap(),
        first,
        entries: bundle.entries[first as usize..first as usize + count].to_vec(),
    };
    assert_eq!(payouts.take(2, page(1, 1)).unwrap(), Taken::More(0));
    assert_eq!(payouts.take(2, page(0, 1)).unwrap(), Taken::More(1));
    assert_eq!(
        payouts.request(2),
        dassie_hub::client::Request::Payout { from: 1 }
    );
    let rest = bundle.entries.len() - 1;
    assert_eq!(
        payouts.take(2, page(1, rest)).unwrap(),
        Taken::Kept(bundle.height)
    );
    assert_eq!(payouts.kept().count(), 1);
    // A changed set is dropped whole, and the kept one stays.
    let mut payouts = Payouts::new(hub.rules.clone());
    let forged = PayoutPage::of(changed.height, &changed.entries, 0);
    assert!(payouts.take(2, forged).is_err());
    assert_eq!(payouts.kept().count(), 0);
}

/// `text` DSUSD, as a Payment pays it.
fn dsusd(text: &str) -> Amount {
    Amount::Token(IssuedAsset::DSUSD.amount(TokenValue::parse(text).unwrap()))
}

impl Hub {
    /// A holder of 100 DSUSD on the fake testnet: funded, with a line to
    /// DSUSD's issuer, and paid by it.
    fn dsusd_holder(&mut self, seed: u8) -> Wallet {
        let holder = Wallet::from_seed([seed; 16]);
        self.xrpl.fund(holder.account());
        self.xrpl.close();
        let line = TrustSet {
            account: holder.account(),
            limit: IssuedAsset::DSUSD.amount(TokenValue::MAX),
            fee: FEE_BASE,
            sequence: sequence(&mut self.xrpl, holder.account()),
            last_ledger_sequence: None,
            flags: 0,
            network_id: None,
            memos: Vec::new(),
            signing: Signing::by(holder.public_key()),
        };
        assert_eq!(
            submit(&mut self.xrpl, &line.sign(&holder).blob),
            "tesSUCCESS"
        );
        self.xrpl.close();
        let hundred = IssuedAsset::DSUSD.amount(TokenValue::parse("100").unwrap());
        self.xrpl.issue(holder.account(), hundred).unwrap();
        self.xrpl.close();
        holder
    }

    /// `from` pays `amount` to the escrow with `tag`, and its key as the
    /// memo, if any.
    fn pay_escrow(
        &mut self,
        from: &Wallet,
        key: Option<&IdentityKey>,
        tag: u32,
        amount: Amount,
    ) -> [u8; 32] {
        let payment = Payment {
            account: from.account(),
            destination: self.escrow(),
            destination_tag: Some(tag),
            amount,
            send_max: None,
            fee: FEE_BASE,
            sequence: sequence(&mut self.xrpl, from.account()),
            last_ledger_sequence: None,
            flags: 0,
            network_id: None,
            memos: key
                .map(|key| Memo {
                    memo_type: OPEN_MEMO_TYPE.to_vec(),
                    memo_data: key.public_key().as_bytes().to_vec(),
                })
                .into_iter()
                .collect(),
            signing: Signing::by(from.public_key()),
        };
        let signed = payment.sign(from);
        assert_eq!(submit(&mut self.xrpl, &signed.blob), "tesSUCCESS");
        self.xrpl.close();
        signed.hash
    }

    /// What the escrow holds of DSUSD, in millionths.
    fn dsusd_held(&self) -> u64 {
        let value = self
            .xrpl
            .token_balance(self.escrow(), IssuedAsset::DSUSD)
            .unwrap();
        u64::try_from(value.floor_units(6).unwrap()).unwrap()
    }
}

/// The payments of a payout set.
fn payouts(set: &dassie_hub::escrow::PayoutSet) -> Vec<&Payment> {
    set.transactions
        .iter()
        .filter_map(|transaction| match transaction {
            PayoutTransaction::Payout(payment) => Some(payment),
            _ => None,
        })
        .collect()
}

// spec/areas/hubs.md#the-escrow: a DSUSD hub's escrow is set up with its
// line to DSUSD's issuer, takes deposits of DSUSD and never of XRP, which
// is gas, and pays withdrawals in DSUSD, every fee from its own XRP. What
// the hub owes is what the escrow holds of DSUSD, to the millionth, but
// for what was never a whole millionth.
#[test]
fn a_dsusd_hub_takes_deposits_and_pays_withdrawals_in_dsusd() {
    let mut hub = Hub::found_with(dsusd_terms);
    let escrow = hub.escrow();
    let token = IssuedAsset::DSUSD;
    let line = hub.xrpl.line(escrow, token.issuer, token.currency).unwrap();
    let view = line.view(escrow).unwrap();
    assert!(view.ours.no_ripple && view.limit == TokenValue::MAX);

    // A deposit of DSUSD, with tag 0 and the key: a new account.
    let alice = hub.dsusd_holder(31);
    let alice_key = dassie_identity::TableKeygen::identity_key(&[32; 32]);
    let hash = hub.pay_escrow(&alice, Some(&alice_key), 0, dsusd("50.0000005"));
    let deposit = deposit_of(&record(&mut hub.xrpl, &hash), &hub.rules.terms).unwrap();
    assert_eq!(deposit.amount, 50_000_000, "whole millionths, rounded down");
    assert_eq!(deposit.key, Some(alice_key.public_key()));
    hub.attest(|_| ValidatorOperation::AttestDeposit(deposit));
    let number = hub.ledger.account_of(&alice_key.public_key()).unwrap();
    assert_eq!(hub.ledger.account(number).unwrap().deposited, 50_000_000);
    assert_eq!(hub.ledger.liabilities(), hub.dsusd_held());

    // XRP to the escrow is gas, never a deposit, whatever its tag.
    let gas = hub.xrpl.balance(escrow).unwrap();
    let hash = hub.pay_escrow(&alice, None, number.0, Amount::Xrp(3_000_000));
    assert_eq!(
        deposit_of(&record(&mut hub.xrpl, &hash), &hub.rules.terms),
        None
    );
    let gas = gas + 3_000_000;
    assert_eq!(hub.xrpl.balance(escrow).unwrap(), gas);

    // A withdrawal pays DSUSD, never partial; its fee is gas.
    let to = Destination {
        account: alice.account().0,
        tag: None,
    };
    hub.member(number, &alice_key, MemberOperation::SetDisbursal(to));
    let outcome = hub.member(
        number,
        &alice_key,
        MemberOperation::Withdraw {
            amount: 5_000_000,
            to,
        },
    );
    let Outcome::Applied {
        detail: Detail::Withdrawal(sequence),
        ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    let (_, withdrawal) = hub.ledger.withdrawals().next().unwrap();
    let withdrawal = withdrawal.clone();
    let payment = withdrawal_payment(&hub.rules, sequence, &withdrawal);
    assert_eq!(payment.amount, dsusd("5"));
    assert_eq!(
        (payment.fee, payment.flags, payment.send_max),
        (GAS, 0, None)
    );
    let signers: Vec<Signer> = hub.validators[..3]
        .iter()
        .map(|keys| payment.multi_sign(keys.escrow.account(), &keys.escrow))
        .collect();
    let hash = hub.submit_signed(payment, signers);
    hub.xrpl.close();
    let seen = record(&mut hub.xrpl, &hash);
    assert_eq!(
        withdrawal_outcome(&seen, &hub.rules.terms, sequence, &withdrawal),
        Some(true)
    );
    let mut short = seen.clone();
    short.delivered_token = Some(*dsusd("4.999999").token().unwrap());
    assert_eq!(
        withdrawal_outcome(&short, &hub.rules.terms, sequence, &withdrawal),
        None
    );
    hub.attest(|_| ValidatorOperation::AttestWithdrawal {
        escrow_sequence: sequence,
        delivered: true,
    });
    assert_eq!(hub.ledger.withdrawals().count(), 0);
    assert_eq!(
        hub.xrpl.token_balance(alice.account(), token),
        TokenValue::parse("54.9999995"),
        "100, less 50.0000005 in, and 5 out"
    );
    assert_eq!(hub.xrpl.balance(escrow).unwrap(), gas - GAS);
    assert_eq!(hub.ledger.account(number).unwrap().withdrawn, 5_000_000);
    // The half millionth the hub never credited stays in the escrow.
    assert_eq!(hub.ledger.liabilities(), hub.dsusd_held());
    assert!(hub.xrpl.tokens_conserved());
}

// spec/areas/hubs.md#the-escrow: a DSUSD hub's payout set pays DSUSD, all
// of each account's total, with gas as each payment's fee; a quorum's
// bundles of it pay everyone out, and the escrow pays only gas in XRP.
#[test]
fn a_dsusd_hubs_payout_set_pays_dsusd() {
    let mut hub = Hub::found_with(dsusd_terms);
    let escrow = hub.escrow();
    let alice = hub.dsusd_holder(31);
    let alice_key = dassie_identity::TableKeygen::identity_key(&[32; 32]);
    let hash = hub.pay_escrow(&alice, Some(&alice_key), 0, dsusd("40"));
    let deposit = deposit_of(&record(&mut hub.xrpl, &hash), &hub.rules.terms).unwrap();
    hub.attest(|_| ValidatorOperation::AttestDeposit(deposit));
    let number = hub.ledger.account_of(&alice_key.public_key()).unwrap();
    let to = Destination {
        account: alice.account().0,
        tag: None,
    };
    hub.member(number, &alice_key, MemberOperation::SetDisbursal(to));
    hub.attest(|_| ValidatorOperation::Shutdown);
    let Phase::ShuttingDown { ends } = hub.ledger.phase() else {
        panic!("not shutting down");
    };
    hub.block_at(ends, vec![]);
    assert_eq!(hub.ledger.phase(), Phase::Ended);

    let set = payout_set(&hub.ledger).unwrap();
    let owed = hub.ledger.account(number).unwrap();
    let alice_total = owed.balance + owed.reserve;
    let payments = payouts(&set);
    for payment in &payments {
        assert!(matches!(payment.amount, Amount::Token(_)), "{payment:?}");
        assert_eq!(payment.fee, GAS);
    }
    let alices = payments
        .iter()
        .find(|payment| payment.destination == alice.account())
        .unwrap();
    assert_eq!(
        alices.amount,
        hub.rules.terms.ledger_amount(alice_total),
        "all of it: no ledger fee in DSUSD"
    );
    let signed: Vec<(usize, PayoutBundle)> = (1..4)
        .map(|index| {
            let signatures = sign_payout_set(&set, &hub.validators[index]).unwrap();
            let bundle = PayoutBundle::of(&set, &signatures);
            bundle.verify(&hub.rules, index).unwrap();
            (index, bundle)
        })
        .collect();
    // A bundle that pays XRP instead is not one of a DSUSD hub's sets.
    let mut in_xrp = signed[0].1.clone();
    let last = in_xrp.entries.len() - 1;
    let PayoutTransaction::Payout(mut payment) = set.transactions[last].clone() else {
        panic!("a payout last");
    };
    payment.amount = Amount::Xrp(1_000_000);
    in_xrp.entries[last].transaction = payment.blob();
    assert_eq!(
        in_xrp.verify(&hub.rules, signed[0].0),
        Err(PayoutError::Transaction(last))
    );

    let bundles: Vec<(usize, &PayoutBundle)> = signed
        .iter()
        .map(|(index, bundle)| (*index, bundle))
        .collect();
    let (_, blobs) = assemble(&hub.rules, &bundles).unwrap();
    let held = hub.dsusd_held();
    let gas = hub.xrpl.balance(escrow).unwrap();
    let before = hub
        .xrpl
        .token_balance(alice.account(), IssuedAsset::DSUSD)
        .unwrap();
    for blob in &blobs {
        assert_eq!(submit(&mut hub.xrpl, blob), "tesSUCCESS");
        hub.xrpl.close();
    }
    assert_eq!(
        hub.xrpl.token_balance(alice.account(), IssuedAsset::DSUSD),
        before.checked_add(dassie_hub::rules::token_value(alice_total))
    );
    let paid: u64 = payments
        .iter()
        .map(|payment| hub.rules.terms.hub_amount(&payment.amount).unwrap())
        .sum();
    assert_eq!(hub.dsusd_held(), held - paid);
    let fees = GAS * u64::try_from(blobs.len()).unwrap();
    assert_eq!(hub.xrpl.balance(escrow).unwrap(), gas - fees, "gas alone");
    assert!(hub.xrpl.tokens_conserved());
}

// spec/areas/hubs.md#the-escrow: the validators take a token hub's escrow
// only with exactly one line beside its signer list, its line to the
// issuer as the setup makes it; an XRP hub's takes none.
#[test]
fn the_check_takes_a_token_escrow_with_its_one_line() {
    use EscrowFault::{Objects, TrustLine};
    use dassie_xrpl::api::line_flags::{
        HIGH_DEEP_FREEZE, HIGH_FREEZE, HIGH_NO_RIPPLE, LOW_DEEP_FREEZE, LOW_FREEZE, LOW_NO_RIPPLE,
    };

    let mut hub = Hub::found_with(dsusd_terms);
    let (settings, objects) = hub.settings_and_objects();
    assert_eq!((objects.others, objects.lines.len()), (1, 1));
    let rules = hub.rules.clone();
    let check = |objects: &api::AccountObjects| check_escrow(&rules, &settings, objects);
    check(&objects).unwrap();
    let mut none = objects.clone();
    none.lines.clear();
    none.others = 0;
    assert_eq!(check(&none), Err(TrustLine));
    let mut rippling = objects.clone();
    rippling.lines[0].flags &= !(LOW_NO_RIPPLE | HIGH_NO_RIPPLE);
    assert_eq!(check(&rippling), Err(TrustLine));
    let mut limited = objects.clone();
    limited.lines[0].low_limit = TokenValue::parse("1000").unwrap();
    limited.lines[0].high_limit = TokenValue::parse("1000").unwrap();
    assert_eq!(check(&limited), Err(TrustLine));
    // A freeze of the escrow's own is not as the setup makes the line; the
    // issuer's freeze is no part of the setup, so the check leaves it be.
    let escrow_low = hub.escrow() < IssuedAsset::DSUSD.issuer;
    let (ours, theirs) = if escrow_low {
        ([LOW_FREEZE, LOW_DEEP_FREEZE], HIGH_FREEZE)
    } else {
        ([HIGH_FREEZE, HIGH_DEEP_FREEZE], LOW_FREEZE)
    };
    for flag in ours {
        let mut frozen = objects.clone();
        frozen.lines[0].flags |= flag;
        assert_eq!(check(&frozen), Err(TrustLine));
    }
    let mut issuers = objects.clone();
    issuers.lines[0].flags |= theirs;
    check(&issuers).unwrap();
    let mut more = objects.clone();
    more.others = 2;
    assert_eq!(check(&more), Err(Objects));
    let mut twice = objects.clone();
    twice.lines.push(twice.lines[0]);
    twice.others = 2;
    assert_eq!(check(&twice), Err(Objects));
    let mut unread = objects.clone();
    unread.lines.clear();
    assert_eq!(check(&unread), Err(Objects), "a line that did not read");
    // The same escrow is not an XRP hub's: it owns a line.
    let mut xrp = hub.rules.clone();
    xrp.terms = terms(
        &dassie_identity::TableKeygen::identity_key(&[100; 32]),
        hub.escrow(),
    );
    assert_eq!(check_escrow(&xrp, &settings, &objects), Err(Objects));
}

// spec/designs/settlement-hubs.md#2-founding-a-hub: a token hub's setup goes
// on where it stopped, its line before the master key; a line the master
// key made to anything else breaks it.
#[test]
fn the_sponsor_sets_up_a_token_escrows_line() {
    let mut xrpl = FakeLedger::new();
    let sponsor = dassie_identity::TableKeygen::identity_key(&[100; 32]);
    let master = escrow_master(&sponsor, TESTNET_NETWORK, &NONCE);
    let terms = dsusd_terms(&sponsor, master.account());
    let nodes: Vec<IdentityKey> = (1..=4)
        .map(|i| dassie_identity::TableKeygen::identity_key(&[i; 32]))
        .collect();
    let validators = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            ValidatorKeys::derive(node, TESTNET_NETWORK, &NONCE)
                .unwrap()
                .accept(node, &terms, format!("v{i}.example:443"))
                .unwrap()
        })
        .collect();
    let rules = Rules { terms, validators };
    rules.check().unwrap();
    xrpl.fund(master.account());
    xrpl.close();
    let first = sequence(&mut xrpl, master.account());
    let all = setup(&rules, &master, first, FEE_BASE);
    assert_eq!(
        all.len(),
        4,
        "the list, RequireDest, the line, the master key"
    );
    for transaction in &all[..2] {
        assert_eq!(submit(&mut xrpl, transaction.blob()), "tesSUCCESS");
    }
    xrpl.close();
    let now = seen(&mut xrpl, master.account()).unwrap();
    let SetupStep::Submit(rest) = setup_step(&rules, &master, Some(&now), FEE_BASE) else {
        panic!("more to do");
    };
    assert_eq!(rest.len(), 1, "the line before disabling the master key");
    // A line to another currency, made while the master key still signs,
    // is a way in the sponsor kept.
    let mut other = now.clone();
    let mut line = other.objects.lines.first().copied();
    assert!(line.is_none(), "no line yet");
    line = Some(dassie_xrpl::api::TrustLine {
        low: master.account().min(IssuedAsset::DSUSD.issuer),
        high: master.account().max(IssuedAsset::DSUSD.issuer),
        currency: dassie_xrpl::codec::Currency::parse("USD").unwrap(),
        balance: TokenValue::ZERO,
        low_limit: TokenValue::MAX,
        high_limit: TokenValue::MAX,
        flags: 0,
    });
    other.objects.lines.extend(line);
    other.objects.others += 1;
    assert!(matches!(
        setup_step(&rules, &master, Some(&other), FEE_BASE),
        SetupStep::Broken(EscrowFault::Objects)
    ));
    // Otherwise it goes on, and the escrow checks.
    assert_eq!(set_up(&mut xrpl, &rules, &master), 2);
    let done = seen(&mut xrpl, master.account()).unwrap();
    check_escrow(&rules, &done.settings, &done.objects).unwrap();
    assert_eq!(done.objects.lines.len(), 1);
}

// spec/designs/settlement-hubs.md#6-deposits-and-withdrawals: if a token
// hub's issuer does not exist yet (as right after a testnet reset),
// `setup_step` never disables the master key before the trust line is
// confirmed in a validated ledger, so a failed `TrustSet` (tecNO_DST) can
// never permanently break the escrow.
#[test]
fn setup_step_never_disables_master_before_the_trust_line_exists() {
    let mut xrpl = FakeLedger::new();
    let sponsor = dassie_identity::TableKeygen::identity_key(&[10; 32]);
    let master = escrow_master(&sponsor, TESTNET_NETWORK, &NONCE);
    let terms = dsusd_terms(&sponsor, master.account());
    let validators: Vec<Acceptance> = (1..=4)
        .map(|i| {
            let node = dassie_identity::TableKeygen::identity_key(&[i; 32]);
            ValidatorKeys::derive(&node, TESTNET_NETWORK, &NONCE)
                .unwrap()
                .accept(&node, &terms, format!("v{i}.example:443"))
                .unwrap()
        })
        .collect();
    let rules = Rules { terms, validators };
    xrpl.fund(master.account());
    xrpl.close();
    // Wipe the issuer so TrustSet fails with tecNO_DST.
    xrpl.remove_account(IssuedAsset::DSUSD.issuer);
    xrpl.close();
    let now = seen(&mut xrpl, master.account()).unwrap();
    let SetupStep::Submit(batch) = setup_step(&rules, &master, Some(&now), FEE_BASE) else {
        panic!("prerequisites due");
    };
    assert_eq!(
        batch.len(),
        3,
        "List, RequireDest, Trust — no DisableMaster"
    );
    for tx in &batch {
        let _ = submit(&mut xrpl, tx.blob());
    }
    xrpl.close();
    // Master key is still enabled: the escrow is NOT broken.
    let after = seen(&mut xrpl, master.account()).unwrap();
    assert!(!after.settings.master_disabled());
    assert!(matches!(
        setup_step(&rules, &master, Some(&after), FEE_BASE),
        SetupStep::Submit(_)
    ));
    // Once the issuer is created again, setup finishes cleanly.
    xrpl.fund(IssuedAsset::DSUSD.issuer);
    xrpl.close();
    assert_eq!(set_up(&mut xrpl, &rules, &master), 2);
    let done = seen(&mut xrpl, master.account()).unwrap();
    check_escrow(&rules, &done.settings, &done.objects).unwrap();
}
