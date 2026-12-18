//! Making the moves between the owner book of each hub's asset (on the
//! node's XRPL account on the hub's network: `xrpl-testnet-xrp` for the
//! testnet's XRP hub, `xrpl-testnet-dsusd` for its DSUSD hub, `xrpl-xrp`
//! and `xrpl-rlusd` for mainnet's) and the node's account in that hub that
//! `hub_funding.rs` decides on, keeping the one on its way in the
//! database, and the owner's view and moves (spec/areas/hubs.md#in-the-node).
//! A node is in one hub per asset ([hubs-only](spec/decisions/hubs-only.md)):
//! each hub's moves go on their own, under the scheme over it. Amounts
//! are counted in the hub asset's smallest unit, drops of XRP or millionths
//! of a token, which the books count alike (`UNITS_PER_DROP`); the XRP
//! Ledger's fee is XRP the account pays, never taken out of a token's move.
//! Before a token hub's withdrawal, the escrow's gas is checked, and topped
//! up from the XRP owner book of the hub's network if short
//! (spec/decisions/token-hubs.md).

use dassie_connector::OnItsWay;
use dassie_hub::member::{HubAccount, UNITS_PER_DROP};
use dassie_ledger::{LedgerId, Name};
use dassie_peer::MAX_OWN_HUBS;
use dassie_settlement::{
    Effect, ExternalAsset, LedgerStatus, OwnerMemo, OwnerPayment, OwnerPaymentState, SchemeError,
    policy,
};
use dassie_xrpl::XrplAccount;

use super::hub_funding::{
    Direction, Funding, Gas, GasNext, GasSeen, Held, LEAST_ESCROW_GAS_DROPS, Move, Planned,
    Standing,
};
use super::{Core, EngineError, hub_events};
use crate::store::{HubFundingRow, HubMoveRow};

/// How lately a hub must have made progress for the node to deposit into
/// it, by itself or for the owner: a few minutes, well within the hour a
/// stall takes to be judged on the founding terms, and many times the
/// message window, so a hub that goes on always has.
const DEPOSITS_NEED_PROGRESS_MS: u64 = 5 * 60 * 1_000;

/// The most XRP Ledger fee a payment out of an owner book is sized to leave
/// room for, in drops: XRP the account pays, from the XRP book.
const XRPL_FEE_DROPS: u64 = dassie_xrpl::account::MAX_FEE_DROPS;
/// How long the owner book's account reads every ledger after the node
/// last told it a move is near: the node tells it again at every check
/// while a withdrawal to it is due or on its way, so this only needs to
/// outlast the moment from the hub executing the withdrawal to the XRP
/// Ledger applying the escrow's payment, which its validators submit
/// within a block or so. Past it, the account sees the payment by its
/// hint, or at the latest by its heartbeat.
const NEAR_MS: u64 = 120_000;

/// The fee a payment out of the owner book on `ledger` holds back of the
/// owner's funds there, in the book asset's smallest unit: the XRP Ledger's
/// fee from the XRP book, and nothing from a token's, whose fee is XRP the
/// account pays as the XRP book's gas.
fn book_fee(ledger: LedgerId) -> u64 {
    if ledger.asset().code == "XRP" {
        XRPL_FEE_DROPS
    } else {
        0
    }
}

/// `smallest` of the asset of the hub of `scheme`, in its smallest unit at
/// scale 6, for the owner to read as the command line shows it: `2.5 XRP`,
/// `0.000001 DSUSD`. The asset is the last word of the scheme's ID
/// (spec/decisions/hub-scheme-names.md), where the ledger's books count
/// DSUSD as `USD`.
fn in_asset(scheme: Name, smallest: u64) -> String {
    let whole = smallest / 1_000_000;
    let fraction = format!("{:06}", smallest % 1_000_000);
    let fraction = fraction.trim_end_matches('0');
    let code = scheme
        .as_str()
        .rsplit('-')
        .next()
        .unwrap_or("XRP")
        .to_ascii_uppercase();
    if fraction.is_empty() {
        format!("{whole} {code}")
    } else {
        format!("{whole}.{fraction} {code}")
    }
}

/// The ledger of the owner book of what a hub on `hub` holds: the book of
/// that asset on the hub's underlying ledger, which the hub's deposits
/// leave and its withdrawals reach (spec/areas/hubs.md#in-the-node). On
/// the testnet, XRP for the XRP hub and DSUSD for the DSUSD hub; on
/// mainnet, XRP for the XRP hub and RLUSD for the RLUSD hub, each of the
/// hub's realm. `None` for a ledger that is no hub's.
pub(crate) const fn owner_book_ledger(hub: LedgerId) -> Option<LedgerId> {
    match hub {
        LedgerId::HubXrplTestnetXrp => Some(LedgerId::XrplTestnetXrp),
        LedgerId::HubXrplTestnetDsusdUsd => Some(LedgerId::XrplTestnetDsusdUsd),
        LedgerId::HubXrplXrp => Some(LedgerId::XrplXrp),
        LedgerId::HubXrplRlusdUsd => Some(LedgerId::XrplRlusdUsd),
        LedgerId::StubUsd
        | LedgerId::XrplTestnetXrp
        | LedgerId::XrplXrp
        | LedgerId::XrplTestnetRlusdUsd
        | LedgerId::XrplRlusdUsd
        | LedgerId::XrplTestnetDsusdUsd => None,
    }
}

/// The ledger of the XRP owner book on the network of a hub on `hub`: the
/// owner book of its network's XRP hub. A token hub's escrow pays the XRP
/// Ledger's fees in XRP, which the node reads and tops up from it
/// (spec/decisions/token-hubs.md). `None` for a ledger that is no hub's.
pub(super) const fn gas_book_ledger(hub: LedgerId) -> Option<LedgerId> {
    match hub {
        LedgerId::HubXrplTestnetXrp | LedgerId::HubXrplTestnetDsusdUsd => {
            owner_book_ledger(LedgerId::HubXrplTestnetXrp)
        }
        LedgerId::HubXrplXrp | LedgerId::HubXrplRlusdUsd => owner_book_ledger(LedgerId::HubXrplXrp),
        LedgerId::StubUsd
        | LedgerId::XrplTestnetXrp
        | LedgerId::XrplXrp
        | LedgerId::XrplTestnetRlusdUsd
        | LedgerId::XrplRlusdUsd
        | LedgerId::XrplTestnetDsusdUsd => None,
    }
}

/// The ledger of the owner book that funds the escrow of a hub a node of
/// `realm` founds: XRP on the XRP Ledger network of its realm, the
/// testnet's or mainnet's (spec/areas/hubs.md#founding-a-hub).
const fn founding_ledger(realm: dassie_node_core::config::Realm) -> LedgerId {
    match super::ledger_realm(realm) {
        dassie_ledger::Realm::Test => LedgerId::XrplTestnetXrp,
        dassie_ledger::Realm::Live => LedgerId::XrplXrp,
    }
}

/// A hold of ours or toward us in the hub, as the owner sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubHold {
    /// The peer on its other side, if the node peers with it over the hub.
    pub peer: Option<dassie_identity::NodeId>,
    /// The other side's account.
    pub account: u32,
    /// What is left in it, in internal units.
    pub amount: u64,
    /// For a hold of ours toward a peer the node peers with over the hub,
    /// the peer's allotment, its share of what the node can hold, the
    /// default credit while that covers every peer
    /// (spec/decisions/hold-allotment.md).
    pub allotment: Option<u64>,
}

/// The node's account in one hub and its funding, as the owner sees them.
/// Amounts are in internal units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubStatus {
    /// The hub's ID.
    pub hub_id: [u8; 32],
    /// The scheme over the hub, which names its ledger and asset.
    pub scheme: Name,
    /// Our account's number, once the hub has said it.
    pub account: Option<u32>,
    /// How the account stands with the hub.
    pub status: LedgerStatus,
    /// What it can spend, as last agreed.
    pub balance: u64,
    /// Its account reserve.
    pub reserve: u64,
    /// What deposits credited it.
    pub deposited: u64,
    /// What withdrawals took from it.
    pub withdrawn: u64,
    /// What withdrawals that came back credited it.
    pub returned: u64,
    /// Our holds toward peers.
    pub paying: Vec<HubHold>,
    /// Peers' holds toward us.
    pub taking: Vec<HubHold>,
    /// What the node keeps in the hub near: the owner's, or the default.
    pub target: u64,
    /// Whether the owner set the target.
    pub target_by_owner: bool,
    /// The floor, a step below the target.
    pub floor: u64,
    /// The ceiling, a step above it.
    pub ceiling: u64,
    /// Whether the node moves funds by itself.
    pub automatic: bool,
    /// Until when the owner's last move pauses the automatic ones.
    pub paused_until_ms: Option<u64>,
    /// The move on its way.
    pub moving: Option<Move>,
    /// Whether it is late: the owner should look, and nothing is paid
    /// again for it.
    pub late: bool,
    /// The move the owner gave up, which way and how much in the hub
    /// asset's smallest unit, while it holds the node's own moves back: the
    /// other side may yet show it.
    pub given_up: Option<(Direction, u64)>,
    /// How many validators the hub has, and how many answer.
    pub validators: (usize, usize),
    /// The stamp of the hub's block from which a token hub's issuer
    /// freezes it, as f + 1 validators last said
    /// (spec/areas/hubs.md#a-frozen-hub).
    pub frozen_since_ms: Option<u64>,
    /// Whether the issuer holds the escrow: frozen, or charging a transfer
    /// fee.
    pub escrow_held: bool,
    /// Whether f + 1 validators report that a quorum has not checked the
    /// hub's escrow (such as after a testnet reset): meanwhile the hub
    /// credits no deposits and the node sends none.
    pub escrow_unchecked: bool,
    /// Whether the hub stalled, is shutting down or ended, as the node's
    /// account in it judges (spec/areas/hubs.md#a-hub-that-failed): it
    /// takes nothing more, and the node moves nothing into or out of it.
    pub stopped: bool,
    /// Whether the node keeps a quorum's payout set of the hub: it ended
    /// for good, and the owner may leave it
    /// (spec/areas/hubs.md#leaving-a-hub-that-ended).
    pub ended: bool,
    /// Whether settling over the hub is under way ([`Core::hub_settling`]);
    /// in [`Core::owner_hub_statuses`], also while a request of ours to
    /// settle over it is on its way or due.
    pub settling: bool,
    /// The pool against the peerings over the hub, once a check judged it.
    pub liquidity: Option<HubLiquidity>,
}

