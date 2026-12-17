//! What members and validators say to each other
//! (spec/designs/settlement-hubs.md#3-the-ledger, "Receipts").
//!
//! A member submits its operations to every validator, and asks them what
//! the log holds. Validators answer with **statements** each signs alone
//! with its consensus key: an operation executed in a final block and its
//! outcome, the newest final block, an account or a hold as of a final
//! block. A member trusts a statement once f + 1 distinct validators signed
//! the same one: one of them is honest. So every message proves itself,
//! and a member need not be known to the validators
//! (spec/decisions/settlement-hubs.md).
//!
//! A payer learns of claims on its holds from the statements of the
//! operations that made them, which carry the fulfillments it needs to
//! fulfill upstream (spec/designs/settlement-hubs.md#4-peering-over-a-hub).

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use dassie_identity::{NodeKey, NodeSignatures, PublicKey, Signature};
use dassie_oer::{Encode, Reader, Writer, size};

use crate::codec::{HubDecodeError, read_key, read_signature, write_key, write_signature};
use crate::digest::{Digest, Domain};
use crate::ledger::{Account, Hold, Ledger, Outcome};
use crate::operation::{AccountNumber, Operation};
use crate::promise::HoldNumber;
use crate::rules::{Amount, HubId, Millis};
use crate::validators::{Signers, ValidatorIndex, ValidatorSet};

/// The most statements one message of an answer carries.
pub const MAX_STATEMENTS: usize = 64;

/// The most holds one [`Statement::Holds`] lists: one page of them.
pub const MAX_HOLDS_LISTED: usize = 1_024;

/// The most pages the holds of one account take: an account takes part in
/// at most `u16::MAX` holds (`ledger/member.rs`).
pub const MAX_HOLD_PAGES: usize = (u16::MAX as usize).div_ceil(MAX_HOLDS_LISTED);

/// What an account holds, as a statement tells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountView {
    /// Its key.
    pub key: PublicKey,
    /// What it can spend.
    pub balance: Amount,
    /// Its account reserve.
    pub reserve: Amount,
    /// The sequence its next operation must carry.
    pub sequence: u64,
    /// Whether it has a disbursal address.
    pub disbursal: bool,
    /// Whether it is closing.
    pub closing: bool,
    /// Everything deposits credited it, and withdrawals that came back.
    pub deposited: Amount,
    /// Everything its withdrawals took from it, ledger fees included.
    pub withdrawn: Amount,
    /// What withdrawals that came back credited it.
    pub returned: Amount,
}

/// A hold, as a statement tells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoldView {
    /// Who set the funds aside.
    pub payer: AccountNumber,
    /// Who may take from them.
    pub payee: AccountNumber,
    /// What is left in it.
    pub amount: Amount,
    /// A reduction waiting for its notice: how much, and from when.
    pub reduction: Option<(Amount, Millis)>,
    /// T of the last redeemed claim.
    pub total: Amount,
    /// W of the last redeemed claim.
    pub through: u64,
    /// What claims took and wait to pay the payee, from version 2 on
    /// (spec/decisions/signed-rejects.md): how much, and the block
    /// timestamp, by the hub's clock, from which it is paid; `(0, 0)` while
    /// nothing waits. Listed only by a page that has any, so a hub of
    /// version 1 lists its holds as before.
    pub pending: (Amount, Millis),
}

/// What a validator says the log holds, as of a final block.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Statement {
    /// `operation` was in the final block at `height`, stamped
    /// `timestamp`, at place `index` of its operations, with `outcome`.
    /// The place names it: a faulty leader may put one operation in a
    /// block twice, applied the first time and refused the second, and a
    /// member reads a block's statements in the log's order.
    Executed {
        /// The block's height.
        height: u64,
        /// Its timestamp.
        timestamp: Millis,
        /// Its place among the block's operations, from 0.
        index: u32,
        /// The operation, whole.
        operation: Operation,
        /// What became of it.
        outcome: Outcome,
    },
    /// The newest final block: what a payer waits for before it rejects a
    /// packet whose commitment expired.
    Final {
        /// Its height.
        height: u64,
        /// Its timestamp.
        timestamp: Millis,
    },
    /// The account of `key`, if it has one, after the block at `height`.
    Account {
        /// The block's height.
        height: u64,
        /// The key asked about.
        key: PublicKey,
        /// Its account, if any.
        account: Option<(AccountNumber, AccountView)>,
    },
    /// What happened below `below` is no longer kept: an account that
    /// asked from further back reads its state anew, as of `height`.
    Trimmed {
        /// The newest final block.
        height: u64,
        /// The lowest height still kept in full.
        below: u64,
    },
    /// Page `page` of `pages` of every hold `account` pays into or takes
    /// from after the block at `height`, stamped `timestamp`, in order of
    /// their numbers, [`MAX_HOLDS_LISTED`] to a page: the pages together
    /// are the whole list. What a member that can no longer read its
    /// history in order reads its holds anew from.
    Holds {
        /// The block's height.
        height: u64,
        /// Its timestamp.
        timestamp: Millis,
        /// The account.
        account: AccountNumber,
        /// This page, from 0.
        page: u16,
        /// How many pages the list takes; at least one.
        pages: u16,
        /// Its holds on this page.
        holds: Vec<(HoldNumber, HoldView)>,
    },
    /// The issuer's hold on a token hub's escrow after the block at
    /// `height`, stamped `timestamp` (spec/decisions/token-hubs.md): since
    /// which block's stamp the hub is frozen, if it is
    /// ([`Ledger::frozen`]), and whether the state a quorum attested holds
    /// the escrow ([`Issuer::holds`]). What a member reads the freeze from:
    /// while frozen, its hub's method is unavailable, its operations but
    /// claims wait for the thaw, and the hub's clock stands still
    /// (spec/areas/hubs.md#the-members-side).
    ///
    /// [`Issuer::holds`]: crate::operation::Issuer::holds
    Issuer {
        /// The block's height.
        height: u64,
        /// Its timestamp.
        timestamp: Millis,
        /// The stamp of the block from which the hub is frozen.
        frozen: Option<Millis>,
        /// Whether the issuer holds the escrow: a freeze or a transfer
        /// fee.
        held: bool,
    },
    /// The version of the hub's protocol the hub runs after the block at
    /// `height`, stamped `timestamp`, from version 2 on
    /// (spec/decisions/hub-protocol-version.md): with every answer to
    /// `Since`, so a member reads a move to a newer version from what
    /// f + 1 validators sign alike. A hub of version 1 states none, so a
    /// member of a release from before version 2 is never sent one.
    Protocol {
        /// The block's height.
        height: u64,
        /// Its timestamp.
        timestamp: Millis,
        /// The version.
        version: u16,
    },
    /// Whether a quorum checked the hub's escrow after the block at `height`,
    /// stamped `timestamp`, from version 3 on
    /// (spec/designs/settlement-hubs.md#6-deposits-and-withdrawals): with
    /// answers to `Account` and `Since`, so members send no deposit while
    /// the escrow waits to be set up and checked after a testnet reset.
    Escrow {
        /// The block's height.
        height: u64,
        /// Its timestamp.
        timestamp: Millis,
        /// Whether a quorum checked the escrow.
        checked: bool,
    },
}

