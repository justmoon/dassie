# Decisions

Each file records one choice between real alternatives: the facts that forced it, what was decided, what was accepted, and what was rejected and why. The rules themselves live in the [area docs](../README.md#areas) and the code; a decision says why they are what they are. Read one before changing the rule it explains.

| Decision | Title | Areas |
|---|---|---|
| [account-budgets](account-budgets.md) | Core peers and downlinks each have a share of the peers' accounts, counted by the kind they were opened as | settlement, network, ledger |
| [batched-validator-messages](batched-validator-messages.md) | Hub validators send each other their messages in batches, once their hub's version says so | peer-protocol, hubs |
| [blocks-when-wanted](blocks-when-wanted.md) | A hub makes a block only when one is wanted, and at least every ten seconds | hubs |
| [bootstrap-network](bootstrap-network.md) | Bootstrap network for v1 | network |
| [build-system](build-system.md) | Build system | engineering, release |
| [close-rather-than-lower](close-rather-than-lower.md) | A receiver never lowers a maximum it told: it closes a connection that no longer fits | stream, payments |
| [closing-channels](closing-channels.md) | A settlement channel left idle closes to disk, whatever the balance | settlement, network, xrpl |
| [connector-timing](connector-timing.md) | Connector timing and packet limits | connector, ilp |
| [core-and-periphery](core-and-periphery.md) | Core and periphery (design, partly built) | designs/periphery |
| [crash-drift](crash-drift.md) | The simulation rules out a link that crashes drifted past what it survives | testing, settlement |
| [crate-by-crate-builds](crate-by-crate-builds.md) | CI builds the Rust workspace crate by crate | engineering, testing |
| [database-continuity](database-continuity.md) | Database continuity | node |
| [default-relay](default-relay.md) | A node without a hostname keeps the default front door as its relay | node, http, payments, wallet |
| [desktop-app](desktop-app.md) | The desktop app runs the node in its process and shows the wallet from the node's origin | desktop, node, http, overview |
| [device-pairing](device-pairing.md) | Only the owner on the node's machine pairs a device, with a secret kept in memory | rpc, peer-protocol, node, designs/periphery |
| [docs-section](docs-section.md) | The docs are hand-written pages under /docs/, searched with Pagefind, and link the spec on GitHub | website |
| [drain-on-shutdown](drain-on-shutdown.md) | A node that stops waits for its packets in flight, until the latest of them is due | node, connector, desktop |
| [dsusd](dsusd.md) | A testnet dollar of our own, bought only with XRP through a pool we keep at the market | dsusd-keeper, xrpl, settlement |
| [ended-for-room](ended-for-room.md) | A peering ended for room stays apart | network, settlement |
| [ending-a-peering](ending-a-peering.md) | A node that ends a peering collects first, and pays nothing | network, settlement, peer-protocol, connector |
| [epoch-handover](epoch-handover.md) | Each validator set runs an epoch of its own, and a repeat finalizes an epoch's last block | hubs, designs/settlement-hubs |
| [event-log-file](event-log-file.md) | The event log is a file the node writes, opt-in, bounded and never waited for | node, rpc, connector, hubs |
| [exchange-rates](exchange-rates.md) | Exchange rates, fees and spread | connector |
| [external-assets](external-assets.md) | External assets apart from settlement schemes | settlement, xrpl, ledger, wallet |
| [finality-after-any-outage](finality-after-any-outage.md) | A hub finalizes again after any outage, in bounded memory | hubs |
| [free-receivers-half](free-receivers-half.md) | Free receivers take at most half of the downlinks' places, and a downlink is free until its first settlement | network, settlement, designs/periphery |
| [full-or-stopped-short](full-or-stopped-short.md) | A receiver says whether it is full or stopped short | payments, stream |
| [generous-hub-target](generous-hub-target.md) | A node keeps a generous target in its hub, counting what it put in | hubs, settlement, payments |
| [granite-rocks](granite-rocks.md) | Kopje's rocks are granite: gray blocks with hard edges, stacked, bigger than the dassies, and the brand page says why | website |
| [hashed-signatures-in-simulations](hashed-signatures-in-simulations.md) | Simulations sign the hubs' votes, statements and key proofs with a hash, injected where they are signed and checked | testing, hubs, identity |
| [headless-setup](headless-setup.md) | An owner who keeps the passphrase on the node's host sets the node up with `dassie setup`, through the node's own setup route | node, http, identity, overview |
| [hold-allotment](hold-allotment.md) | A node shares what it can hold in a hub among its peers, core peers first and by what they earned it | settlement, hubs, network |
| [hold-returns](hold-returns.md) | What goes back to a hold's payer is booked as the settlement it undoes, under the settlement reference | hubs, settlement, ledger |
| [hub-founding](hub-founding.md) | The sponsor founds a hub over a stream of its own, and a quorum's signatures of the genesis found it | hubs, peer-protocol, designs/settlement-hubs |
| [hub-keys-by-network](hub-keys-by-network.md) | A hub's keys name its network, and a validator validates on its owner's network | hubs, identity, node |
| [hub-move-races](hub-move-races.md) | A withdrawal is sized as the hub scheme pays it, and a failed move backs off only its own way | hubs |
| [hub-named-when-added](hub-named-when-added.md) | A hub scheme names its hub from the moment it is added, until the node leaves a hub that ended | hubs, settlement, designs/settlement-hubs |
| [hub-protocol-version](hub-protocol-version.md) | A hub runs one version of the hub protocol at a time, and its validators move it to a newer one | hubs, overview, designs/settlement-hubs |
| [hub-scheme-names](hub-scheme-names.md) | A hub scheme's ID names its underlying ledger and its asset | hubs, settlement, xrpl |
| [hub-waits-end-at-the-event](hub-waits-end-at-the-event.md) | A validator checks an escrow, and a member looks up a peer's account, when what it waits for happens; the poll stays as the fallback | hubs, peer-protocol |
| [hubs-only](hubs-only.md) | Peers settle only over settlement hubs | designs/settlement-hubs, settlement, network, xrpl, testing |
| [hybrid-key-exchange](hybrid-key-exchange.md) | Every TLS handshake offers the hybrid X25519MLKEM768 first, built on ring's X25519 and RustCrypto's ML-KEM | http, peer-protocol |
| [issued-assets](issued-assets.md) | An issued asset's issuer is the owner's counterparty, and a dollar token pauses off its peg (the guard turned off by open-rate-sources; transfer fees not built) | xrpl, settlement, connector |
| [keeper-follows-the-pool](keeper-follows-the-pool.md) | The DSUSD keeper follows the pool, and reprices after each trade | dsusd-keeper, xrpl |
| [lazy-downlink-accounts](lazy-downlink-accounts.md) | A downlink's accounts open once value first moves with it, in room kept for it while its channel is open | network, settlement, connector, ledger |
| [leaving-a-hub-that-ended](leaving-a-hub-that-ended.md) | A node leaves a hub once a quorum signed its payout set, and writes off what its books held of it | hubs, settlement |
| [ledger-resets](ledger-resets.md) | A ledger below the newest seen is a reset only on the testnet, and only once its UNL validates it (the UNL's part, the network's constant as the gate and a proven absence not built) | xrpl, designs/xrpl-validation |
| [limits-per-ledger](limits-per-ledger.md) | Each ledger has its own largest packet and default credit, fixed in the build | connector, settlement |
| [mainnet-schemes](mainnet-schemes.md) | Mainnet has schemes of its own, and a ledger runs only in its node's realm (a live node without the test network's defaults not built) | xrpl, settlement, ledger, node, identity |
| [market-maker-inventory](market-maker-inventory.md) | The market maker prices by its own inventory, on a flatter curve than the nodes, and rebalances on the pool back to even | rate-feed, market-maker-vm |
| [market-maker-order-book](market-maker-order-book.md) | The market maker prices by the order book and the pool together, and rebalances through a standing offer of its own | rate-feed, xrpl |
| [membership-economics](membership-economics.md) | Network membership economics (fee not built) | network |
| [method-offers](method-offers.md) | A peering's methods are what both nodes offer each other, and crossed requests are both taken | network, peer-protocol, settlement |
| [named-decisions](named-decisions.md) | Decisions are named, not numbered | engineering |
| [names-by-earliest-commitment](names-by-earliest-commitment.md) | A name goes to its earliest sealed commitment, held by a quorum of the bootstrap nodes' lists (design, partly built) | designs/names, network, peer-protocol |
| [nix-flake-on-the-mirror](nix-flake-on-the-mirror.md) | NixOS takes a release from a flake on the mirror | release |
| [no-simulations-in-tests](no-simulations-in-tests.md) | No test runs a simulation: a case one finds becomes a targeted test | testing, engineering |
| [node-and-pnpm](node-and-pnpm.md) | Tooling on Node and pnpm, not Deno | engineering |
| [one-address-per-asset](one-address-per-asset.md) | One wallet address per asset, booking where the asset arrives | payments, hubs, wallet, ledger |
| [one-balance-per-asset](one-balance-per-asset.md) | The owner holds one balance per asset, and the node manages the hub's part of it | hubs, payments, wallet, settlement |
| [open-payments](open-payments.md) | Open Payments, fully, and no SPSP | payments, http |
| [open-rate-sources](open-rate-sources.md) | A node takes its rates only from sources whose terms allow its use: XRP's from mainnet's XRP/RLUSD pool, the fiat currencies' from central banks, with no peg guard until a dollar token has a price of its own | connector, xrpl, dsusd-keeper, wallet |
| [own-books](own-books.md) | Each node keeps its own books | engineering, settlement, testing |
| [own-fulfills](own-fulfills.md) | Each node books its own Fulfills | settlement, connector, peer-protocol |
| [owner-chooses-assets](owner-chooses-assets.md) | The owner chooses assets, the node adds their schemes, and the balance counts everything the owner has | wallet, hubs, settlement, rpc |
| [owner-ledger](owner-ledger.md) | Owner ledger and multi-currency accounts | ledger, connector |
| [owners-share](owners-share.md) | Strangers never take the owner's share of a pool | payments, stream |
| [packets-in-flight](packets-in-flight.md) | Money in flight with a peer stays within a few packets | connector, settlement |
| [paid-within-a-tolerance](paid-within-a-tolerance.md) | A payment is paid in full at its amount, and may land a hair over it | payments, stream |
| [passive-rebalancing](passive-rebalancing.md) | Nodes rebalance passively: inventory pricing, published prices and market makers | connector, rate-feed, settlement |
| [path-failures-retried](path-failures-retried.md) | A sender sends money again after a too-low rate or a node's final error, until failures without progress stop it | stream, payments |
| [payment-passkeys](payment-passkeys.md) | The owner registers payment passkeys at the node’s own hostname | rpc, wallet, node |
| [peer-protocol-v1](peer-protocol-v1.md) | Peer protocol: v0 or v1 | peer-protocol, identity |
| [peer-swaps](peer-swaps.md) | Nodes swap assets with their peers, priced by snapshots of ladders per asset | connector, rate-feed, peer-protocol, network, market-maker-vm |
| [peering-lifecycle](peering-lifecycle.md) | Peering lifecycle and liveness | network |
| [periphery-lists-no-neighbors](periphery-lists-no-neighbors.md) | A periphery node's link state lists no neighbors, so it may keep many uplinks | network, peer-protocol, connector |
| [phrase-format](phrase-format.md) | A phrase says its realm and when it was made, and corrects its own errors | identity, http, node, wallet, overview |
| [places-by-proved-key](places-by-proved-key.md) | A connection holds a place by the key it proved | peer-protocol, network, designs/periphery |
| [post-quantum-node-id](post-quantum-node-id.md) | A node ID commits to an SLH-DSA key beside the Ed25519 key, so that a node can prove it is itself once Ed25519 falls (proving continuity not built) | identity, peer-protocol, hubs, payments, rate-feed, network, overview |
| [promotion-to-core](promotion-to-core.md) | A node becomes core by registering and being promoted (partly built) | network, peer-protocol, designs/periphery |
| [protocol-upgrades](protocol-upgrades.md) | A peer-protocol version is an ALPN name, and a release speaks the one before too | peer-protocol, overview, release |
| [public-domains](public-domains.md) | Payment names live under dassiepay.net, memo types and the mirror under dassie.land | payments, http, xrpl, release, overview |
| [quic-only](quic-only.md) | The peer protocol and the hubs' messages travel over QUIC only | peer-protocol, node, network, designs/periphery, release |
| [quic-over-websocket](quic-over-websocket.md) | Where UDP is blocked, a periphery node carries its QUIC packets over a WebSocket, to its uplinks and to a front door as its relay | peer-protocol, http, network, designs/periphery |
| [random-seed-simulations](random-seed-simulations.md) | Simulations run continuously, from random seeds (partly built) | testing |
| [ready-after-first-step](ready-after-first-step.md) | A node is up once its engine has committed a step | node, release |
| [real-money](real-money.md) | Real money | xrpl, node, designs/settlement-hubs, roadmap |
| [receive-limit-alone](receive-limit-alone.md) | A receive limit alone bounds nothing: it is refused | payments |
| [receive-limit-caps-delivery](receive-limit-caps-delivery.md) | A receive limit caps what payments deliver, not only what they reserve | payments, stream |
| [release-integrity](release-integrity.md) | Release integrity | release |
| [resident-peers](resident-peers.md) | A peer is in memory only while it is needed: a downlink while it is connected, a core peer while its channel is open | ledger, settlement, network, xrpl, designs/periphery |
| [route-back-is-temporary](route-back-is-temporary.md) | A route that leads only back to the packet's source answers T01, not F02 | connector, network |
| [rpc-contract](rpc-contract.md) | UI and CLI RPC contract | rpc, wallet |
| [rust-and-typescript](rust-and-typescript.md) | What runs in Rust and what in TypeScript | overview, engineering |
| [scheme-names](scheme-names.md) | A scheme's ID names its ledger, network and asset, and a wallet address names the asset alone | settlement, xrpl, ledger, payments, identity |
| [secrets-at-rest](secrets-at-rest.md) | Secrets at rest | node, http |
| [settle-at-the-trigger](settle-at-the-trigger.md) | A node asks a peer to settle as soon as its room falls to the trigger | settlement, peer-protocol, hubs |
| [settle-when-funds-arrive](settle-when-funds-arrive.md) | A payer funds a request it could not fund as soon as it can | settlement, hubs |
| [settlement-hubs](settlement-hubs.md) | Settlement hubs (design, partly built) | designs/settlement-hubs |
| [settlement-methods](settlement-methods.md) | A peering settles over every hub both nodes are in, and a packet keeps its ledger where it can | network, settlement, connector, peer-protocol |
| [settlement-offers](settlement-offers.md) | A link state offers the schemes a node takes peers on in one list, each with its scheme's own details | peer-protocol, network, designs/settlement-hubs |
| [shop-confirmation](shop-confirmation.md) | A shop may ask for a payment passkey on its first eligible grant | payments |
| [signed-rejects](signed-rejects.md) | A payee signs a release with every Reject over a hub, and a payer disputes a claim of what it released | hubs, designs/settlement-hubs, peer-protocol, connector |
| [slots-by-liquidity](slots-by-liquidity.md) | A node funds a largest packet per peer in each hub, and takes no more peers than its pool covers once it cannot, ending downlinks first | network, hubs, settlement |
| [stub-in-debug-builds](stub-in-debug-builds.md) | The stub scheme runs only in builds with debug assertions | settlement, node, wallet, testing |
| [swaps-wait-for-room](swaps-wait-for-room.md) | A swap short of the node's own room waits for it to grow; one the peer is short for backs off for at most a hub landing | connector, settlement, hubs |
| [synced-before-peering](synced-before-peering.md) | A node peers on a scheme only once it has seen its ledger | settlement, network, xrpl |
| [thresholds-in-packets](thresholds-in-packets.md) | A link's thresholds are counted in its largest packet | settlement, connector |
| [tigerstyle](tigerstyle.md) | Engineering style: pragmatic TigerStyle and deterministic simulation | engineering, testing |
| [token-hubs](token-hubs.md) | A hub may hold an issued token; its issuer's freeze pauses it, a clawback ends it, and its fees are paid in XRP anyone may send (partly built) | designs/settlement-hubs, xrpl, settlement |
| [unreachable-peers](unreachable-peers.md) | A node takes no Prepare from a peer it cannot reach | connector, peer-protocol, settlement |
| [unusable-limits](unusable-limits.md) | A limit no payment can use is caught before approval | payments, wallet |
| [verified-connections](verified-connections.md) | A connection is adopted once verified, and the one it replaces closes | peer-protocol, node, network |
| [verified-ledgers](verified-ledgers.md) | The node books only what ledgers its own UNL validated prove (design, not built) | designs/xrpl-validation, xrpl, designs/settlement-hubs |
| [visual-identity](visual-identity.md) | Dassie's visual identity is Kopje: solid rocks, nimble dassies, first light | website |
| [website-hosting](website-hosting.md) | dassie.land is a bucket behind the mirror's load balancer | website, release |
| [weighted-next-hops](weighted-next-hops.md) | A packet's next hop is drawn at random among its first hops, weighted by the fees each earned us | connector, network, stream |