/// A hub's pool against the node's peerings over it, as the last check
/// found it (spec/decisions/slots-by-liquidity.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HubLiquidity {
    /// What the node can have on hold toward its peers there, in internal
    /// units: the balance and its holds toward them.
    pub pool: u64,
    /// The peerings with a method over the hub, those being ended or
    /// winding it down aside.
    pub peerings: usize,
    /// How many of them the pool covers at a largest packet each.
    pub covered: u64,
    /// Since when the pool has fallen short of them, without covering them
    /// with the margin since.
    pub short_since_ms: Option<u64>,
    /// From when the node ends peerings over the hub, if the pool is still
    /// short then; never on a node outside the core without downlinks.
    pub ends_from_ms: Option<u64>,
    /// Whether the node takes no new downlink over the hub.
    pub refusing_downlinks: bool,
    /// Whether it takes no new core peer over the hub either, nor asks
    /// one.
    pub refusing_core: bool,
}

/// Internal units in the hub asset's smallest unit, rounded up: a floor is
/// never short.
const fn drops_up(units: u64) -> u64 {
    units.div_ceil(UNITS_PER_DROP)
}

/// A move as the database keeps it.
fn row(funding: &Funding) -> HubFundingRow {
    HubFundingRow {
        paused_until_ms: funding.paused_until_ms,
        moving: funding.moving.map(|moving| HubMoveRow {
            deposit: moving.direction == Direction::Deposit,
            drops: moving.drops,
            target: moving.target,
            payment: moving.payment.as_str().into(),
            by_owner: moving.owner,
            sent_ms: moving.sent_ms,
            applied_ms: moving.applied_ms,
        }),
        given_up: funding
            .given_up
            .map(|(direction, drops)| (direction == Direction::Deposit, drops)),
    }
}

/// A move from what the database keeps.
fn from_row(row: &HubMoveRow) -> Result<Move, String> {
    Ok(Move {
        direction: if row.deposit {
            Direction::Deposit
        } else {
            Direction::Withdraw
        },
        drops: row.drops,
        owner: row.by_owner,
        target: row.target,
        payment: Name::new(&row.payment).map_err(|_| "a hub move's payment ID".to_string())?,
        sent_ms: row.sent_ms,
        applied_ms: row.applied_ms,
    })
}

/// A hub's moves as the database keeps them, with the owner's choices,
/// checked as of `now_ms`.
fn restored(
    now_ms: u64,
    interval_ms: u64,
    (automatic, target): (bool, Option<u64>),
    row: &HubFundingRow,
) -> Result<Funding, String> {
    let mut funding = Funding::new(now_ms, interval_ms);
    funding.automatic = automatic;
    funding.target = target;
    funding.paused_until_ms = row.paused_until_ms;
    funding.moving = row.moving.as_ref().map(from_row).transpose()?;
    funding.given_up = row.given_up.map(|(deposit, drops)| {
        let direction = if deposit {
            Direction::Deposit
        } else {
            Direction::Withdraw
        };
        (direction, drops)
    });
    Ok(funding)
}

/// The hubs the node is in, each by the scheme over it.
impl Core {
    /// The active schemes over a hub, in their order: those on a hub's
    /// ledger, each the node's account in a hub once it has one. The stub
    /// with commitments, which stands in for a member in tests and
    /// simulations, is in no hub. A ledger has at most one active scheme
    /// (spec/areas/settlement.md#schemes-and-ledgers), and there is a
    /// hub's ledger per asset a hub may hold, so there are at most
    /// [`MAX_OWN_HUBS`].
    pub(super) fn hub_schemes(&self) -> Vec<Name> {
        let hubs: Vec<Name> = self
            .schemes
            .iter()
            .filter(|(_, active)| {
                active.over_hub && owner_book_ledger(active.scheme.ledger()).is_some()
            })
            .map(|(name, _)| *name)
            .collect();
        assert!(hubs.len() <= MAX_OWN_HUBS, "a scheme per hub's ledger");
        hubs
    }

    /// Restores the moves of each hub the node is in from the database, or
    /// from the batch where it changed them since, and forgets those of a
    /// scheme no longer over a hub, which the database keeps. A hub's moves
    /// are read once, when its scheme starts.
    ///
    /// # Errors
    ///
    /// The database failed, or holds what it may not.
    pub(super) fn load_funding(&mut self) -> Result<(), String> {
        let hubs = self.hub_schemes();
        self.funding.retain(|scheme, _| hubs.contains(scheme));
        for scheme in hubs {
            if self.funding.contains_key(&scheme) {
                continue;
            }
            // A hub left in this step is added again as one never added:
            // what the database still keeps of the one before goes with
            // this step (spec/areas/hubs.md#leaving-a-hub-that-ended).
            let stored = if self
                .batch
                .schemes_let_go
                .iter()
                .any(|(gone, _)| *gone == scheme)
            {
                crate::store::HubFunding::default()
            } else {
                self.store.hub_funding(scheme).map_err(|e| e.to_string())?
            };
            let automatic = self
                .batch
                .hub_automatic
                .get(&scheme)
                .copied()
                .unwrap_or(stored.automatic);
            let target = self
                .batch
                .hub_target
                .get(&scheme)
                .copied()
                .unwrap_or(stored.target);
            let row = self.batch.hub_funding.get(&scheme).unwrap_or(&stored.row);
            let chosen = (automatic, target);
            let funding = restored(self.now_ms, self.settle.interval_ms, chosen, row)?;
            self.funding.insert(scheme, funding);
        }
        assert!(self.funding.len() <= MAX_OWN_HUBS, "a funding per hub");
        Ok(())
    }

    /// [`load_funding`](Self::load_funding) in a step.
    // A database that cannot be read leaves the core unable to tell a move
    // on its way from none: it stops, as when a write fails, and restarts
    // from the disk.
    #[allow(clippy::panic)]
    pub(super) fn follow_hubs(&mut self) {
        if let Err(error) = self.load_funding() {
            panic!("reading a hub's funding failed: {error}");
        }
    }

    /// Each hub's moves hold their bounds: at most one funding per hub,
    /// and each its own ([`Funding::check_invariants`]).
    pub(super) fn check_funding(&self) {
        assert!(self.funding.len() <= MAX_OWN_HUBS, "a funding per hub");
        for funding in self.funding.values() {
            funding.check_invariants(self.now_ms);
        }
    }

    /// Keeps the moves' state of the hub of `scheme` with this batch. The
    /// prices count a move on its way ([`moves_on_their_way`](Self::moves_on_their_way)),
    /// so they are built again.
    pub(super) fn keep_funding(&mut self, scheme: Name) {
        if let Some(funding) = self.funding.get(&scheme) {
            self.batch.hub_funding.insert(scheme, row(funding));
            self.prices.due = true;
        }
    }

    /// What each hub's move on its way carries that the ledger it leaves
    /// no longer shows, by that ledger, for the prices to count toward its
    /// asset (spec/decisions/passive-rebalancing.md): held there until its
    /// payment applies; then, for a deposit the XRP Ledger applied, gone
    /// from the owner book while the hub scheme's books, running, show they
    /// have not booked it ([`deposits_booked`](dassie_settlement::SettlementScheme::deposits_booked)).
    /// Whatever the node cannot tell, as after a restart before its books
    /// took a state of the account, or while the hub scheme has failed, it
    /// counts as on neither ledger: the asset reads short of the move,
    /// never above what the owner holds. A withdrawal's payment applies
    /// when the hub executes it; from then on it is landing, gone from the
    /// hub's ledger until the owner book's account books it arriving
    /// ([`Landing`](super::hub_funding::Landing)), or a while passed, or a
    /// withdrawal came back to the hub, which the node cannot tell from it.
    pub(super) fn moves_on_their_way(&self) -> Vec<(LedgerId, OnItsWay)> {
        let mut moves = Vec::new();
        for (&scheme, funding) in &self.funding {
            if let Some(landing) = funding.landing
                && landing.counts(self.now_ms, self.hub_returned(scheme))
                && let Some(active) = self
                    .schemes
                    .get(&scheme)
                    .filter(|active| active.failed.is_none())
            {
                moves.push((
                    active.scheme.ledger(),
                    OnItsWay {
                        held: 0,
                        gone: u128::from(landing.drops) * u128::from(UNITS_PER_DROP),
                    },
                ));
            }
            let Some(moving) = funding.moving else {
                continue;
            };
            let leaves = match moving.direction {
                Direction::Deposit => self.owner_book(scheme),
                Direction::Withdraw => {
                    (self.schemes.get(&scheme)).map(|active| (scheme, active.scheme.ledger()))
                }
            };
            let Some((leaves, ledger)) = leaves else {
                continue;
            };
            let amount = u128::from(moving.drops) * u128::from(UNITS_PER_DROP);
            let not_booked = || {
                (self.schemes.get(&scheme))
                    .filter(|active| active.failed.is_none())
                    .and_then(|active| active.scheme.deposits_booked())
                    .is_some_and(|deposited| deposited < moving.target)
            };
            let on_its_way = if self.owner_payment_hold(leaves, moving.payment).is_some() {
                OnItsWay {
                    held: amount,
                    gone: 0,
                }
            } else if moving.direction == Direction::Deposit
                && self.paying(scheme) == OwnerPaymentState::Applied
                && not_booked()
            {
                OnItsWay {
                    held: 0,
                    gone: amount,
                }
            } else {
                continue;
            };
            moves.push((ledger, on_its_way));
        }
        moves
    }

    /// The `returned` counter of the node's account in the hub of
    /// `scheme`, while the account is in step with the hub: what
    /// withdrawals the escrow could not pay brought back.
    fn hub_returned(&self, scheme: Name) -> Option<u64> {
        self.hub_account(scheme)
            .filter(|account| account.is_synced())
            .and_then(HubAccount::view)
            .map(|(_, view)| view.returned)
    }

    /// Follows the withdrawal of each hub that is landing on its owner
    /// book (spec/decisions/passive-rebalancing.md) by what `scheme`, on
    /// `ledger`, booked: the hub executed the owner's payment on its way,
    /// or the owner book booked a deposit, which may be that withdrawal
    /// arriving ([`Funding::executed`], [`Funding::arrived`]). The prices
    /// count it, so they are built again when it changes.
    pub(super) fn follow_landings(&mut self, scheme: Name, ledger: LedgerId, effects: &[Effect]) {
        let now = self.now_ms;
        let mut changed = false;
        for effect in effects {
            if let Effect::OwnerPaid { id, applied: true } = effect
                && let Some(funding) = self.funding.get_mut(&scheme)
            {
                changed |= funding.executed(now, *id);
            }
        }
        let funded: Vec<Name> = self
            .funding
            .keys()
            .copied()
            .filter(|hub| self.owner_book(*hub) == Some((scheme, ledger)))
            .collect();
        for effect in effects {
            let Effect::Deposit { amount } = effect else {
                continue;
            };
            if amount % UNITS_PER_DROP != 0 {
                continue;
            }
            for hub in &funded {
                if let Some(funding) = self.funding.get_mut(hub) {
                    changed |= funding.arrived(amount / UNITS_PER_DROP);
                }
            }
        }
        if changed {
            self.prices.due = true;
        }
    }

    /// Whether a move between the hub of `scheme` and its owner book is on
    /// its way: the scheme is not removed meanwhile, since the move is its
    /// account's in that hub.
    pub(super) fn hub_move_on_its_way(&self, scheme: Name) -> bool {
        self.funding
            .get(&scheme)
            .is_some_and(|funding| funding.moving.is_some())
    }