/// A statement with the validator's signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedStatement {
    /// Who signs.
    pub validator: ValidatorIndex,
    /// What it says.
    pub statement: Statement,
    /// Its consensus key's signature over [`Statement::digest`].
    pub signature: Signature,
}

/// What a member asks a validator. Requests are decoded once each and
/// taken apart at once: boxing would only allocate.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Put this operation in a block.
    Submit(Operation),
    /// The account of this key.
    Account(PublicKey),
    /// The account of this number, and every hold it pays into or takes
    /// from, as of one block.
    Holds(AccountNumber),
    /// What was executed that touches `account`, from the block at `from`
    /// on, and the newest final block. A member asks it again and again:
    /// a validator tells a member nothing it did not ask for.
    Since {
        /// The account.
        account: AccountNumber,
        /// The first height of interest.
        from: u64,
    },
    /// The payout set this validator signed, once the hub ended or
    /// stalled, from its transaction at `from` on: a page at a time
    /// (spec/designs/settlement-hubs.md#9-shutdown).
    Payout {
        /// The place in the set of the first transaction asked for.
        from: u32,
    },
    /// A block stamped at or after `at`, by the validator's clock, which
    /// clamps it to its own: a payer whose packet waits for the hub asks it
    /// while it waits, so a quiet hub decides the packet in time
    /// (spec/decisions/blocks-when-wanted.md). Nothing is answered.
    Wake {
        /// When the commitment it waits on expired.
        at: Millis,
    },
}

impl AccountView {
    /// The view of `account`.
    #[must_use]
    pub const fn of(account: &Account) -> Self {
        Self {
            key: account.key,
            balance: account.balance,
            reserve: account.reserve,
            sequence: account.sequence,
            disbursal: account.disbursal.is_some(),
            closing: account.closing,
            deposited: account.deposited,
            withdrawn: account.withdrawn,
            returned: account.returned,
        }
    }
}

impl HoldView {
    /// The view of `hold`.
    #[must_use]
    pub fn of(hold: &Hold) -> Self {
        Self {
            payer: hold.payer,
            payee: hold.payee,
            amount: hold.amount,
            reduction: hold.reduction.map(|r| (r.amount, r.at)),
            total: hold.total,
            through: hold.through,
            pending: (hold.pending_amount(), hold.pending_due),
        }
    }
}

impl Statement {
    /// The digest a validator signs: the hub ID and the statement.
    #[must_use]
    pub fn digest(&self, hub: &HubId) -> Digest {
        Digest::of(Domain::Statement, &[hub.0.as_bytes(), &self.to_vec()])
    }

    /// What `ledger` says of the account of `key`.
    #[must_use]
    pub fn account(ledger: &Ledger, key: PublicKey) -> Self {
        Self::Account {
            height: ledger.height(),
            key,
            account: ledger.account_of(&key).and_then(|number| {
                ledger
                    .account(number)
                    .map(|account| (number, AccountView::of(account)))
            }),
        }
    }

    /// What `ledger` says of the holds of `account`: every one, over as
    /// many pages as they take.
    #[must_use]
    pub fn holds(ledger: &Ledger, account: AccountNumber) -> Vec<Self> {
        let listed: Vec<(HoldNumber, HoldView)> = ledger
            .holds_of(account)
            .map(|(number, hold)| (number, HoldView::of(hold)))
            .collect();
        let chunks: Vec<&[(HoldNumber, HoldView)]> = if listed.is_empty() {
            alloc::vec![&[]]
        } else {
            listed.chunks(MAX_HOLDS_LISTED).collect()
        };
        assert!(
            chunks.len() <= MAX_HOLD_PAGES,
            "more holds than an account takes part in"
        );
        let pages = u16::try_from(chunks.len()).unwrap_or(u16::MAX);
        (0u16..)
            .zip(chunks)
            .map(|(page, holds)| Self::Holds {
                height: ledger.height(),
                timestamp: ledger.timestamp(),
                account,
                page,
                pages,
                holds: holds.to_vec(),
            })
            .collect()
    }

    /// What `ledger` says of its issuer's hold on the escrow, if it is a
    /// token hub's: an XRP hub has no issuer, and is never frozen.
    #[must_use]
    pub fn issuer(ledger: &Ledger) -> Option<Self> {
        if matches!(ledger.terms().asset, crate::rules::Asset::Xrp) {
            return None;
        }
        Some(Self::Issuer {
            height: ledger.height(),
            timestamp: ledger.timestamp(),
            frozen: ledger.frozen(),
            held: ledger.issuer().holds(),
        })
    }

    /// What `ledger` says of the version of the hub's protocol it runs,
    /// once it is past version 1.
    #[must_use]
    pub const fn protocol(ledger: &Ledger) -> Option<Self> {
        if ledger.version() <= 1 {
            return None;
        }
        Some(Self::Protocol {
            height: ledger.height(),
            timestamp: ledger.timestamp(),
            version: ledger.version(),
        })
    }

    /// What `ledger` says of whether a quorum checked the hub's escrow,
    /// from [`ESCROW_STATEMENT_VERSION`](crate::rules::ESCROW_STATEMENT_VERSION)
    /// on.
    #[must_use]
    pub const fn escrow(ledger: &Ledger) -> Option<Self> {
        if ledger.version() < crate::rules::ESCROW_STATEMENT_VERSION {
            return None;
        }
        Some(Self::Escrow {
            height: ledger.height(),
            timestamp: ledger.timestamp(),
            checked: ledger.escrow().checked,
        })
    }

    /// The height it is as of.
    #[must_use]
    pub const fn height(&self) -> u64 {
        match self {
            Self::Executed { height, .. }
            | Self::Final { height, .. }
            | Self::Account { height, .. }
            | Self::Trimmed { height, .. }
            | Self::Holds { height, .. }
            | Self::Issuer { height, .. }
            | Self::Protocol { height, .. }
            | Self::Escrow { height, .. } => *height,
        }
    }
}

impl SignedStatement {
    /// Signs `statement` as validator `validator`, by `signatures`: a
    /// node's are [`Ed25519Signatures`](dassie_identity::Ed25519Signatures)
    /// (spec/decisions/hashed-signatures-in-simulations.md).
    #[must_use]
    pub fn sign(
        signatures: &dyn NodeSignatures,
        hub: &HubId,
        validator: ValidatorIndex,
        statement: Statement,
        key: &NodeKey,
    ) -> Self {
        let signature = signatures.sign(key, statement.digest(hub).as_bytes());
        Self {
            validator,
            statement,
            signature,
        }
    }