## Adding or changing a decision

- A new decision gets a short name of its own, in lowercase words joined by hyphens, as `own-fulfills.md`: what was decided, in a few words. Its title, the file's heading, says it in full. A name is never given to another decision, so `spec/decisions/own-fulfills.md` is a valid citation in code ([named-decisions](named-decisions.md)).
- Add a row to the table above, where its name falls in alphabetical order.
- Use the shape of the files here: areas, facts, decision, accepted, rejected. No dates or history: git has those. Past experience belongs in only as an argument ("the simulation showed …").
- Keep it to the reasons. A number belongs in a decision only when the argument is about it.
- When a decision replaces another, fold what still argues for the current design (usually the rejected option and why) into the new one, and delete the old file.

## Former numbers

Decisions were once numbered, and commits, pull requests and issues still cite them so. This table only translates those numbers; nothing is added to it. A missing number belonged to a decision that was replaced.

| Number | Decision |
|---|---|
| D1 | [rust-and-typescript](rust-and-typescript.md) |
| D2 | [peer-protocol-v1](peer-protocol-v1.md) |
| D3 | [database-continuity](database-continuity.md) |
| D4 | [membership-economics](membership-economics.md) |
| D5 | [rpc-contract](rpc-contract.md) |
| D6 | [owner-ledger](owner-ledger.md) |
| D7 | [exchange-rates](exchange-rates.md) |
| D8 | [real-money](real-money.md) |
| D9 | [open-payments](open-payments.md) |
| D10 | [secrets-at-rest](secrets-at-rest.md) |
| D11 | [release-integrity](release-integrity.md) |
| D12 | [peering-lifecycle](peering-lifecycle.md) |
| D13 | [connector-timing](connector-timing.md) |
| D14 | [build-system](build-system.md) |
| D15 | [bootstrap-network](bootstrap-network.md) |
| D16 | [tigerstyle](tigerstyle.md) |
| D19 | [own-books](own-books.md) |
| D21 | [node-and-pnpm](node-and-pnpm.md) |
| D22 | [settlement-hubs](settlement-hubs.md) |
| D23 | [own-fulfills](own-fulfills.md) |
| D24 | [packets-in-flight](packets-in-flight.md) |
| D25 | [thresholds-in-packets](thresholds-in-packets.md) |
| D26 | [core-and-periphery](core-and-periphery.md) |
| D27 | [random-seed-simulations](random-seed-simulations.md) |
| D28 | [ending-a-peering](ending-a-peering.md) |
| D29 | [unusable-limits](unusable-limits.md) |
| D30 | [ready-after-first-step](ready-after-first-step.md) |
| D31 | [synced-before-peering](synced-before-peering.md) |
| D32 | [ledger-resets](ledger-resets.md) |
| D33 | [ended-for-room](ended-for-room.md) |
| D34 | [owners-share](owners-share.md) |
| D35 | [website-hosting](website-hosting.md) |
| D36 | [promotion-to-core](promotion-to-core.md) |
| D38 | [full-or-stopped-short](full-or-stopped-short.md) |
| D39 | [places-by-proved-key](places-by-proved-key.md) |
| D40 | [default-relay](default-relay.md) |
| D41 | [unreachable-peers](unreachable-peers.md) |
| D42 | [verified-connections](verified-connections.md) |