    /// The scheme that books `ledger`, if one is active: a ledger has at
    /// most one (spec/areas/settlement.md#schemes-and-ledgers).
    fn book_on(&self, ledger: LedgerId) -> Option<Name> {
        self.schemes
            .iter()
            .find(|(_, active)| active.scheme.ledger() == ledger)
            .map(|(name, _)| *name)
    }

    /// The owner book of the asset of the hub of `scheme`, and its ledger:
    /// the active scheme on that asset's ledger, whether the node peers on
    /// it or not (spec/areas/settlement.md#owner-books). `None` while the
    /// hub scheme or the book is not active.
    fn owner_book(&self, scheme: Name) -> Option<(Name, LedgerId)> {
        let hub = self.schemes.get(&scheme)?.scheme.ledger();
        let ledger = owner_book_ledger(hub)?;
        Some((self.book_on(ledger)?, ledger))
    }

    /// The owner book that funds the escrow of a hub the node founds, and
    /// its ledger: `None` while none is active.
    fn founding_book(&self) -> Option<(Name, LedgerId)> {
        let ledger = founding_ledger(self.realm);
        Some((self.book_on(ledger)?, ledger))
    }

    /// The XRP owner book on the network of the hub of `scheme`, and its
    /// ledger ([`gas_book_ledger`]): where a token hub's escrow's gas is
    /// read and paid from. `None` while the hub scheme or the book is not
    /// active.
    fn gas_book(&self, scheme: Name) -> Option<(Name, LedgerId)> {
        let hub = self.schemes.get(&scheme)?.scheme.ledger();
        let ledger = gas_book_ledger(hub)?;
        Some((self.book_on(ledger)?, ledger))
    }

    /// Why an owner's move into or out of the hub of `scheme` is refused
    /// while the node has no agreed view of its account there that it read
    /// up to ([`Core::held`]) (spec/areas/hubs.md#in-the-node): an account
    /// that failed reads nothing more, and says why; one the hub numbered,
    /// whose newest agreed state the node is still reading, waits only a
    /// while, to try again shortly; before the hub numbered one, the reason
    /// is `otherwise`. The account keeps the number the hub gave it, so the
    /// number shows the account exists while its view is behind.
    fn no_agreed_view(&self, scheme: Name, otherwise: &str) -> EngineError {
        let Some(account) = self.hub_account(scheme) else {
            return EngineError::Precondition(otherwise.into());
        };
        if let LedgerStatus::Failed(why) = account.status() {
            return EngineError::Precondition(format!(
                "the node's account in the hub failed: {why}"
            ));
        }
        if account.number().is_none() {
            return EngineError::Precondition(otherwise.into());
        }
        EngineError::Exhausted(
            "the node is still reading its account in the hub up to what the hub's validators \
             last agreed: try again shortly"
                .into(),
        )
    }

    /// The node's account in the hub of `scheme`, while the scheme runs.
    pub(super) fn hub_account(&self, scheme: Name) -> Option<&HubAccount> {
        let active = self.schemes.get(&scheme)?;
        if active.failed.is_some() {
            return None;
        }
        let asset = self.assets.get(&active.asset?)?;
        let any: &dyn core::any::Any = asset.asset.as_ref();
        any.downcast_ref::<HubAccount>()
    }

    /// The node's account in the first of its hubs, while its scheme runs.
    #[cfg(feature = "testing")]
    fn first_hub_account(&self) -> Option<&HubAccount> {
        self.hub_schemes()
            .into_iter()
            .find_map(|scheme| self.hub_account(scheme))
    }

    /// The scheme of the hub an owner's call names by `scheme`, the
    /// settlement scheme over it: a node is in one hub per scheme, and a
    /// scheme names its hub for good, while a hub's ID changes when it is
    /// founded anew (spec/areas/rpc.md#the-contract).
    ///
    /// # Errors
    ///
    /// None named, or not a hub scheme; or the node runs no hub over it.
    pub(super) fn chosen_hub(&self, scheme: &str) -> Result<Name, EngineError> {
        if scheme.is_empty() {
            return Err(EngineError::Invalid(
                "name the hub by the settlement scheme over it, as its status gives it".into(),
            ));
        }
        if dassie_hub::member::account_id(scheme).is_none() {
            return Err(EngineError::Invalid(format!(
                "{scheme:?} is not a settlement hub scheme"
            )));
        }
        self.hub_schemes()
            .into_iter()
            .find(|running| running.as_str() == scheme && self.hub_account(*running).is_some())
            .ok_or_else(|| EngineError::NotFound(format!("the node runs no hub over {scheme}")))
    }

    /// The scheme over the node's first hub, while it runs, or none: the
    /// hub of a node in one, for tests.
    #[cfg(any(test, feature = "testing"))]
    fn first_hub_scheme(&self) -> String {
        self.hub_status()
            .map(|status| status.scheme.as_str().to_owned())
            .unwrap_or_default()
    }