    /// Whether validator `validator` of `set` signed it, by `signatures`.
    #[must_use]
    pub fn verifies(
        &self,
        signatures: &dyn NodeSignatures,
        hub: &HubId,
        set: &ValidatorSet,
    ) -> bool {
        set.key(self.validator).is_some_and(|key| {
            signatures
                .verify(key, self.statement.digest(hub).as_bytes(), &self.signature)
                .is_ok()
        })
    }
}

/// What a page of [`Statement::Holds`] adds to its holds, at most: its tag,
/// height, timestamp, account, page, pages and count.
const HOLDS_PAGE_OVERHEAD: usize = 1 + 8 + 8 + 4 + 2 + 2 + 9;

/// The most bytes of one hold on a page of [`Statement::Holds`].
const LISTED_HOLD_BYTES: usize = 8 + HOLD_VIEW_LEN;

/// The most bytes of one page of [`Statement::Holds`].
pub const MAX_HOLDS_PAGE_BYTES: usize = HOLDS_PAGE_OVERHEAD + MAX_HOLDS_LISTED * LISTED_HOLD_BYTES;

/// The most bytes of statements an honest answer to `Holds` carries: the
/// account, and every page of its holds.
pub const MAX_HOLDS_ANSWER_BYTES: usize =
    ACCOUNT_STATEMENT_BYTES + MAX_HOLD_PAGES * MAX_HOLDS_PAGE_BYTES;

/// The most bytes of statements still waiting for agreement that a tally
/// keeps of one validator ([`Agreement`]): two answers to `Since`, which is
/// what a member's buffer holds, and an answer to `Holds`. An honest
/// validator sends no more before what it sent agrees, however many
/// messages its answers span; a faulty one fills only this much of a
/// member's memory, so a tally holds at most n times it.
pub const MAX_SIGNER_BYTES: usize =
    2 * crate::service::MAX_SINCE_ANSWER_BYTES + MAX_HOLDS_ANSWER_BYTES;

const _: () = assert!(MAX_SIGNER_BYTES >= 2 * crate::service::MAX_SINCE_ANSWER_BYTES);
const _: () = assert!(MAX_SIGNER_BYTES >= MAX_HOLDS_ANSWER_BYTES);

/// The encoded size of a [`HoldView`] at its longest, on a page that lists
/// what waits in its holds.
const HOLD_VIEW_LEN: usize = 4 + 4 + 8 + 1 + 16 + 8 + 8 + 16;

/// The most bytes of a [`Statement::Account`].
const ACCOUNT_STATEMENT_BYTES: usize = 1 + 8 + 32 + 1 + 4 + (32 + 8 * 3 + 2);

/// How far above the height f + 1 validators have reached a statement may
/// be: no honest validator signs one further ahead than the hub is, and at
/// least one of any f + 1 is honest.
pub const MAX_HEIGHTS_AHEAD: u64 = 1 << 16;

/// Signatures [`Agreement`] gave up on before their statement agreed: the
/// lowest height of them, and whose they were. A member that counted on one
/// of them, as part of an answer up to a `Final`, reads from below that
/// height again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dropped {
    /// The lowest height of a signature dropped.
    pub lowest: u64,
    /// Whose signatures were dropped.
    pub signers: Signers,
}

/// A signed statement whose signature an [`Agreement`] checked
/// ([`Agreement::check`]), which it takes in without checking it again
/// ([`Agreement::add_checked`]).
#[derive(Clone, Debug)]
pub struct Checked(SignedStatement);

impl Checked {
    /// The signed statement.
    #[must_use]
    pub const fn signed(&self) -> &SignedStatement {
        &self.0
    }
}

/// A statement some validators signed.
#[derive(Clone, Debug)]
struct Pending {
    statement: Statement,
    /// Its encoded size, which each signer's signature on it counts.
    bytes: usize,
    signers: Signers,
    agreed: bool,
}

/// Gathers signed statements until f + 1 validators agree on one.
///
/// Bounded per signer, so no validator can push out another's signatures:
/// each signer has at most `capacity / n` signatures and [`MAX_SIGNER_BYTES`]
/// of statements still waiting for agreement, and a signature past either
/// is refused.
/// Statements that agreed are kept, up to `capacity`, so that each agrees
/// once; the lowest go first. A statement further than
/// [`MAX_HEIGHTS_AHEAD`] above the height f + 1 validators have reached is
/// refused. What it drops or refuses of a statement still waiting it
/// reports ([`Agreement::take_dropped`]).
#[derive(Clone, Debug)]
pub struct Agreement {
    hub: HubId,
    set: ValidatorSet,
    /// How statements are checked.
    signatures: &'static dyn NodeSignatures,
    capacity: usize,
    quota: usize,
    pending: BTreeMap<(u64, Digest), Pending>,
    /// Per signer, its signatures on statements still waiting, and their
    /// statements' bytes.
    waiting: Vec<(usize, usize)>,
    /// Per signer, the highest height it signed a statement at.
    reached: Vec<u64>,
    dropped: Option<Dropped>,
}

impl Agreement {
    /// A collector for statements of hub `hub` by `set`, signed by
    /// `signatures`, keeping at most `capacity` statements that agreed and
    /// `capacity / n` signatures per validator on statements that wait.
    #[must_use]
    pub fn new(
        hub: HubId,
        set: ValidatorSet,
        signatures: &'static dyn NodeSignatures,
        capacity: usize,
    ) -> Self {
        let n = set.len();
        let capacity = capacity.max(1);
        Self {
            hub,
            signatures,
            quota: (capacity / n.max(1)).max(1),
            capacity,
            pending: BTreeMap::new(),
            waiting: alloc::vec![(0, 0); n],
            reached: alloc::vec![0; n],
            dropped: None,
            set,
        }
    }

    /// `signed`, if its signer in the tally's set signed it for the
    /// tally's hub: what [`Agreement::add_checked`] takes in.
    #[must_use]
    pub fn check(&self, signed: SignedStatement) -> Option<Checked> {
        signed
            .verifies(self.signatures, &self.hub, &self.set)
            .then_some(Checked(signed))
    }

    /// Takes in a signed statement. Returns the statement once f + 1
    /// validators signed it, exactly once while it is kept; a statement
    /// that does not verify is dropped.
    pub fn add(&mut self, signed: SignedStatement) -> Option<Statement> {
        let checked = self.check(signed)?;
        self.add_checked(checked)
    }

    /// Takes in a statement the tally checked ([`Agreement::check`]), as
    /// [`Agreement::add`] does, without checking its signature again.
    pub fn add_checked(&mut self, checked: Checked) -> Option<Statement> {
        let Checked(signed) = checked;
        let signer = signed.validator;
        let height = signed.statement.height();
        if let Some(reached) = self.reached.get_mut(signer.get()) {
            *reached = (*reached).max(height);
        }
        if height > self.expected().saturating_add(MAX_HEIGHTS_AHEAD) {
            self.drop_signature(height, signer);
            return None;
        }
        let key = (height, signed.statement.digest(&self.hub));
        match self.pending.get(&key) {
            Some(entry) if entry.signers.contains(signer) => return None,
            Some(entry) if entry.agreed => {
                let signers = entry.signers.with(signer);
                if let Some(entry) = self.pending.get_mut(&key) {
                    entry.signers = signers;
                }
                return None;
            }
            _ => {}
        }
        // A signer at its quota, of count or bytes, has its new signature
        // refused, not its old ones dropped: the lowest are the ones to
        // agree first, and once they did the signer has room again.
        let bytes = signed.statement.encoded_len();
        if self.full(signer, bytes) {
            self.drop_signature(height, signer);
            return None;
        }
        let entry = self.pending.entry(key).or_insert_with(|| Pending {
            statement: signed.statement,
            bytes,
            signers: Signers::NONE,
            agreed: false,
        });
        entry.signers = entry.signers.with(signer);
        if let Some((count, held)) = self.waiting.get_mut(signer.get()) {
            *count = count.saturating_add(1);
            *held = held.saturating_add(bytes);
        }
        self.agree(key)
    }

    /// The highest height f + 1 validators have each reached: one of them
    /// is honest, so the hub has reached it.
    fn expected(&self) -> u64 {
        let mut reached = self.reached.clone();
        reached.sort_unstable_by(|a, b| b.cmp(a));
        reached
            .get(self.set.one_honest().saturating_sub(1))
            .copied()
            .unwrap_or(0)
    }

    /// Marks the statement at `key` agreed if f + 1 signed it, and takes
    /// its signatures off their signers' counts.
    fn agree(&mut self, key: (u64, Digest)) -> Option<Statement> {
        let needed = self.set.one_honest();
        let entry = self.pending.get_mut(&key)?;
        if entry.agreed || entry.signers.count() < needed {
            return None;
        }
        entry.agreed = true;
        let (statement, signers, bytes) = (entry.statement.clone(), entry.signers, entry.bytes);
        for index in signers.iter() {
            if let Some((count, held)) = self.waiting.get_mut(index.get()) {
                *count = count.saturating_sub(1);
                *held = held.saturating_sub(bytes);
            }
        }
        // One more agreed: at most one over the bound.
        if self.pending.values().filter(|p| p.agreed).count() > self.capacity {
            let lowest = self.pending.iter().find(|(_, p)| p.agreed).map(|(k, _)| *k);
            if let Some(lowest) = lowest {
                self.pending.remove(&lowest);
            }
        }
        Some(statement)
    }

    /// Whether `signer` has its quota of signatures on statements still
    /// waiting, or one more of `bytes` would pass [`MAX_SIGNER_BYTES`].
    fn full(&self, signer: ValidatorIndex, bytes: usize) -> bool {
        self.waiting.get(signer.get()).is_some_and(|(count, held)| {
            *count >= self.quota || held.saturating_add(bytes) > MAX_SIGNER_BYTES
        })
    }

    fn drop_signature(&mut self, height: u64, signer: ValidatorIndex) {
        self.dropped = Some(match self.dropped {
            Some(dropped) => Dropped {
                lowest: dropped.lowest.min(height),
                signers: dropped.signers.with(signer),
            },
            None => Dropped {
                lowest: height,
                signers: Signers::NONE.with(signer),
            },
        });
    }

    /// What was dropped or refused of statements still waiting since the
    /// last call, if anything.
    pub fn take_dropped(&mut self) -> Option<Dropped> {
        self.dropped.take()
    }

    /// Forgets statements below `height`.
    pub fn forget_below(&mut self, height: u64) {
        self.pending = self.pending.split_off(&(height, Digest::default()));
        self.waiting = self.count_waiting();
    }

    fn count_waiting(&self) -> Vec<(usize, usize)> {
        let mut waiting = alloc::vec![(0usize, 0usize); self.set.len()];
        for entry in self.pending.values().filter(|p| !p.agreed) {
            for index in entry.signers.iter() {
                if let Some((count, held)) = waiting.get_mut(index.get()) {
                    *count = count.saturating_add(1);
                    *held = held.saturating_add(entry.bytes);
                }
            }
        }
        waiting
    }

    /// The bytes of statements still waiting that validator `v` signed.
    #[must_use]
    pub fn waiting_bytes(&self, v: ValidatorIndex) -> usize {
        self.waiting.get(v.get()).map_or(0, |(_, held)| *held)
    }

    /// Asserts its bounds.
    pub fn check_invariants(&self) {
        assert_eq!(
            self.waiting,
            self.count_waiting(),
            "agreement counts out of step"
        );
        assert!(
            self.waiting
                .iter()
                .all(|(count, held)| *count <= self.quota && *held <= MAX_SIGNER_BYTES),
            "a signer over its quota"
        );
        assert!(
            self.pending.values().filter(|p| p.agreed).count() <= self.capacity,
            "agreed statements over their bound"
        );
    }
}

// Encoding: a CHOICE is a one-byte tag; options a presence byte.

impl Encode for AccountView {
    fn encoded_len(&self) -> usize {
        32 + 8 * 3 + 2 + 8 * 3
    }

    fn encode_to(&self, writer: &mut Writer<'_>) {
        write_key(writer, &self.key);
        writer.write_u64(self.balance);
        writer.write_u64(self.reserve);
        writer.write_u64(self.sequence);
        writer.write_bool(self.disbursal);
        writer.write_bool(self.closing);
        writer.write_u64(self.deposited);
        writer.write_u64(self.withdrawn);
        writer.write_u64(self.returned);
    }
}

impl AccountView {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, HubDecodeError> {
        Ok(Self {
            key: read_key(reader)?,
            balance: reader.read_u64()?,
            reserve: reader.read_u64()?,
            sequence: reader.read_u64()?,
            disbursal: reader.read_bool()?,
            closing: reader.read_bool()?,
            deposited: reader.read_u64()?,
            withdrawn: reader.read_u64()?,
            returned: reader.read_u64()?,
        })
    }
}

impl HoldView {
    /// Whether claims wait in it.
    #[must_use]
    pub const fn waits(&self) -> bool {
        self.pending.0 > 0 || self.pending.1 > 0
    }