    /// The sequence the account in the node's first hub learnt its next
    /// operation carries, from the operations of its own it read and the
    /// states agreed, for a simulation to tell whether it read those the
    /// hub applied. Not its newest state's, which it asks for only every
    /// few seconds.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hub_sequence(&self) -> Option<u64> {
        self.first_hub_account()?.sequence()
    }

    /// How far the account in the node's first hub read the hub, for a
    /// simulation to tell one behind from one in step: the height through
    /// which it read every operation that touched it, the height of the
    /// state it last heard of itself, and whether it reads its state anew.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hub_reading(&self) -> Option<(u64, Option<u64>, bool)> {
        let account = self.first_hub_account()?;
        Some((
            account.cursor(),
            account.view().map(|(height, _)| *height),
            account.is_resyncing(),
        ))
    }

    /// The peerings over the hub of `scheme`: each peer's node and its
    /// account in the hub, as the scheme knows it, which for a peer paid
    /// into the hub is not the none it gave at peering
    /// (spec/designs/settlement-hubs.md#5-joining); 0 for a peer without
    /// one.
    fn hub_peerings(&self, scheme: Name) -> Vec<(dassie_identity::NodeId, u32)> {
        let Some(active) = self.schemes.get(&scheme) else {
            return Vec::new();
        };
        let Some(method) = dassie_peer::wire::SchemeId::parse(scheme.as_str()) else {
            return Vec::new();
        };
        // Every peering with a method over the hub, whichever of its
        // methods comes first (spec/areas/network.md#settlement-methods).
        self.peer
            .active_peers()
            .filter_map(|(node, peering)| {
                peering.method(method)?;
                let peer = Name::new(node.as_str()).ok()?;
                let number = active.scheme.peer_hub_account(peer).unwrap_or(0);
                Some((*node, number))
            })
            .collect()
    }

    /// What a swap paid on `ledger` costs the node, in parts per million
    /// of what it pays, rounded up (spec/decisions/peer-swaps.md): over a
    /// hub, the hub's fee on an operation per least settlement, since the
    /// payer pays the gas of the settlements that follow, and the XRP
    /// Ledger's fee on a deposit from the owner book that refills the hub,
    /// over the least such a deposit moves, a step of that hub's target.
    /// All of it from the hub's rules and the node's own settings, which no
    /// message carries. Nothing on a method over no hub; `None` while the
    /// scheme has stopped, or a token hub's deposit fee, which is XRP, has
    /// no rate in the token.
    pub(super) fn swap_costs_ppm(&self, ledger: LedgerId) -> Option<u32> {
        let (&scheme, active) = self
            .schemes
            .iter()
            .find(|(_, active)| active.scheme.ledger() == ledger)?;
        if active.failed.is_some() {
            return None;
        }
        // The stub with commitments peers as over a hub, without one: no
        // rules, no fees.
        let Some(account) = self.hub_account(scheme).filter(|_| active.over_hub) else {
            return Some(0);
        };
        let fees = account.terms().fees;
        let million = 1_000_000u128;
        let per = |cost: u64, over: u64| -> Option<u128> {
            let over = u128::from(over);
            (over > 0).then(|| (u128::from(cost) * million).div_ceil(over))
        };
        let (max_packet, _) = self.limits_of(scheme)?;
        let gas = fees.operation.saturating_mul(UNITS_PER_DROP);
        let gas_ppm = per(gas, policy::minimum(max_packet))?;
        let step = policy::hub_step(self.hub_target(scheme)?);
        let deposit = XRPL_FEE_DROPS.saturating_mul(UNITS_PER_DROP);
        let deposit = if ledger.asset().code == "XRP" {
            deposit
        } else {
            let book = gas_book_ledger(ledger)?;
            let max_age = self.connector.config().max_rate_age_ms;
            let table = &self.prices.table;
            table
                .convert_at_spot(book, ledger, deposit, self.now_ms(), max_age)
                .ok()?
        };
        let move_ppm = per(deposit, step)?;
        u32::try_from(gas_ppm.saturating_add(move_ppm)).ok()
    }

    /// What the node keeps in the hub of `scheme` near, in internal units:
    /// the target its owner set, checked when set ([`check_target`]) and
    /// kept from ten largest packets to the most an owner may set, should
    /// the largest packet change since; or the default
    /// (spec/decisions/generous-hub-target.md). In the largest packet on
    /// the hub's ledger; none on a scheme the node does not run.
    pub(super) fn hub_target(&self, scheme: Name) -> Option<u64> {
        let (max_packet, _) = self.limits_of(scheme)?;
        let target = self
            .funding
            .get(&scheme)
            .and_then(|funding| funding.target)
            .map_or_else(
                || policy::hub_target(max_packet),
                |target| {
                    target.clamp(
                        policy::least_hub_target(max_packet),
                        policy::MOST_HUB_TARGET,
                    )
                },
            );
        Some(target)
    }

    /// The hub account as last agreed, once the account read up to it.
    /// What the node keeps there is what it put in: the balance and the
    /// reserves, and its holds toward peers, which are the credit it
    /// extends them over the hub, paid in advance. Its peers' holds toward
    /// it count nowhere: they are the peers' until it takes them, and what
    /// it takes joins the balance (spec/decisions/generous-hub-target.md).
    pub(super) fn held(account: &HubAccount) -> Option<Held> {
        let hold_reserve = account.terms().fees.hold_reserve;
        account
            .view()
            .filter(|_| account.is_synced())
            .map(|(_, view)| {
                let number = account.number();
                let paying = account
                    .holds()
                    .filter(|(_, hold)| Some(hold.payer) == number)
                    .count();
                let ours: u64 = account
                    .holds()
                    .filter(|(_, hold)| Some(hold.payer) == number)
                    .map(|(_, hold)| hold.amount)
                    .fold(0, u64::saturating_add);
                let hold_reserves =
                    hold_reserve.saturating_mul(u64::try_from(paying).unwrap_or(u64::MAX));
                Held {
                    balance: view.balance,
                    kept: view
                        .balance
                        .saturating_add(view.reserve)
                        .saturating_add(hold_reserves)
                        .saturating_add(ours),
                    ours,
                    deposited: view.deposited,
                    withdrawn: view.withdrawn,
                }
            })
    }

    /// What a move of the hub of `scheme` is decided from, while the
    /// scheme runs.
    pub(super) fn standing(&self, scheme: Name) -> Option<Standing> {
        let account = self.hub_account(scheme)?;
        let active = self.schemes.get(&scheme)?;
        let terms = account.terms();
        let fees = terms.fees;
        let target = self.hub_target(scheme)?;
        let (max_packet, credit) = self.limits_of(scheme)?;
        let (floor, ceiling) = policy::hub_limits(target);
        let (floor, ceiling) = (drops_up(floor), ceiling / UNITS_PER_DROP);
        let peerings = u64::try_from(self.hub_peerings(scheme).len()).unwrap_or(u64::MAX);
        let least_spendable = drops_up(policy::hub_spendable(max_packet, credit, peerings, target));
        let unfunded = active
            .asset
            .and_then(|asset| self.assets.get(&asset))
            .is_some_and(|asset| asset.asset.status() == LedgerStatus::Unfunded);
        // A hub whose scheme is not in step with it, a token hub its
        // validators say is frozen, or a hub that stalled, is shutting down
        // or ended, is unavailable: nothing moves into or out of it
        // (spec/areas/hubs.md#a-frozen-hub, spec/areas/hubs.md#a-hub-that-failed).
        let unavailable = active.scheme.status() != LedgerStatus::Synced
            || account.frozen().is_some()
            || !active.scheme.can_receive();
        // What a withdrawal could take once the account's operations ahead
        // of it executed, as the scheme pays it; nothing while the scheme
        // cannot tell.
        let spendable = active
            .asset
            .and_then(|asset| self.assets.get(&asset))
            .and_then(|asset| active.scheme.owner_spendable(Some(asset.asset.as_ref())))
            .map_or(0, |units| units / UNITS_PER_DROP);
        Some(Standing {
            held: Self::held(account),
            spendable,
            unfunded,
            unavailable,
            credits_deposits: self.takes_deposits(scheme),
            floor,
            ceiling,
            least_spendable,
            least_pool: drops_up(self.least_pool(scheme)?),
            pool_step: policy::hub_step(target) / UNITS_PER_DROP,
            opening: fees
                .account_reserve
                .saturating_add(fees.starting_balance)
                .max(terms.new_account_minimum()),
            least_payout: fees.least_payout,
            ledger_fee: fees.ledger,
            withdrawal_fees: fees.operation.saturating_add(fees.ledger),
            least_deposit: drops_up(max_packet),
            xrpl: self
                .owner_book(scheme)
                .and_then(|book| self.book_spendable(book)),
            gas_kept: self
                .owner_book(scheme)
                .map_or(0, |(_, ledger)| self.gas_kept(ledger)),
            hub_owner: self.owner_available(active.scheme.ledger()) / UNITS_PER_DROP,
            hub_posted: self.owner_posted(active.scheme.ledger()) / UNITS_PER_DROP,
            // A hub that shut down, stalled or has not made progress
            // lately takes no deposit for the owner's payments: they wait
            // out their deadlines.
            promised: if self.takes_deposits(scheme) {
                drops_up(
                    u64::try_from(self.promised_on(active.scheme.ledger())).unwrap_or(u64::MAX),
                )
            } else {
                0
            },
            paying: self.paying(scheme),
        })
    }

    /// What the owner may move out of the XRPL account through the owner
    /// book `(scheme, ledger)`, in its asset's smallest unit, after the
    /// fee it holds back ([`book_fee`]); `None` while the book does not
    /// run, or its account is not up to date with its ledger and could sign
    /// nothing.
    fn book_spendable(&self, (scheme, ledger): (Name, LedgerId)) -> Option<u64> {
        let active = self.schemes.get(&scheme)?;
        let synced = self
            .assets
            .get(&active.asset?)
            .is_some_and(|asset| asset.asset.status() == LedgerStatus::Synced);
        if active.failed.is_some() || !active.scheme.has_synced() || !synced {
            return None;
        }
        let funds = self.owner_available(ledger) / UNITS_PER_DROP;
        Some(funds.saturating_sub(book_fee(ledger)))
    }

    /// What the node's own deposits leave in the owner book on `ledger`, in
    /// the book asset's smallest unit: from the XRP book of a network
    /// whose token hub the node is in, the gas that hub's escrow and the
    /// token book's payments spend, a token hub escrow's least gas twice
    /// over, since a deposit may otherwise take all of it; nothing
    /// otherwise, where the XRP pays for nothing else
    /// (spec/decisions/generous-hub-target.md).
    pub(super) fn gas_kept(&self, ledger: LedgerId) -> u64 {
        let pays_gas = self.schemes.values().any(|active| {
            let hub = active.scheme.ledger();
            hub.asset().code != "XRP" && gas_book_ledger(hub) == Some(ledger)
        });
        if pays_gas {
            LEAST_ESCROW_GAS_DROPS.saturating_mul(2)
        } else {
            0
        }
    }

    /// What the owner book can still move into the hub that books `ledger`
    /// for the owner's payments, in the ledger's units: what the book can
    /// spend, and a deposit on its way as the prices count it, held on the
    /// book or gone from it and not yet booked in the hub
    /// ([`moves_on_their_way`](Self::moves_on_their_way)), while the node
    /// moves funds by itself and the hub can take them; nothing otherwise,
    /// as for a frozen, stalled or shut-down hub, nor for a ledger that is
    /// no hub's (spec/decisions/one-balance-per-asset.md).
    pub(super) fn hub_refill(&self, ledger: LedgerId) -> u128 {
        let Some(scheme) = self
            .book_on(ledger)
            .filter(|_| owner_book_ledger(ledger).is_some())
        else {
            return 0;
        };
        if !self.funding.contains_key(&scheme) || self.refill_held(scheme).is_some() {
            return 0;
        }
        let Some(book) = self.owner_book(scheme) else {
            return 0;
        };
        let spendable = self
            .book_spendable(book)
            .unwrap_or(0)
            .saturating_sub(self.gas_kept(book.1));
        let on_its_way: u128 = self
            .moves_on_their_way()
            .into_iter()
            .filter(|(leaves, _)| *leaves == book.1)
            .map(|(_, moving)| moving.held.saturating_add(moving.gone))
            .fold(0, u128::saturating_add);
        (u128::from(spendable) * u128::from(UNITS_PER_DROP)).saturating_add(on_its_way)
    }

    /// Why the owner book does not count toward the owner's payments over
    /// the hub that books `ledger` while it holds something the node could
    /// move in, for the owner to read, with what the owner can do; `None`
    /// while it counts, or there is nothing to count
    /// (spec/decisions/one-balance-per-asset.md).
    pub(super) fn refill_withheld(&self, ledger: LedgerId) -> Option<&'static str> {
        let scheme = self
            .book_on(ledger)
            .filter(|_| owner_book_ledger(ledger).is_some())?;
        let book = self.owner_book(scheme)?;
        self.book_spendable(book).filter(|funds| *funds > 0)?;
        self.refill_held(scheme)
    }

    /// Why the hub of `scheme` takes nothing from the owner book for the
    /// owner's payments, if it does not: the owner's choice, or the hub's
    /// state.
    fn refill_held(&self, scheme: Name) -> Option<&'static str> {
        let funding = self.funding.get(&scheme)?;
        if !funding.automatic {
            return Some(
                "your node's own moves into the hub are off: move funds into it on the Hubs \
                 page, or let your node move funds by itself",
            );
        }
        if funding.given_up.is_some() {
            return Some(
                "your node's own moves wait for you after a move you gave up: move funds into \
                 the hub on the Hubs page, or let your node move funds by itself again",
            );
        }
        match self.hub_account(scheme) {
            None => return Some("your node's account in the hub is not available now"),
            Some(account) if account.frozen().is_some() => {
                return Some("the hub is frozen: nothing moves into it until its issuer lets go");
            }
            Some(account) if !account.escrow_checked() => {
                return Some(
                    "the hub's escrow is not checked yet: nothing moves into it until its sponsor \
                     sets it up",
                );
            }
            Some(_) => {}
        }
        if !self.takes_deposits(scheme) {
            return Some(
                "the hub takes no deposits now: it stalled, shut down or made no progress in \
                 the last few minutes",
            );
        }
        None
    }

    /// Whether the hub of `scheme` takes a deposit, the node's own, the
    /// owner's, or one for the owner's payments: one that has not shut
    /// down, stalled or ended, whose escrow a quorum checked, and that made
    /// progress lately ([`DEPOSITS_NEED_PROGRESS_MS`]). A deposit into a hub
    /// that stopped is never credited, and its payout set, of the last final
    /// block, never pays it back. A hub the account only started to hear, as
    /// after a restart, has not made progress yet: one that stopped, which
    /// a restart judges again only after its stall, takes nothing
    /// meanwhile.
    fn takes_deposits(&self, scheme: Name) -> bool {
        self.schemes
            .get(&scheme)
            .is_some_and(|active| active.scheme.can_receive())
            && self.hub_account(scheme).is_some_and(|account| {
                account.escrow_checked() && account.progressing(DEPOSITS_NEED_PROGRESS_MS)
            })
    }

    /// What became of the payment of the move of the hub of `scheme` on
    /// its way, as the scheme of the side it leaves says; unknown while
    /// that scheme does not run.
    fn paying(&self, scheme: Name) -> OwnerPaymentState {
        let Some(moving) = self.funding.get(&scheme).and_then(|funding| funding.moving) else {
            return OwnerPaymentState::Unknown;
        };
        let leaves = match moving.direction {
            Direction::Deposit => match self.owner_book(scheme) {
                Some((book, _)) => book,
                None => return OwnerPaymentState::Unknown,
            },
            Direction::Withdraw => scheme,
        };
        self.schemes
            .get(&leaves)
            .filter(|active| active.failed.is_none())
            .map_or(OwnerPaymentState::Unknown, |active| {
                active.scheme.owner_payment(moving.payment)
            })
    }

    /// Follows the move on its way of each hub, and makes the next
    /// automatic one when it is due, at each of its funding checks.
    pub(super) fn fund_hub(&mut self) {
        self.follow_hubs();
        let hubs: Vec<Name> = self.funding.keys().copied().collect();
        for scheme in hubs {
            self.fund_one_hub(scheme);
        }
    }

    /// [`fund_hub`](Self::fund_hub) for the hub of `scheme`.
    fn fund_one_hub(&mut self, scheme: Name) {
        let now = self.now_ms;
        if !self
            .funding
            .get_mut(&scheme)
            .is_some_and(|funding| funding.check_due(now))
        {
            return;
        }
        let Some(standing) = self.standing(scheme) else {
            return;
        };
        let Some(funding) = self.funding.get_mut(&scheme) else {
            return;
        };
        let before = funding.moving;
        if funding.follow(now, &standing) {
            self.keep_funding(scheme);
        }
        let returned = self.hub_returned(scheme);
        if self
            .funding
            .get_mut(&scheme)
            .is_some_and(|funding| funding.landing_over(now, returned))
        {
            self.prices.due = true;
        }
        self.tap_followed(scheme, before, &standing);
        let due = self
            .funding
            .get(&scheme)
            .and_then(|funding| funding.due(now, &standing));
        // A withdrawal on its way, or due, arrives on the owner book's
        // account: it reads every ledger meanwhile, so it books the
        // withdrawal as soon as the XRP Ledger applies it.
        let withdrawing = |direction| direction == Direction::Withdraw;
        let moving = self.funding.get(&scheme).and_then(|f| f.moving);
        if moving.is_some_and(|m| withdrawing(m.direction))
            || due.is_some_and(|planned| withdrawing(planned.direction))
        {
            self.settling_on(self.owner_book(scheme));
        }
        let Some(planned) = due else {
            // A check of a token hub's gas the owner started goes on.
            if self.funding.get(&scheme).is_some_and(Funding::gas_checking) {
                // Nothing to tell anyone: the XRP book not running holds
                // it back until it runs.
                let _ = self.check_gas(scheme);
            }
            return;
        };
        if planned.direction == Direction::Withdraw
            && self.token_hub(scheme)
            && !matches!(self.check_gas(scheme), Ok(true))
        {
            return;
        }
        // A deposit pays out of the owner book's account, which signs only
        // from a fresh view of its ledger: one that has none yet reads its
        // ledger anew, and the deposit waits for the next check, which is
        // no failure.
        if planned.direction == Direction::Deposit && !self.settling_on(self.owner_book(scheme)) {
            return;
        }
        // One the side it leaves cannot take now backs off only the moves
        // that way: the deposit the floor calls for goes all the same.
        if self.make_move(scheme, planned, &standing).is_err()
            && let Some(funding) = self.funding.get_mut(&scheme)
        {
            funding.failed(now, planned.direction);
        }
    }

    /// Whether the hub of `scheme` holds a token, whose escrow pays the XRP
    /// Ledger's fees from XRP anyone may send it.
    fn token_hub(&self, scheme: Name) -> bool {
        self.hub_account(scheme)
            .is_some_and(|account| account.terms().asset != dassie_hub::rules::Asset::Xrp)
    }

    /// The XRPL account of the XRP owner book on the network of the hub of
    /// `scheme`, while it runs: where the escrow's gas is read and paid
    /// from.
    fn xrp_book_account(&self, scheme: Name) -> Option<&XrplAccount> {
        let (book, _) = self.gas_book(scheme)?;
        let active = self.schemes.get(&book).filter(|a| a.failed.is_none())?;
        let asset = self.assets.get(&active.asset?)?;
        let any: &dyn core::any::Any = asset.asset.as_ref();
        any.downcast_ref::<XrplAccount>()
    }

    /// What the check of the gas of the token hub of `scheme` is decided
    /// from: the escrow's XRP as the XRP owner book's account proved it.
    fn gas_seen(&self, scheme: Name) -> Option<GasSeen> {
        let escrow = dassie_xrpl::AccountId(self.hub_account(scheme)?.terms().escrow);
        let account = self.xrp_book_account(scheme)?;
        let topping_up = match self.funding.get(&scheme)?.gas {
            Gas::ToppingUp { payment, .. } => self.book_payment(self.gas_book(scheme), payment),
            _ => OwnerPaymentState::Unknown,
        };
        let book_held = self
            .gas_book(scheme)
            .is_some_and(|(book, _)| self.owner_payment_held(book));
        Some(GasSeen {
            anchor: account
                .anchor()
                .filter(|_| account.is_synced())
                .map(|anchor| anchor.index),
            proven: account
                .proven_balance(&escrow)
                .map(|proven| (proven.drops, proven.ledger_index)),
            topping_up,
            book_held,
        })
    }

    /// Takes the next step of the check of the gas of the token hub of
    /// `scheme` before a withdrawal (spec/decisions/token-hubs.md): reads
    /// the escrow's XRP through the XRP owner book's account, and if it is
    /// short pays the escrow the shortfall from the book, a payment of XRP
    /// that credits no one in the hub. Returns whether the escrow has
    /// its gas now. The escrow requires a destination tag on what it is
    /// paid, so the top-up names the node's account in the hub, which XRP
    /// credits nothing. A short read while the XRP book has another
    /// payment on its way, which may be a top-up from before a restart the
    /// read does not show yet, waits for the book to be free, and the
    /// escrow is read again then. A top-up the XRP book still cannot take
    /// now is decided again from a read proven at a later ledger, with no
    /// backoff; one refused otherwise backs the check off.
    ///
    /// # Errors
    ///
    /// The XRP owner book does not run in step with its ledger: the check
    /// waits for it.
    fn check_gas(&mut self, scheme: Name) -> Result<bool, EngineError> {
        let now = self.now_ms;
        let Some(escrow) = self
            .hub_account(scheme)
            .map(|account| dassie_xrpl::AccountId(account.terms().escrow))
        else {
            return Ok(false);
        };
        let seen = self
            .gas_seen(scheme)
            .filter(|seen| seen.anchor.is_some())
            .ok_or_else(|| {
                EngineError::Precondition(
                    "a token hub's escrow pays its fees in XRP, which the node reads and tops \
                     up through its owner book of XRP on the hub's network (xrpl-testnet-xrp \
                     or xrpl-xrp): that book is not running synced"
                        .into(),
                )
            })?;
        let Some(funding) = self.funding.get_mut(&scheme) else {
            return Ok(false);
        };
        Ok(match funding.gas_step(now, &seen) {
            GasNext::Ready => true,
            GasNext::Wait => false,
            GasNext::Read => {
                self.read_balance_of(scheme, escrow);
                false
            }
            GasNext::TopUp { drops, at } => {
                // The escrow takes no payment without a tag: the account's
                // own number names who paid it, and XRP credits no one in
                // a token hub.
                let tag = self
                    .hub_account(scheme)
                    .and_then(HubAccount::number)
                    .map(|number| number.0);
                let book = self.gas_book(scheme);
                let paid = self.pay_from_xrp_book(book, &escrow.to_address(), tag, drops);
                let refused = matches!(paid, Err(EngineError::Exhausted(_)));
                if let Some(funding) = self.funding.get_mut(&scheme) {
                    match paid {
                        Ok(payment) => funding.topping_up(payment, at),
                        // Not now: decided again from a later read.
                        Err(EngineError::Exhausted(_)) => funding.top_up_refused(at),
                        Err(_) => funding.gas_failed(now),
                    }
                }
                if refused {
                    self.read_balance_of(scheme, escrow);
                }
                false
            }
        })
    }

    /// Tells the account of the owner book `book` that a settlement through
    /// it is near, for [`NEAR_MS`], and sends what it asks of its ledger:
    /// whether it can sign now
    /// (spec/designs/xrpl-validation.md#6-the-account-on-proofs). Not
    /// while the book does not run.
    fn settling_on(&mut self, book: Option<(Name, LedgerId)>) -> bool {
        let Some(asset) = book
            .and_then(|(book, _)| self.schemes.get(&book))
            .filter(|active| active.failed.is_none())
            .and_then(|active| active.asset)
        else {
            return false;
        };
        let until = self.now_ms.saturating_add(NEAR_MS);
        let Some(active) = self.assets.get_mut(&asset) else {
            return false;
        };
        let ready = active.asset.settling(until);
        self.carry_out(asset);
        ready
    }

    /// Whether the account of the owner book `book` could sign a payment
    /// now, as far as its view of its ledger goes, once told a payment out
    /// of it is near ([`settling_on`](Self::settling_on)): not only while
    /// it runs synced and reads its ledger anew, which takes a round. A book
    /// that does not run, or whose account is not synced, is no wait: the
    /// payment then answers why it cannot be made.
    fn book_ready(&mut self, book: Option<(Name, LedgerId)>) -> bool {
        let synced = book
            .and_then(|(book, _)| self.schemes.get(&book))
            .filter(|active| active.failed.is_none())
            .and_then(|active| active.asset)
            .and_then(|asset| self.assets.get(&asset))
            .is_some_and(|asset| asset.asset.status() == LedgerStatus::Synced);
        !synced || self.settling_on(book)
    }

    /// Whether the XRP book that founds a hub's escrow
    /// ([`pay_from_xrpl`](Self::pay_from_xrpl)) could pay now, or reads its
    /// ledger anew first: the engine waits for it, a bounded while, so that
    /// a payment out of an idle book is no refusal
    /// (spec/designs/xrpl-validation.md#6-the-account-on-proofs).
    pub fn founding_book_ready(&mut self) -> bool {
        let book = self.founding_book();
        self.book_ready(book)
    }

    /// Whether the owner book of the hub of `scheme` could pay an owner's
    /// deposit into it now ([`hub_deposit_to`](Self::hub_deposit_to)), or
    /// reads its ledger anew first, as
    /// [`founding_book_ready`](Self::founding_book_ready). A hub the owner
    /// cannot name is no wait: the deposit answers why.
    pub fn hub_deposit_ready(&mut self, scheme: &str) -> bool {
        let Ok(scheme) = self.chosen_hub(scheme) else {
            return true;
        };
        let book = self.owner_book(scheme);
        self.book_ready(book)
    }

    /// Has the account of the XRP owner book on the network of the hub of
    /// `scheme` read the XRP of `account`, proven, and sends what it asks
    /// of its ledger.
    fn read_balance_of(&mut self, scheme: Name, account: dassie_xrpl::AccountId) {
        let Some((book, _)) = self.gas_book(scheme) else {
            return;
        };
        let Some(asset) = self.schemes.get(&book).and_then(|active| active.asset) else {
            return;
        };
        let Some(active) = self.assets.get_mut(&asset) else {
            return;
        };
        let any: &mut dyn core::any::Any = active.asset.as_mut();
        if let Some(xrpl) = any.downcast_mut::<XrplAccount>() {
            xrpl.read_balance(account);
            self.carry_out(asset);
        }
    }

    /// When the next funding check is, the soonest of the hubs whose
    /// scheme runs.
    pub(super) fn funding_deadline(&self) -> Option<u64> {
        self.funding
            .iter()
            .filter(|(scheme, _)| self.hub_account(**scheme).is_some())
            .map(|(_, funding)| funding.at_ms)
            .min()
    }

    /// Makes `planned` for the hub of `scheme`: pays out of the side it
    /// leaves, and keeps it, with its payment's ID, in the batch that keeps
    /// the payment.
    fn make_move(
        &mut self,
        scheme: Name,
        planned: Planned,
        standing: &Standing,
    ) -> Result<(), SchemeError> {
        // The hub's funding is there before anything is paid, so that no
        // error can follow a payment gone out without its move recorded.
        if !self.funding.contains_key(&scheme) {
            return Err(SchemeError::Unavailable);
        }
        let (pays, payment) = self.payment_for(scheme, planned, standing)?;
        // The most its fees may cost: the XRP Ledger's fee out of the XRP
        // book (a token's fee is the XRP book's gas), or the hub's
        // operation fee and ledger fee.
        let fee_drops = match planned.direction {
            Direction::Deposit => {
                let (_, ledger) = self.owner_book(scheme).ok_or(SchemeError::Unavailable)?;
                book_fee(ledger)
            }
            Direction::Withdraw => standing.withdrawal_fees,
        };
        let fee = fee_drops.saturating_mul(UNITS_PER_DROP);
        self.check_owner_payment(pays, payment.amount, fee)?;
        let id = self.pay_owner(pays, &payment)?;
        self.hold_owner_payment(pays, id, payment.amount, fee);
        let now = self.now_ms;
        // A withdrawal's landing counts a return from here, before the hub
        // can have executed it; moves start only while the account is in
        // step, so the counter is known.
        let returned = self.hub_returned(scheme);
        let funding = self.funding.get_mut(&scheme);
        assert!(funding.is_some(), "the hub's funding outlives its payment");
        if let Some(funding) = funding {
            funding.start(now, planned, id, returned);
        }
        self.keep_funding(scheme);
        if let Some(moving) = self.funding.get(&scheme).and_then(|funding| funding.moving) {
            self.tap_move(scheme, hub_events::MoveStage::Started, &moving);
        }
        Ok(())
    }

    /// The payment that makes `planned` for the hub of `scheme`, and the
    /// scheme that pays it.
    fn payment_for(
        &self,
        scheme: Name,
        planned: Planned,
        standing: &Standing,
    ) -> Result<(Name, OwnerPayment), SchemeError> {
        let account = self.hub_account(scheme).ok_or(SchemeError::Unavailable)?;
        let amount = planned.drops.saturating_mul(UNITS_PER_DROP);
        Ok(match planned.direction {
            Direction::Deposit => {
                let escrow = dassie_xrpl::AccountId(account.terms().escrow);
                let (tag, memo) = match (standing.held, account.number()) {
                    (Some(_), Some(number)) => (number.0, None),
                    _ => (
                        0,
                        Some(OwnerMemo {
                            memo_type: dassie_hub::escrow::OPEN_MEMO_TYPE.to_vec(),
                            data: account.key().as_bytes().to_vec(),
                        }),
                    ),
                };
                let payment = OwnerPayment {
                    destination: escrow.to_address(),
                    tag: Some(tag),
                    memo,
                    amount,
                };
                let (book, _) = self.owner_book(scheme).ok_or(SchemeError::Unavailable)?;
                (book, payment)
            }
            Direction::Withdraw => {
                let network =
                    super::schemes::hub_network(account.terms()).ok_or(SchemeError::Unavailable)?;
                let own = super::schemes::own_xrpl_account(&self.key, network);
                let payment = OwnerPayment {
                    destination: own.to_address(),
                    tag: None,
                    memo: None,
                    amount,
                };
                (scheme, payment)
            }
        })
    }

    /// Has `scheme` pay `payment` out of the owner's funds, and carries out
    /// what its asset asks. Returns the payment's ID.
    fn pay_owner(&mut self, scheme: Name, payment: &OwnerPayment) -> Result<Name, SchemeError> {
        let asset = self
            .schemes
            .get(&scheme)
            .and_then(|active| active.asset)
            .ok_or(SchemeError::Unavailable)?;
        self.tell_owner_funds(asset);
        let (active, on) = self
            .scheme_and_asset(scheme)
            .ok_or(SchemeError::Unavailable)?;
        let paid = active.scheme.pay_owner(on, payment);
        self.carry_out(asset);
        paid
    }
}