    fn encode_with(&self, writer: &mut Writer<'_>, waiting: bool) {
        writer.write_u32(self.payer.0);
        writer.write_u32(self.payee.0);
        writer.write_u64(self.amount);
        writer.write_bool(self.reduction.is_some());
        let (amount, at) = self.reduction.unwrap_or((0, 0));
        writer.write_u64(amount);
        writer.write_u64(at);
        writer.write_u64(self.total);
        writer.write_u64(self.through);
        if waiting {
            writer.write_u64(self.pending.0);
            writer.write_u64(self.pending.1);
        }
    }

    /// Decodes a hold as a page lists it: with what waits in it if the page
    /// lists that.
    fn decode(reader: &mut Reader<'_>, waiting: bool) -> Result<Self, HubDecodeError> {
        let mut view = Self::decode_v1(reader)?;
        if waiting {
            view.pending = (reader.read_u64()?, reader.read_u64()?);
        }
        Ok(view)
    }

    fn decode_v1(reader: &mut Reader<'_>) -> Result<Self, HubDecodeError> {
        let payer = AccountNumber(reader.read_u32()?);
        let payee = AccountNumber(reader.read_u32()?);
        let amount = reader.read_u64()?;
        let has_reduction = reader.read_bool()?;
        let reduction = (reader.read_u64()?, reader.read_u64()?);
        if !has_reduction && reduction != (0, 0) {
            return Err(HubDecodeError::Invalid("reduction without presence"));
        }
        Ok(Self {
            payer,
            payee,
            amount,
            reduction: has_reduction.then_some(reduction),
            total: reader.read_u64()?,
            through: reader.read_u64()?,
            pending: (0, 0),
        })
    }
}

impl Encode for Statement {
    fn encoded_len(&self) -> usize {
        1 + 8
            + match self {
                Self::Executed {
                    operation, outcome, ..
                } => 8 + 4 + operation.encoded_len() + outcome.encoded_len(),
                Self::Final { .. } | Self::Trimmed { .. } => 8,
                Self::Issuer { .. } => 8 + 1 + 8 + 1,
                Self::Protocol { .. } => 8 + 2,
                Self::Escrow { .. } => 8 + 1,
                Self::Account { account, .. } => {
                    32 + 1 + account.map_or(0, |(_, view)| 4 + view.encoded_len())
                }
                Self::Holds { holds, .. } => {
                    let waiting = holds.iter().any(|(_, view)| view.waits());
                    8 + 4
                        + 2
                        + 2
                        + size::quantity(holds.len())
                        + holds.len() * (8 + HOLD_VIEW_LEN - if waiting { 0 } else { 16 })
                }
            }
    }

    fn encode_to(&self, writer: &mut Writer<'_>) {
        match self {
            Self::Executed {
                height,
                timestamp,
                index,
                operation,
                outcome,
            } => {
                writer.write_u8(0);
                writer.write_u64(*height);
                writer.write_u64(*timestamp);
                writer.write_u32(*index);
                operation.encode_to(writer);
                outcome.encode_to(writer);
            }
            Self::Final { height, timestamp } => {
                writer.write_u8(1);
                writer.write_u64(*height);
                writer.write_u64(*timestamp);
            }
            Self::Account { .. } => self.encode_account(writer),
            Self::Trimmed { height, below } => {
                writer.write_u8(3);
                writer.write_u64(*height);
                writer.write_u64(*below);
            }
            Self::Holds { .. } => self.encode_holds(writer),
            Self::Issuer {
                height,
                timestamp,
                frozen,
                held,
            } => {
                writer.write_u8(5);
                writer.write_u64(*height);
                writer.write_u64(*timestamp);
                writer.write_bool(frozen.is_some());
                writer.write_u64(frozen.unwrap_or(0));
                writer.write_bool(*held);
            }
            Self::Protocol {
                height,
                timestamp,
                version,
            } => {
                writer.write_u8(6);
                writer.write_u64(*height);
                writer.write_u64(*timestamp);
                writer.write_u16(*version);
            }
            Self::Escrow {
                height,
                timestamp,
                checked,
            } => {
                writer.write_u8(8);
                writer.write_u64(*height);
                writer.write_u64(*timestamp);
                writer.write_bool(*checked);
            }
        }
    }
}

impl Statement {
    fn encode_account(&self, writer: &mut Writer<'_>) {
        let Self::Account {
            height,
            key,
            account,
        } = self
        else {
            return;
        };
        writer.write_u8(2);
        writer.write_u64(*height);
        write_key(writer, key);
        writer.write_bool(account.is_some());
        if let Some((number, view)) = account {
            writer.write_u32(number.0);
            view.encode_to(writer);
        }
    }

    fn encode_holds(&self, writer: &mut Writer<'_>) {
        let Self::Holds {
            height,
            timestamp,
            account,
            page,
            pages,
            holds,
        } = self
        else {
            return;
        };
        // A page that lists what waits in its holds has a tag of its own,
        // so one of a hub of version 1 is laid out as before.
        let waiting = holds.iter().any(|(_, view)| view.waits());
        writer.write_u8(if waiting { 7 } else { 4 });
        writer.write_u64(*height);
        writer.write_u64(*timestamp);
        writer.write_u32(account.0);
        writer.write_u16(*page);
        writer.write_u16(*pages);
        writer.write_quantity(holds.len());
        for (number, view) in holds {
            writer.write_u64(number.0);
            view.encode_with(writer, waiting);
        }
    }

    fn decode_holds(
        reader: &mut Reader<'_>,
        height: u64,
        waiting: bool,
    ) -> Result<Self, HubDecodeError> {
        let timestamp = reader.read_u64()?;
        let account = AccountNumber(reader.read_u32()?);
        let page = reader.read_u16()?;
        let pages = reader.read_u16()?;
        if page >= pages || usize::from(pages) > MAX_HOLD_PAGES {
            return Err(HubDecodeError::Invalid("page"));
        }
        let count = reader.read_quantity(MAX_HOLDS_LISTED)?;
        let mut holds = Vec::with_capacity(count);
        for _ in 0..count {
            holds.push((
                HoldNumber(reader.read_u64()?),
                HoldView::decode(reader, waiting)?,
            ));
        }
        // One encoding per page: one that lists what waits has some.
        if waiting && !holds.iter().any(|(_, view)| view.waits()) {
            return Err(HubDecodeError::Invalid(
                "a page of holds where nothing waits",
            ));
        }
        Ok(Self::Holds {
            height,
            timestamp,
            account,
            page,
            pages,
            holds,
        })
    }
}