/// Funding the escrow of a hub the node founds
/// (spec/areas/hubs.md#founding-a-hub).
impl Core {
    /// Pays `drops` from the owner's funds on the node's XRPL account of
    /// its realm's network to `destination`, with no tag, through the owner
    /// book of XRP there (`xrpl-testnet-xrp`, or `xrpl-xrp` in the live
    /// realm), whether the node peers on it or not: the payment that
    /// creates the escrow of a hub the node founds. Held against the
    /// owner's funds while it is on its way, as any owner's payment. Its ID,
    /// to follow it by.
    ///
    /// # Errors
    ///
    /// The XRP scheme does not run synced, the owner's funds there do not
    /// cover it with its fee, or the scheme has an owner's payment on its
    /// way already.
    pub fn pay_from_xrpl(&mut self, destination: &str, drops: u64) -> Result<Name, EngineError> {
        let book = self.founding_book();
        self.pay_from_xrp_book(book, destination, None, drops)
    }

    /// [`pay_from_xrpl`](Self::pay_from_xrpl) through the XRP owner book
    /// `book`, the testnet's or mainnet's, with destination tag `tag`.
    fn pay_from_xrp_book(
        &mut self,
        book: Option<(Name, LedgerId)>,
        destination: &str,
        tag: Option<u32>,
        drops: u64,
    ) -> Result<Name, EngineError> {
        let not_running =
            || EngineError::Precondition("the XRP Ledger scheme is not running synced".into());
        let book = book.ok_or_else(not_running)?;
        assert_eq!(
            book.1.asset().code,
            "XRP",
            "only an XRP book pays an escrow's XRP"
        );
        let spendable = self.book_spendable(book).ok_or_else(not_running)?;
        let (book, _) = book;
        if drops == 0 || drops > spendable {
            return Err(EngineError::Refused(
                "more than the owner's funds on the XRP Ledger, with its fee".into(),
            ));
        }
        let amount = drops.saturating_mul(UNITS_PER_DROP);
        let payment = OwnerPayment {
            destination: destination.into(),
            tag,
            memo: None,
            amount,
        };
        let fee = XRPL_FEE_DROPS.saturating_mul(UNITS_PER_DROP);
        let refused = |error: SchemeError| {
            EngineError::Exhausted(format!("the XRP scheme cannot pay now: {error:?}"))
        };
        self.check_owner_payment(book, amount, fee)
            .map_err(refused)?;
        let id = self.pay_owner(book, &payment).map_err(refused)?;
        self.hold_owner_payment(book, id, amount, fee);
        Ok(id)
    }

    /// The rules of the hub an owner's call names by `scheme`, the scheme
    /// over it, as [`chosen_hub`](Self::chosen_hub) finds it.
    ///
    /// # Errors
    ///
    /// As [`chosen_hub`](Self::chosen_hub).
    pub fn hub_rules_of(&self, scheme: &str) -> Result<dassie_hub::Rules, EngineError> {
        let scheme = self.chosen_hub(scheme)?;
        self.hub_account(scheme)
            .map(|account| account.rules().clone())
            .ok_or_else(|| EngineError::Internal("the hub scheme vanished".into()))
    }

    /// The rules of each hub the node is a member of, while its scheme
    /// runs, in the order of the schemes.
    #[must_use]
    pub fn hub_rules(&self) -> Vec<dassie_hub::Rules> {
        self.hub_schemes()
            .into_iter()
            .filter_map(|scheme| Some(self.hub_account(scheme)?.rules().clone()))
            .collect()
    }

    /// What became of the owner's payment `id` out of the XRPL account of
    /// the node's realm, as the owner book of XRP there says; unknown while
    /// it does not run.
    #[must_use]
    pub fn xrpl_owner_payment(&self, id: Name) -> OwnerPaymentState {
        self.book_payment(self.founding_book(), id)
    }

    /// What became of the owner's payment `id` out of the owner book
    /// `book`, as it says; unknown while it does not run.
    fn book_payment(&self, book: Option<(Name, LedgerId)>, id: Name) -> OwnerPaymentState {
        book.and_then(|(book, _)| self.schemes.get(&book))
            .filter(|active| active.failed.is_none())
            .map_or(OwnerPaymentState::Unknown, |active| {
                active.scheme.owner_payment(id)
            })
    }
}

/// The owner's moves and view. Each call names the hub by the scheme over
/// it.
impl Core {
    /// The node's account in each of its hubs and its funding, in the
    /// order of the schemes over them, for those whose scheme runs.
    #[must_use]
    pub fn hub_statuses(&self) -> Vec<HubStatus> {
        self.hub_schemes()
            .into_iter()
            .filter_map(|scheme| self.hub_status_of(scheme))
            .collect()
    }

    /// [`hub_statuses`](Self::hub_statuses) as the owner reads them: each
    /// also settling while a request of ours to settle over its hub is on
    /// its way or due at the next check ([`HubStatus::settling`]), which
    /// only a step can tell.
    pub fn owner_hub_statuses(&mut self) -> Vec<HubStatus> {
        let mut statuses = self.hub_statuses();
        for status in &mut statuses {
            status.settling = status.settling || self.requests_pending(status.scheme);
        }
        statuses
    }