impl Statement {
    /// Decodes a statement.
    pub fn decode(reader: &mut Reader<'_>) -> Result<Self, HubDecodeError> {
        let tag = reader.read_u8()?;
        let height = reader.read_u64()?;
        Ok(match tag {
            0 => Self::Executed {
                height,
                timestamp: reader.read_u64()?,
                index: reader.read_u32()?,
                operation: Operation::decode(reader)?,
                outcome: Outcome::decode(reader)?,
            },
            1 => Self::Final {
                height,
                timestamp: reader.read_u64()?,
            },
            2 => {
                let key = read_key(reader)?;
                let account = if reader.read_bool()? {
                    Some((
                        AccountNumber(reader.read_u32()?),
                        AccountView::decode(reader)?,
                    ))
                } else {
                    None
                };
                Self::Account {
                    height,
                    key,
                    account,
                }
            }
            3 => Self::Trimmed {
                height,
                below: reader.read_u64()?,
            },
            4 => Self::decode_holds(reader, height, false)?,
            7 => Self::decode_holds(reader, height, true)?,
            6 => Self::Protocol {
                height,
                timestamp: reader.read_u64()?,
                version: reader.read_u16()?,
            },
            8 => Self::Escrow {
                height,
                timestamp: reader.read_u64()?,
                checked: reader.read_bool()?,
            },
            5 => {
                let timestamp = reader.read_u64()?;
                let is_frozen = reader.read_bool()?;
                let since = reader.read_u64()?;
                if !is_frozen && since != 0 {
                    return Err(HubDecodeError::Invalid("freeze without presence"));
                }
                Self::Issuer {
                    height,
                    timestamp,
                    frozen: is_frozen.then_some(since),
                    held: reader.read_bool()?,
                }
            }
            other => return Err(HubDecodeError::UnknownChoice(u64::from(other))),
        })
    }
}

impl Encode for SignedStatement {
    fn encoded_len(&self) -> usize {
        1 + self.statement.encoded_len() + 64
    }

    fn encode_to(&self, writer: &mut Writer<'_>) {
        writer.write_u8(u8::try_from(self.validator.get()).unwrap_or(u8::MAX));
        self.statement.encode_to(writer);
        write_signature(writer, &self.signature);
    }
}

impl SignedStatement {
    /// Decodes a signed statement; whether it verifies is the caller's.
    pub fn decode(reader: &mut Reader<'_>) -> Result<Self, HubDecodeError> {
        let validator = ValidatorIndex::new(usize::from(reader.read_u8()?))
            .ok_or(HubDecodeError::Invalid("validator index"))?;
        Ok(Self {
            validator,
            statement: Statement::decode(reader)?,
            signature: read_signature(reader)?,
        })
    }

    /// Encodes a list of signed statements, as one message of an answer.
    #[must_use]
    pub fn encode_list(statements: &[Self]) -> Vec<u8> {
        let length = size::quantity(statements.len())
            + statements.iter().map(Encode::encoded_len).sum::<usize>();
        let mut bytes = alloc::vec![0; length];
        let mut writer = Writer::new(&mut bytes);
        writer.write_quantity(statements.len());
        for statement in statements {
            statement.encode_to(&mut writer);
        }
        bytes
    }

    /// Decodes a list of signed statements.
    pub fn decode_list(input: &[u8]) -> Result<Vec<Self>, HubDecodeError> {
        let mut reader = Reader::new(input);
        let count = reader.read_quantity(MAX_STATEMENTS)?;
        let mut list = Vec::with_capacity(count);
        for _ in 0..count {
            list.push(Self::decode(&mut reader)?);
        }
        reader.finish()?;
        Ok(list)
    }
}

impl Encode for Request {
    fn encoded_len(&self) -> usize {
        1 + match self {
            Self::Submit(operation) => operation.encoded_len(),
            Self::Account(_) => 32,
            Self::Holds(_) => 4,
            Self::Since { .. } => 4 + 8,
            Self::Payout { .. } => 4,
            Self::Wake { .. } => 8,
        }
    }

    fn encode_to(&self, writer: &mut Writer<'_>) {
        match self {
            Self::Submit(operation) => {
                writer.write_u8(0);
                operation.encode_to(writer);
            }
            Self::Account(key) => {
                writer.write_u8(1);
                write_key(writer, key);
            }
            Self::Since { account, from } => {
                writer.write_u8(2);
                writer.write_u32(account.0);
                writer.write_u64(*from);
            }
            Self::Holds(account) => {
                writer.write_u8(3);
                writer.write_u32(account.0);
            }
            Self::Payout { from } => {
                writer.write_u8(4);
                writer.write_u32(*from);
            }
            Self::Wake { at } => {
                writer.write_u8(5);
                writer.write_u64(*at);
            }
        }
    }
}