    /// The node's account in its first hub and its funding, while the
    /// scheme over it runs: the hub of a node in one.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn hub_status(&self) -> Option<HubStatus> {
        self.hub_statuses().into_iter().next()
    }

    /// Where the check of the gas of the hub of
    /// [`hub_status`](Self::hub_status) stands, for a simulation to tell a
    /// check that rests on a read from before the escrow's XRP fell from
    /// one after it.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn hub_gas(&self) -> Option<Gas> {
        let scheme = self.hub_status()?.scheme;
        self.funding.get(&scheme).map(|funding| funding.gas)
    }

    /// The node's account in the hub of `scheme` and its funding, while
    /// the scheme runs.
    fn hub_status_of(&self, scheme: Name) -> Option<HubStatus> {
        let account = self.hub_account(scheme)?;
        let peers = self.hub_peerings(scheme);
        let target = self.hub_target(scheme)?;
        let (floor, ceiling) = policy::hub_limits(target);
        let number = account.number();
        let view = account.view().map(|(_, view)| *view);
        let units = dassie_hub::member::units;
        let hold = |other: dassie_hub::operation::AccountNumber, amount: u64| HubHold {
            peer: peers
                .iter()
                .find(|(_, account)| *account == other.0)
                .map(|(node, _)| *node),
            account: other.0,
            amount: units(amount),
            allotment: None,
        };
        let allotments = dassie_peer::wire::SchemeId::parse(scheme.as_str())
            .and_then(|method| self.hub_allotments(method));
        let (mut paying, mut taking) = (Vec::new(), Vec::new());
        for (_, mirror) in account.holds() {
            if Some(mirror.payer) == number {
                let mut ours = hold(mirror.payee, mirror.amount);
                ours.allotment = ours.peer.and_then(|node| allotments.as_ref()?.of(&node));
                paying.push(ours);
            } else {
                taking.push(hold(mirror.payer, mirror.amount));
            }
        }
        let now = self.now_ms;
        // A scheme that started in this step has its moves read at the
        // step's end: until then they are the defaults.
        let starting;
        let funding = match self.funding.get(&scheme) {
            Some(funding) => funding,
            None => {
                starting = Funding::new(now, self.settle.interval_ms);
                &starting
            }
        };
        Some(HubStatus {
            hub_id: *account.hub().0.as_bytes(),
            scheme,
            account: number.map(|n| n.0),
            status: account.status(),
            balance: units(view.map_or(0, |v| v.balance)),
            reserve: units(view.map_or(0, |v| v.reserve)),
            deposited: units(view.map_or(0, |v| v.deposited)),
            withdrawn: units(view.map_or(0, |v| v.withdrawn)),
            returned: units(view.map_or(0, |v| v.returned)),
            paying,
            taking,
            target,
            target_by_owner: funding.target.is_some(),
            floor,
            ceiling,
            automatic: funding.automatic,
            paused_until_ms: (funding.paused_until_ms > now).then_some(funding.paused_until_ms),
            moving: funding.moving,
            late: funding.late(now),
            given_up: funding.given_up,
            validators: account.answering(),
            frozen_since_ms: account.frozen(),
            escrow_held: account.escrow_held(),
            escrow_unchecked: !account.escrow_checked(),
            stopped: self
                .schemes
                .get(&scheme)
                .is_some_and(|active| !active.scheme.can_receive()),
            ended: account.paid_out(),
            settling: self.hub_settling(scheme, funding, account),
            liquidity: self.hub_liquidity(scheme),
        })
    }

    /// The pool of the hub of `scheme` against its peerings, as the last
    /// check judged it (spec/decisions/slots-by-liquidity.md).
    fn hub_liquidity(&self, scheme: Name) -> Option<HubLiquidity> {
        self.shortfall(scheme)
            .map(|(shortfall, ends_from_ms)| HubLiquidity {
                pool: shortfall.pool,
                peerings: shortfall.peerings,
                covered: shortfall.covered,
                short_since_ms: shortfall.since_ms,
                ends_from_ms,
                refusing_downlinks: shortfall.refusing_downlinks,
                refusing_core: shortfall.refusing_core,
            })
    }

    /// Whether settling over the hub of `scheme` is under way: a move
    /// between the hub and its owner book on its way, or due now; a check
    /// or top-up of a token hub's escrow gas under way; an operation of the
    /// account waiting or on its way to the hub; a packet over the hub not
    /// settled yet by its promises; a settlement of ours on the hub
    /// prepared and not final; or a peer's request to settle on it we could
    /// not fund in full, which waits for funds
    /// (spec/decisions/settle-when-funds-arrive.md). Once none is, nothing
    /// the node does by itself changes its books of the hub or its owner
    /// book until a packet, a peer or the owner acts.
    fn hub_settling(&self, scheme: Name, funding: &Funding, account: &HubAccount) -> bool {
        let now = self.now_ms;
        let moving = funding.moving.is_some()
            || funding.gas_checking()
            || self
                .standing(scheme)
                .is_some_and(|standing| funding.due(now, &standing).is_some());
        let packets = self
            .schemes
            .get(&scheme)
            .is_some_and(|active| active.scheme.packets_unsettled());
        let ours = self.settle.settling.keys().any(|(on, _)| *on == scheme);
        let asked = self
            .settle
            .unanswered
            .keys()
            .any(|(_, method)| method.as_str() == scheme.as_str());
        moving || account.operating() || packets || ours || asked
    }

    /// The owner deposits `amount` (internal units, whole units of the hub's
    /// asset) from the owner book into the node's first hub:
    /// [`hub_deposit_to`](Self::hub_deposit_to) for a node in one hub.
    ///
    /// # Errors
    ///
    /// As [`hub_deposit_to`](Self::hub_deposit_to).
    #[cfg(any(test, feature = "testing"))]
    pub fn hub_deposit(&mut self, amount: u64) -> Result<HubStatus, EngineError> {
        let scheme = self.first_hub_scheme();
        self.hub_deposit_to(&scheme, amount)
    }

    /// The owner deposits `amount` (internal units, whole units of the hub
    /// asset's smallest, drops of XRP or millionths of a token) from the
    /// owner book of the hub's asset into the hub over `scheme`, opening the
    /// account if the hub has none for us. Pauses that hub's automatic
    /// moves.
    ///
    /// # Errors
    ///
    /// No such hub, the hub unavailable, no owner book synced, a move on
    /// its way, too little to open the account, more than the owner's
    /// funds there, or the account not read up to its agreed state, or
    /// failed.
    pub fn hub_deposit_to(&mut self, scheme: &str, amount: u64) -> Result<HubStatus, EngineError> {
        let scheme = self.chosen_hub(scheme)?;
        let standing = self.owner_standing(scheme)?;
        if !standing.credits_deposits {
            return Err(EngineError::Precondition(
                "the hub made no progress in the last few minutes, as far as the node heard: \
                 a deposit might never be credited; try again once it does"
                    .into(),
            ));
        }
        let drops = amount / UNITS_PER_DROP;
        let spendable = standing.xrpl.ok_or_else(|| {
            EngineError::Precondition(
                "the owner book of the hub's asset is not running synced".into(),
            )
        })?;
        if drops == 0 {
            return Err(EngineError::Invalid(format!(
                "the amount is less than {}, the least the hub counts",
                in_asset(scheme, 1)
            )));
        }
        if drops > spendable {
            return Err(EngineError::Refused(
                "more than the owner's funds in the owner book of the hub's asset, with its fee"
                    .into(),
            ));
        }
        let deposited = match standing.held {
            Some(held) => held.deposited,
            None if standing.unfunded && drops >= standing.least_opening() => 0,
            None if standing.unfunded => {
                return Err(EngineError::Invalid(format!(
                    "opening the account takes at least {}",
                    in_asset(scheme, standing.least_opening())
                )));
            }
            None => {
                return Err(self.no_agreed_view(
                    scheme,
                    "the hub's validators have not said yet whether the account exists",
                ));
            }
        };
        self.owner_move(scheme, Planned::deposit(drops, deposited, true), &standing)
    }

    /// The owner withdraws `amount` (internal units, whole units of the hub
    /// asset's smallest) from the node's first hub:
    /// [`hub_withdraw_from`](Self::hub_withdraw_from) for a node in one hub.
    ///
    /// # Errors
    ///
    /// As [`hub_withdraw_from`](Self::hub_withdraw_from).
    #[cfg(any(test, feature = "testing"))]
    pub fn hub_withdraw(&mut self, amount: u64) -> Result<HubStatus, EngineError> {
        let scheme = self.first_hub_scheme();
        self.hub_withdraw_from(&scheme, amount)
    }

    /// The owner withdraws `amount` (internal units, whole units of the hub
    /// asset's smallest) from the hub over `scheme` to the owner book of its
    /// asset on the XRPL account. Pauses
    /// that hub's automatic moves. From a token hub, only once the escrow
    /// has its gas: the call that finds it unchecked, or short, starts the
    /// check or the top-up, and is refused until it is done.
    ///
    /// # Errors
    ///
    /// No such hub, the hub unavailable, no account in it, or one not read
    /// up to its agreed state, or failed, a move on its way, less than the
    /// hub pays out, more than the account can spend with the fees, or a
    /// token hub's gas not yet checked.
    pub fn hub_withdraw_from(
        &mut self,
        scheme: &str,
        amount: u64,
    ) -> Result<HubStatus, EngineError> {
        let scheme = self.chosen_hub(scheme)?;
        let standing = self.owner_standing(scheme)?;
        let held = standing
            .held
            .ok_or_else(|| self.no_agreed_view(scheme, "the node has no account in the hub yet"))?;
        let drops = amount / UNITS_PER_DROP;
        if drops < standing.least_payout {
            return Err(EngineError::Invalid(format!(
                "the hub pays out at least {}",
                in_asset(scheme, standing.least_payout)
            )));
        }
        if drops.saturating_add(standing.withdrawal_fees) > standing.spendable.min(held.balance) {
            return Err(EngineError::Refused(
                "more than the hub account can spend, with the fees, once its settlements on \
                 their way are paid"
                    .into(),
            ));
        }
        if drops.saturating_add(standing.withdrawal_fees) > standing.hub_owner {
            return Err(EngineError::Refused(
                "more than the owner's funds in the hub: the rest is owed to peers".into(),
            ));
        }
        if self.token_hub(scheme) && !self.check_gas(scheme)? {
            let now = self.now_ms;
            let backing_off = self
                .funding
                .get(&scheme)
                .and_then(|funding| funding.gas_backing_off(now));
            return Err(EngineError::Exhausted(match backing_off {
                Some(until) => format!(
                    "the hub's escrow pays its fees in XRP, and the node's top-up of it \
                     failed: it checks again in {} s",
                    until.saturating_sub(now).div_ceil(1_000)
                ),
                None => "the hub's escrow pays its fees in XRP: the node checks it holds \
                         enough, and tops it up first if not; try again shortly"
                    .into(),
            }));
        }
        let planned = Planned::withdraw(drops, standing.ledger_fee, held.withdrawn, true);
        self.owner_move(scheme, planned, &standing)
    }

    /// Turns the automatic moves of the hub over `scheme` on or off; the
    /// database keeps it. Its status.
    ///
    /// # Errors
    ///
    /// No such hub.
    pub fn set_hub_automatic(
        &mut self,
        scheme: &str,
        automatic: bool,
    ) -> Result<HubStatus, EngineError> {
        let scheme = self.chosen_hub(scheme)?;
        self.follow_hubs();
        let funding = self
            .funding
            .get_mut(&scheme)
            .ok_or_else(|| EngineError::Internal("a hub without its funding".into()))?;
        funding.automatic = automatic;
        let acted = automatic && funding.given_up.is_some();
        if acted {
            funding.owner_acted();
        }
        self.batch.hub_automatic.insert(scheme, automatic);
        if acted {
            self.keep_funding(scheme);
        }
        self.hub_status_of(scheme)
            .ok_or_else(|| EngineError::Internal("the hub scheme vanished".into()))
    }

    /// Sets the target the node keeps the hub over `scheme` near, in
    /// internal units, or with `None` goes back to the default; the
    /// database keeps it. Its floor and ceiling follow, a tenth either
    /// side (spec/decisions/generous-hub-target.md). Its status.
    ///
    /// # Errors
    ///
    /// No such hub, or a target out of bounds ([`check_target`]).
    pub fn set_hub_target(
        &mut self,
        scheme: &str,
        target: Option<u64>,
    ) -> Result<HubStatus, EngineError> {
        let scheme = self.chosen_hub(scheme)?;
        if let Some(target) = target {
            let reserve = self
                .hub_account(scheme)
                .map_or(0, |account| account.terms().fees.account_reserve);
            let (max_packet, _) = self
                .limits_of(scheme)
                .ok_or_else(|| EngineError::Internal("the hub scheme vanished".into()))?;
            check_target(scheme, target, max_packet, reserve)?;
        }
        self.follow_hubs();
        let funding = self
            .funding
            .get_mut(&scheme)
            .ok_or_else(|| EngineError::Internal("a hub without its funding".into()))?;
        funding.target = target;
        self.batch.hub_target.insert(scheme, target);
        self.hub_status_of(scheme)
            .ok_or_else(|| EngineError::Internal("the hub scheme vanished".into()))
    }

    /// The owner gives up the move on its way of the hub over `scheme`, once
    /// it is late: the node forgets it and books nothing. Each side books
    /// its half when it sees it, so if the hub credits a given-up deposit
    /// later, or the XRPL account sees a given-up withdrawal arrive, it is
    /// booked then, once. That hub's own moves wait until the owner turns
    /// them on again or moves funds, so the node never pays again by itself
    /// what may yet arrive.
    ///
    /// # Errors
    ///
    /// No such hub, or no move is on its way, or it is not late.
    pub fn hub_give_up(&mut self, scheme: &str) -> Result<HubStatus, EngineError> {
        let scheme = self.chosen_hub(scheme)?;
        self.owner_standing_any(scheme)?;
        let now = self.now_ms;
        let given_up = self
            .funding
            .get_mut(&scheme)
            .and_then(|funding| funding.give_up(now));
        let Some(given_up) = given_up else {
            return Err(EngineError::Precondition(
                "only a move that is late can be given up".into(),
            ));
        };
        self.tap_move(scheme, hub_events::MoveStage::GivenUp, &given_up);
        self.keep_funding(scheme);
        self.hub_status_of(scheme)
            .ok_or_else(|| EngineError::Internal("the hub scheme vanished".into()))
    }

    /// What an owner's move over the hub of `scheme` is decided from: the
    /// move on its way followed first, so one that is done no longer
    /// stands in the way.
    fn owner_standing_any(&mut self, scheme: Name) -> Result<Standing, EngineError> {
        self.follow_hubs();
        let standing = self.standing(scheme).ok_or_else(|| {
            EngineError::Precondition("the settlement hub scheme is not running".into())
        })?;
        let now = self.now_ms;
        let funding = self
            .funding
            .get_mut(&scheme)
            .ok_or_else(|| EngineError::Internal("a hub without its funding".into()))?;
        let before = funding.moving;
        if funding.follow(now, &standing) {
            self.keep_funding(scheme);
        }
        self.tap_followed(scheme, before, &standing);
        Ok(standing)
    }

    /// [`owner_standing_any`](Self::owner_standing_any), with no move on
    /// its way, one at a time, and the hub available: nothing moves into
    /// or out of a hub its scheme is not in step with, or a frozen token
    /// hub.
    fn owner_standing(&mut self, scheme: Name) -> Result<Standing, EngineError> {
        let standing = self.owner_standing_any(scheme)?;
        if self.hub_move_on_its_way(scheme) {
            return Err(EngineError::Exhausted(
                "a move between the hub and the XRP Ledger is on its way".into(),
            ));
        }
        if standing.unavailable {
            return Err(EngineError::Precondition(
                "the hub is unavailable: frozen, stalled, shutting down or ended, or its scheme \
                 is not in step with it"
                    .into(),
            ));
        }
        Ok(standing)
    }

    fn owner_move(
        &mut self,
        scheme: Name,
        planned: Planned,
        standing: &Standing,
    ) -> Result<HubStatus, EngineError> {
        self.make_move(scheme, planned, standing)
            .map_err(|error| match error {
                SchemeError::Unavailable => EngineError::Exhausted(
                    "the ledger cannot take the payment now; try again shortly".into(),
                ),
                other => EngineError::Invalid(other.to_string()),
            })?;
        self.hub_status_of(scheme)
            .ok_or_else(|| EngineError::Internal("the hub scheme vanished".into()))
    }
}