impl Request {
    /// Decodes a request that fills `input`.
    pub fn decode_exact(input: &[u8]) -> Result<Self, HubDecodeError> {
        let mut reader = Reader::new(input);
        let request = match reader.read_u8()? {
            0 => Self::Submit(Operation::decode(&mut reader)?),
            1 => Self::Account(read_key(&mut reader)?),
            2 => Self::Since {
                account: AccountNumber(reader.read_u32()?),
                from: reader.read_u64()?,
            },
            3 => Self::Holds(AccountNumber(reader.read_u32()?)),
            4 => Self::Payout {
                from: reader.read_u32()?,
            },
            5 => Self::Wake {
                at: reader.read_u64()?,
            },
            other => return Err(HubDecodeError::UnknownChoice(u64::from(other))),
        };
        reader.finish()?;
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::Detail;
    use dassie_identity::Ed25519Signatures;

    fn set() -> (ValidatorSet, Vec<NodeKey>) {
        let keys: Vec<NodeKey> = (1..=4).map(|i| NodeKey::from_bytes(&[i; 32])).collect();
        (
            ValidatorSet::new(keys.iter().map(NodeKey::public_key).collect()).unwrap(),
            keys,
        )
    }

    #[test]
    fn f_plus_one_matching_statements_make_an_agreement() {
        let hub = HubId(Digest([1; 32]));
        let (set, keys) = set();
        let mut agreement = Agreement::new(hub, set, &Ed25519Signatures, 16);
        let fact = Statement::Final {
            height: 5,
            timestamp: 100,
        };
        let lie = Statement::Final {
            height: 5,
            timestamp: 999,
        };
        let sign = |i: usize, s: &Statement| {
            SignedStatement::sign(
                &Ed25519Signatures,
                &hub,
                ValidatorIndex::new(i).unwrap(),
                s.clone(),
                &keys[i],
            )
        };
        assert_eq!(agreement.add(sign(0, &lie)), None);
        assert_eq!(agreement.add(sign(1, &fact)), None);
        // The same validator twice counts once.
        assert_eq!(agreement.add(sign(1, &fact)), None);
        assert_eq!(agreement.add(sign(2, &fact)), Some(fact.clone()));
        assert_eq!(agreement.add(sign(3, &fact)), None, "agreed once");
        // A forged signature counts for nothing.
        let mut forged = sign(0, &fact);
        forged.validator = ValidatorIndex::new(3).unwrap();
        assert_eq!(agreement.add(forged), None);
    }

    #[test]
    fn one_validators_flood_never_pushes_out_anothers_signatures() {
        let hub = HubId(Digest([1; 32]));
        let (set, keys) = set();
        let mut agreement = Agreement::new(hub, set, &Ed25519Signatures, 16);
        let sign = |i: usize, s: Statement| {
            SignedStatement::sign(
                &Ed25519Signatures,
                &hub,
                ValidatorIndex::new(i).unwrap(),
                s,
                &keys[i],
            )
        };
        let fact = Statement::Final {
            height: 5,
            timestamp: 100,
        };
        assert_eq!(agreement.add(sign(1, fact.clone())), None);
        // Validator 0 signs many statements, near and far ahead.
        for k in 0..1_000u64 {
            for height in [6 + k, u64::MAX - k] {
                let flood = Statement::Final {
                    height,
                    timestamp: k,
                };
                assert_eq!(agreement.add(sign(0, flood)), None);
            }
            agreement.check_invariants();
        }
        let dropped = agreement.take_dropped().unwrap();
        assert_eq!(
            dropped.signers,
            Signers::NONE.with(ValidatorIndex::new(0).unwrap())
        );
        assert_eq!(agreement.add(sign(2, fact.clone())), Some(fact));
        agreement.check_invariants();
    }

    /// A statement that a claim of 1024 commitments executed at `height`.
    fn large(hub: &HubId, height: u64) -> Statement {
        use crate::operation::{MemberOperation, SignedMemberOperation};
        use crate::promise::{Commitment, Fulfilled, Signed};
        let fulfilled = Fulfilled {
            commitment: Signed {
                value: Commitment {
                    hold: HoldNumber(1),
                    sequence: height,
                    amount: 1,
                    condition: [0; 32],
                    expiry: 0,
                },
                signature: Signature::from_bytes([0; 64]),
            },
            fulfillment: [0; 32],
        };
        let claim = MemberOperation::Claim {
            hold: HoldNumber(1),
            fulfilled: alloc::vec![fulfilled; crate::operation::MAX_COMMITMENTS],
        };
        let key = NodeKey::from_bytes(&[9; 32]);
        Statement::Executed {
            height,
            timestamp: height,
            index: 0,
            operation: Operation::Member(SignedMemberOperation::sign(
                hub,
                AccountNumber(1),
                height,
                10,
                claim,
                &key,
            )),
            outcome: Outcome::Refused(crate::ledger::Refusal::Sequence),
        }
    }

    // A validator signing large statements fills only its own bytes: a
    // signature past them is refused and reported, and the others agree.
    #[test]
    fn one_validators_large_statements_stay_within_its_bytes() {
        let hub = HubId(Digest([1; 32]));
        let (set, keys) = set();
        let mut agreement = Agreement::new(hub, set, &Ed25519Signatures, 4 * 4096);
        let sign = |i: usize, s: Statement| {
            SignedStatement::sign(
                &Ed25519Signatures,
                &hub,
                ValidatorIndex::new(i).unwrap(),
                s,
                &keys[i],
            )
        };
        let size = large(&hub, 1).encoded_len();
        let flood = MAX_SIGNER_BYTES / size + 4;
        let faulty = ValidatorIndex::new(0).unwrap();
        for height in 0..u64::try_from(flood).unwrap() {
            assert_eq!(agreement.add(sign(0, large(&hub, 10 + height))), None);
        }
        assert!(agreement.waiting_bytes(faulty) <= MAX_SIGNER_BYTES);
        let dropped = agreement.take_dropped().unwrap();
        assert_eq!(dropped.signers, Signers::NONE.with(faulty));
        let fact = large(&hub, 5);
        assert_eq!(agreement.add(sign(1, fact.clone())), None);
        assert_eq!(agreement.add(sign(2, fact.clone())), Some(fact));
        agreement.check_invariants();
    }

    #[test]
    fn a_signer_over_its_quota_is_refused_and_it_says_so() {
        let hub = HubId(Digest([1; 32]));
        let (set, keys) = set();
        // Four signatures per validator wait at most.
        let mut agreement = Agreement::new(hub, set, &Ed25519Signatures, 16);
        let final_at = |height: u64| Statement::Final {
            height,
            timestamp: height,
        };
        let sign = |i: usize, s: Statement| {
            SignedStatement::sign(
                &Ed25519Signatures,
                &hub,
                ValidatorIndex::new(i).unwrap(),
                s,
                &keys[i],
            )
        };
        for height in 10..14 {
            assert_eq!(agreement.add(sign(1, final_at(height))), None);
        }
        assert_eq!(agreement.take_dropped(), None);
        assert_eq!(agreement.add(sign(1, final_at(14))), None);
        let dropped = agreement.take_dropped().unwrap();
        assert_eq!(dropped.lowest, 14);
        // What it holds still agrees, and makes room once it did.
        assert_eq!(agreement.add(sign(2, final_at(10))), Some(final_at(10)));
        assert_eq!(agreement.add(sign(2, final_at(14))), None);
        assert_eq!(agreement.add(sign(1, final_at(14))), Some(final_at(14)));
        agreement.check_invariants();
    }

    #[test]
    fn statements_round_trip() {
        let hub = HubId(Digest([1; 32]));
        let (_, keys) = set();
        let key = NodeKey::from_bytes(&[9; 32]).public_key();
        let statements = [
            Statement::Final {
                height: 1,
                timestamp: 2,
            },
            Statement::Account {
                height: 3,
                key,
                account: Some((
                    AccountNumber(4),
                    AccountView {
                        key,
                        balance: 5,
                        reserve: 6,
                        sequence: 7,
                        disbursal: true,
                        closing: false,
                        deposited: 8,
                        withdrawn: 9,
                        returned: 10,
                    },
                )),
            },
            Statement::Account {
                height: 3,
                key,
                account: None,
            },
            Statement::Executed {
                height: 13,
                timestamp: 14,
                index: 15,
                operation: Operation::Validator(crate::operation::SignedValidatorOperation::sign(
                    &hub,
                    ValidatorIndex::new(0).unwrap(),
                    1,
                    crate::operation::ValidatorOperation::Shutdown,
                    &keys[0],
                )),
                outcome: Outcome::Applied {
                    fee: 0,
                    detail: Detail::Hold(HoldNumber(3)),
                },
            },
        ];
        let signed: Vec<SignedStatement> = statements
            .iter()
            .map(|s| {
                SignedStatement::sign(
                    &Ed25519Signatures,
                    &hub,
                    ValidatorIndex::new(2).unwrap(),
                    s.clone(),
                    &keys[2],
                )
            })
            .collect();
        let bytes = SignedStatement::encode_list(&signed);
        assert_eq!(SignedStatement::decode_list(&bytes).unwrap(), signed);
    }

    // The holds of an account are listed whole, over as many pages as they
    // take, each a statement of its own.
    #[test]
    fn every_hold_is_listed_over_pages() {
        let (rules, _) = crate::rules::tests::rules(4);
        let mut ledger = Ledger::genesis(rules, 1_000).unwrap();
        let payee = AccountNumber(1);
        let count = MAX_HOLDS_LISTED + 500;
        for n in 1..=u64::try_from(count).unwrap() {
            let hold = crate::ledger::Hold {
                payer: AccountNumber(2),
                payee,
                amount: n,
                reserve: 0,
                reduction: None,
                total: 0,
                through: 0,
                claimed: BTreeMap::new(),
                pending: BTreeMap::new(),
                pending_due: 0,
            };
            ledger.holds.insert(HoldNumber(n), hold);
            ledger.hold_index.insert((payee, HoldNumber(n)));
        }
        let pages = Statement::holds(&ledger, payee);
        assert_eq!(pages.len(), 2);
        let mut listed = Vec::new();
        for statement in &pages {
            let bytes = statement.to_vec();
            let mut reader = Reader::new(&bytes);
            assert_eq!(&Statement::decode(&mut reader).unwrap(), statement);
            let Statement::Holds { holds, pages, .. } = statement else {
                panic!("not holds");
            };
            assert_eq!(*pages, 2);
            assert!(statement.encoded_len() <= MAX_HOLDS_PAGE_BYTES);
            listed.extend(holds.iter().map(|(number, _)| *number));
        }
        assert_eq!(listed.len(), count, "every hold");
        assert!(listed.windows(2).all(|w| w[0] < w[1]));
    }

    // What a member that can no longer read its history in order is told.
    #[test]
    fn what_a_resync_reads_round_trips() {
        let hub = HubId(Digest([1; 32]));
        let (_, keys) = set();
        let view = HoldView {
            payer: AccountNumber(1),
            payee: AccountNumber(2),
            amount: 10,
            reduction: None,
            total: 11,
            through: 12,
            pending: (0, 0),
        };
        let signed: Vec<SignedStatement> = [
            Statement::Holds {
                height: 8,
                timestamp: 9,
                account: AccountNumber(2),
                page: 1,
                pages: 2,
                holds: alloc::vec![
                    (HoldNumber(9), view),
                    (
                        HoldNumber(10),
                        HoldView {
                            reduction: Some((3, 4)),
                            ..view
                        },
                    ),
                ],
            },
            Statement::Trimmed {
                height: 8,
                below: 4,
            },
        ]
        .into_iter()
        .map(|s| {
            SignedStatement::sign(
                &Ed25519Signatures,
                &hub,
                ValidatorIndex::new(1).unwrap(),
                s,
                &keys[1],
            )
        })
        .collect();
        let bytes = SignedStatement::encode_list(&signed);
        assert_eq!(SignedStatement::decode_list(&bytes).unwrap(), signed);
    }

    // What a member reads a token hub's freeze from: only a token hub's
    // validators say it, and a freeze is said with its stamp alone.
    #[test]
    fn the_issuers_hold_round_trips() {
        let hub = HubId(Digest([1; 32]));
        let (_, keys) = set();
        let signed: Vec<SignedStatement> = [
            Statement::Issuer {
                height: 8,
                timestamp: 9,
                frozen: Some(7),
                held: true,
            },
            Statement::Issuer {
                height: 9,
                timestamp: 10,
                frozen: None,
                held: true,
            },
        ]
        .into_iter()
        .map(|s| {
            SignedStatement::sign(
                &Ed25519Signatures,
                &hub,
                ValidatorIndex::new(1).unwrap(),
                s,
                &keys[1],
            )
        })
        .collect();
        let bytes = SignedStatement::encode_list(&signed);
        assert_eq!(SignedStatement::decode_list(&bytes).unwrap(), signed);
        for statement in &signed {
            assert_eq!(
                statement.statement.encoded_len(),
                statement.statement.to_vec().len()
            );
        }
        // A stamp without the presence that says there is one.
        let mut bytes = Statement::Issuer {
            height: 9,
            timestamp: 10,
            frozen: None,
            held: false,
        }
        .to_vec();
        bytes[1 + 8 + 8 + 1 + 7] = 1;
        assert!(Statement::decode(&mut Reader::new(&bytes)).is_err());
        let xrp = crate::ledger::tests::Hub::new();
        assert_eq!(
            Statement::issuer(&xrp.ledger),
            None,
            "an XRP hub has no issuer"
        );
        let token = crate::ledger::tests::Hub::with(|rules| {
            rules.terms = crate::rules::tests::token_terms(rules.terms.clone());
        });
        let ledger = &token.ledger;
        let unheld = Statement::Issuer {
            height: ledger.height(),
            timestamp: ledger.timestamp(),
            frozen: None,
            held: false,
        };
        assert_eq!(Statement::issuer(ledger), Some(unheld));
    }

    #[test]
    fn requests_and_outcomes_round_trip() {
        let key = NodeKey::from_bytes(&[9; 32]).public_key();
        for request in [
            Request::Account(key),
            Request::Payout { from: 3 },
            Request::Holds(AccountNumber(5)),
            Request::Since {
                account: AccountNumber(2),
                from: 9,
            },
            Request::Wake {
                at: 1_800_000_000_000,
            },
        ] {
            assert_eq!(Request::decode_exact(&request.to_vec()).unwrap(), request);
        }
        use crate::ledger::{Failure, Refusal};
        let failures = [
            Failure::Funds,
            Failure::Missing,
            Failure::NotYours,
            Failure::Full,
            Failure::TooSmall,
            Failure::Claim,
            Failure::NoDisbursal,
            Failure::Busy,
            Failure::ShuttingDown,
            Failure::Exists,
            Failure::Stale,
            Failure::Destination,
        ];
        let refusals = [
            Refusal::Unknown,
            Refusal::Signature,
            Refusal::Sequence,
            Refusal::Fee,
            Refusal::NotAllowed,
            Refusal::Frozen,
        ];
        let outcomes = failures
            .into_iter()
            .map(|reason| Outcome::Failed { fee: 3, reason })
            .chain(refusals.into_iter().map(Outcome::Refused))
            .chain([
                Outcome::Applied {
                    fee: 1,
                    detail: Detail::None,
                },
                Outcome::Applied {
                    fee: 1,
                    detail: Detail::Account(AccountNumber(7)),
                },
                Outcome::Applied {
                    fee: 1,
                    detail: Detail::Paid(9),
                },
                Outcome::Applied {
                    fee: 1,
                    detail: Detail::Withdrawal(4),
                },
            ]);
        for outcome in outcomes {
            let bytes = outcome.to_vec();
            let mut reader = Reader::new(&bytes);
            assert_eq!(Outcome::decode(&mut reader).unwrap(), outcome);
            reader.finish().unwrap();
        }
    }
}