/// The least target the owner may set for a hub whose account reserve is
/// `reserve` drops, in internal units, as whole drops: ten largest packets
/// (`policy::least_hub_target`), and so much that its floor leaves a
/// largest packet above the reserve, which counts toward what the node
/// keeps. A target the reserve alone fills would have the node withdraw
/// all the account can spend, and never deposit.
fn least_target(max_packet: u64, reserve: u64) -> u64 {
    let above = reserve
        .saturating_mul(UNITS_PER_DROP)
        .saturating_add(max_packet);
    // A floor is the target less a tenth of it, rounded down: at least
    // nine tenths of it.
    let least = policy::least_hub_target(max_packet).max(above.saturating_mul(10).div_ceil(9));
    least
        .div_ceil(UNITS_PER_DROP)
        .saturating_mul(UNITS_PER_DROP)
}

/// Whether the owner may set `target`, in internal units, for the hub of
/// `scheme`, whose account reserve is `reserve` drops: from
/// [`least_target`] to `policy::MOST_HUB_TARGET`.
///
/// # Errors
///
/// [`EngineError::Invalid`], saying the bound, for one out of them.
fn check_target(
    scheme: Name,
    target: u64,
    max_packet: u64,
    reserve: u64,
) -> Result<(), EngineError> {
    let least = least_target(max_packet, reserve);
    if target < least {
        return Err(EngineError::Invalid(format!(
            "the target is at least {}: ten of the largest packets, so that a move of a \
             tenth of it is worth its fee, and enough that its floor, a tenth below it, leaves \
             a largest packet to spend above the {} the hub keeps as the account's reserve",
            in_asset(scheme, least / UNITS_PER_DROP),
            in_asset(scheme, reserve)
        )));
    }
    if target > policy::MOST_HUB_TARGET {
        return Err(EngineError::Invalid(format!(
            "the target is at most {}",
            in_asset(scheme, policy::MOST_HUB_TARGET / UNITS_PER_DROP)
        )));
    }
    assert!(
        policy::hub_limits(target).0
            >= reserve
                .saturating_mul(UNITS_PER_DROP)
                .saturating_add(max_packet),
        "a target's floor leaves a largest packet above the reserve"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn standing(balance: u64) -> Standing {
        Standing {
            held: Some(Held {
                balance,
                kept: balance,
                ours: 0,
                deposited: 7,
                withdrawn: 3,
            }),
            spendable: balance,
            floor: 400_000,
            ceiling: 10_000_000,
            least_payout: 1_000_000,
            least_deposit: 100_000,
            xrpl: Some(100_000_000),
            hub_owner: 100_000_000,
            credits_deposits: true,
            ..Standing::default()
        }
    }

    // spec/areas/hubs.md#in-the-node: what the database keeps of a hub's
    // moves restores them as they were.
    #[test]
    fn a_hubs_moves_restore_as_kept() {
        let mut funding = Funding::new(0, 4_000);
        funding.automatic = false;
        let planned = Planned::deposit(5_000, 7, true);
        funding.start(10, planned, Name::new("pay-1").unwrap(), None);
        funding.given_up = Some((Direction::Withdraw, 9));
        let kept = row(&funding);
        let back = restored(20, 4_000, (false, Some(7_000)), &kept).unwrap();
        assert!(!back.automatic);
        assert_eq!(back.target, Some(7_000));
        assert_eq!(back.paused_until_ms, funding.paused_until_ms);
        assert_eq!(back.moving, funding.moving);
        assert_eq!(back.given_up, funding.given_up);
        assert_eq!(row(&back), kept);
    }

    // spec/decisions/generous-hub-target.md: an owner's target is at least
    // ten largest packets, and so much that its floor leaves a largest
    // packet above the account's reserve, which counts toward it; at most
    // the bound that keeps every sum within an account's counters. Each
    // refusal names the bound in the hub's asset.
    #[test]
    fn an_owners_target_stays_within_its_bounds() {
        let p = 100_000_000;
        let xrp = Name::new("hub-xrpl-testnet-xrp").unwrap();
        let reserve = 2_000_000;
        assert_eq!(least_target(p, 0), policy::least_hub_target(p));
        let least = least_target(p, reserve);
        assert_eq!(least, 2_333_334_000, "whole drops");
        assert!(policy::hub_limits(least).0 >= reserve * UNITS_PER_DROP + p);
        assert!(policy::hub_limits(least - UNITS_PER_DROP).0 < reserve * UNITS_PER_DROP + p);
        assert_eq!(check_target(xrp, least, p, reserve), Ok(()));
        let low = check_target(xrp, least - 1, p, reserve);
        assert!(
            matches!(&low, Err(EngineError::Invalid(message))
                if message.starts_with("the target is at least 2.333334 XRP")
                    && message.contains("above the 2 XRP the hub keeps")),
            "{low:?}"
        );
        let least = policy::least_hub_target(p);
        assert_eq!(check_target(xrp, least, p, 0), Ok(()));
        assert!(check_target(xrp, least - 1, p, 0).is_err());
        let most = policy::MOST_HUB_TARGET;
        assert_eq!(check_target(xrp, most, p, reserve), Ok(()));
        let high = check_target(xrp, most + 1, p, reserve);
        assert!(
            matches!(&high, Err(EngineError::Invalid(message))
                if message.starts_with("the target is at most 1152921504.606846 XRP")),
            "{high:?}"
        );
        let dsusd = Name::new("hub-xrpl-testnet-dsusd").unwrap();
        assert!(
            matches!(check_target(dsusd, 1, p, reserve), Err(EngineError::Invalid(message))
                if message.contains("2.333334 DSUSD"))
        );
    }

    // spec/areas/hubs.md#in-the-node: a funding keeps its move on its way,
    // its failure's backoff and the owner's pause in itself, so the core's
    // funding of one hub holds back no other's. Only one scheme over a hub
    // exists so far: that the core routes each hub's calls to its own
    // funding is in its tests of the one hub.
    #[test]
    fn a_hubs_funding_holds_back_no_other() {
        let xrp = Name::new("hub-xrpl-testnet-xrp").unwrap();
        let dsusd = Name::new("hub-xrpl-testnet-dsusd").unwrap();
        let mut fundings: BTreeMap<Name, Funding> = [xrp, dsusd]
            .into_iter()
            .map(|scheme| (scheme, Funding::new(0, 4_000)))
            .collect();
        let low = standing(100_000);
        let planned = fundings[&xrp].due(1, &low).unwrap();
        fundings
            .get_mut(&xrp)
            .unwrap()
            .start(1, planned, Name::new("pay-1").unwrap(), None);
        assert_eq!(fundings[&xrp].due(2, &low), None, "one on its way");
        assert!(fundings[&dsusd].due(2, &low).is_some(), "the other's own");
        fundings
            .get_mut(&dsusd)
            .unwrap()
            .failed(2, Direction::Deposit);
        assert_eq!(fundings[&dsusd].due(3, &low), None, "backing off");
        assert!(fundings[&xrp].moving.is_some());
        let owner = Planned::withdraw(1_000_000, 100, 3, true);
        fundings
            .get_mut(&dsusd)
            .unwrap()
            .start(4, owner, Name::new("out-1").unwrap(), None);
        assert!(fundings[&dsusd].paused_until_ms > 4);
        assert_eq!(fundings[&xrp].paused_until_ms, 0, "a pause is per hub");
    }
}
