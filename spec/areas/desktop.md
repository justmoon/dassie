# Desktop app

`dassie-desktop` is a node for a computer its owner uses every day: it runs the owner's node in its own process, as a [periphery node](network.md#periphery-nodes), and shows the wallet in a window. No public IP, hostname or certificate authority is involved: the node dials out to its uplinks and keeps its [relay](node.md#a-chosen-relay), which reaches it at its default name. It is built for Linux, as a Nix package ([desktop-app](../decisions/desktop-app.md)).

**Paths:** `crates/dassie-desktop/`, `nix/desktop.nix`, `nix/desktop-libs.nix`
**Read with:** [Node](node.md), [HTTP](http.md), [Wallet](wallet.md), [designs/periphery](../designs/periphery.md)

It is not the paired owner app of the [periphery design](../designs/periphery.md#6-owner-apps), which reaches a node on another machine: the node pairs apps ([RPC](rpc.md#paired-devices)), but the apps are [not built](../roadmap.md#periphery).

## The node

The app runs the daemon as `dassie daemon` does (`daemon::run`), on an async runtime and a thread of its own, so the node never shares the window's event loop or its runtime. It reads the same environment, with the same defaults: the data directory, the IPC socket, the bootstrap nodes and the default relay are a server node's, so `dassie status` reports on the desktop node too. The app sets no dev switch.

The node is the same code as the server's, and stops the same way: quitting the app waits for its packets in flight and then for the daemon to [shut down](node.md#shutdown) ([Lifecycle](#lifecycle)). A node that stops on its own, or does not start, is shown in the window with why, and closing that window quits the app.

## Sockets

- **HTTPS listens on loopback only,** so only this machine reaches the wallet, `/api` and `/rpc`. Its port is chosen once, kept in the app's data directory and taken again at the next start, so that the wallet's origin, and what the window stores for it, stay the same. A port another program took is replaced by a new one.
- **There is no HTTP listener.** HTTP serves ACME's http-01 challenges and redirects browsers to HTTPS ([HTTP](http.md#listeners)); no CA reaches a listener on loopback, and the window loads the wallet over HTTPS. So the node binds none, and the app keeps one port, not two.
- **QUIC listens on every address, on a port the system picks** ([Runtimes](node.md#runtimes)): a periphery node dials its relay and its uplinks, and is never dialled.
- **There is no socket for snapshot requests.** A periphery node has no snapshot to answer with ([Rate feed](rate-feed.md#the-node-side)), so it binds none, and the default port stays free for a node that answers on this machine.
- **It is never core.** Its QUIC endpoint is apart from its HTTPS listener's port, so it stays a [periphery node](network.md#periphery-nodes) even with a hostname set in the wallet. Being core would need listeners reachable from the internet and port 80 for ACME, and the desktop app keeps HTTPS on loopback with no HTTP listener.

## The window

The wallet is served by the node, at `https://localhost:<port>`, and the window loads it from there, so the node's [same-origin rule](http.md#same-origin-rule), its `__Host-` session cookie and its CSP hold as in a browser, and the passphrase is entered only into a page the node itself serves ([Wallet](wallet.md#key-derivation)).

- **The certificate the window trusts there is exactly the node's.** The node's certificate is self-signed ([Certificates](http.md#certificates)); the window trusts the one the node in this process serves, for `localhost` alone, before its first load. Should the node have made a new one since, the window trusts what it is shown only if it is byte for byte the certificate the node serves now, on the node's own origin. No other certificate error is ever passed over.
- **The page gets no native API.** No Tauri capability names the node's origin or the app's own page, so nothing the wallet runs can call into the app.
- **The window loads only the node's origin and the app's own page,** which says that the node starts, or why it could not. That page draws in Kopje ([visual-identity](../decisions/visual-identity.md)), light or at dusk as the system has it, with copies of the mark's and the fonts' files, which a test holds identical to theirs (`packages/ui/kopje_test.ts`): it has no build step to take them from where they live. A link to a public `https` page opens in the owner's browser; anything else, other local origins and private addresses among them, loads nowhere, so a page in the window cannot reach another service on the machine or its network.

## Lifecycle

A periphery node is reachable only while it runs, so the app keeps running when its window closes, with a tray icon that shows how the node stands (set up, its relay connected, connecting or unreachable), opens the wallet again and quits.

- **Starting at login:** an XDG autostart entry starts the app with `--hidden`, in the tray without a window. It is on by default where `PATH` finds the binary by its name, as it does for an installed app; an entry naming a path that an upgrade or a garbage collection removes, as a one-off `nix run` gives, would only go stale. The owner's choice is kept in the app's data directory, whether made in the tray or in the desktop's own settings, which remove the entry or turn it off in place, so an entry the owner removed or turned off stays so, and one turned on again there counts as on. While it is wanted, the entry is written again at every start, so that it names the binary as it is now.
- **Closing the window** destroys it, which frees its web process; the node and the tray stay. Once the node has stopped, closing the window, which then says why, quits the app.
- **Quitting drains first** ([drain-on-shutdown](../decisions/drain-on-shutdown.md)): the node takes no new packet and waits for the ones in flight, then stops, and the app exits. There is no confirmation: in most quits nothing is in flight and the app exits at once. Only a wait that lasts more than a second opens a small window, the app's own page (`ui/quitting.html`), with the packets left and a countdown to the drain's bound, a warning of what quitting at once costs, and **Cancel** and **Quit now** side by side. The page gets no Tauri API: its buttons are links the window takes and never loads.
  - **Quit from the tray** drains in a way the owner can take back (`Node::request_drain`): **Cancel**, closing the window or Escape ends the drain, and the node takes packets again and runs on in the tray. Quitting again while the window is open brings it forward.
  - **Quit now** stops the node at once, and the answers to the packets still in flight are lost, as in a crash.
- **SIGTERM and SIGINT,** which a session sends when it ends, quit the app the same way, but as a shutdown no one can cancel: the window, if it opens, has no **Cancel**. A second one stops the node at once, as **Quit now** does, and a third ends the process. They are handled for as long as the app runs, not only while its node does.

## Private files

The window's web engine keeps the wallet's session cookie, its cache and its storage in the app's data directory, and a session cookie lets whoever reads it use the wallet without the passphrase, from any local account, since the wallet's port is on loopback. So what the app writes is its user's alone: it runs with a umask of 0077, as the server's systemd unit runs the node, and keeps its data directories at 0700, tightening one that is looser, as the node keeps its own ([Database](node.md#database), [secrets-at-rest](../decisions/secrets-at-rest.md)).

## One node

A second launch shows the first one's window and starts nothing. Beneath that, [one daemon per data directory](node.md#database) holds whatever starts a node, so a `dassie daemon` on the same data directory, or a second app, refuses to start rather than book beside the first.

## The package

`nix/desktop.nix` builds the app in Cargo's release profile, as owners build it with `nix run .#desktop`, and wraps it with its GIO modules, schemas, desktop file and icons. The icons, the window's and the tray's too, are Kopje's app icon, the Silhouette on Daylight, rendered from `crates/dassie-desktop/icons/icon.svg`, which takes the mark from its file. `nix flake check`'s `desktop` check wraps the app the flake builds crate by crate ([crate-by-crate-builds](../decisions/crate-by-crate-builds.md)), with the wallet built in, and so checks that it links and is wrapped (`vbuild` CI checks `crate-dassie-desktop-{clippy-tests,test}` rather than the wrapped Nix package): Tauri's crates compile with debug assertions off, as the package does, since Tauri compiles other code with them, and without release's optimizations, which are not what it checks. The release workflow builds the package itself, so that each tag's app is known to build as owners get it, in a build on the Vorstand Nix cloud that it pins: the project's cache there keeps that app, with all it needs, until the build is unpinned, so owners fetch a release's app rather than compile it. The flake names the cache and its key in `nixConfig`, which signs the project's builds alone; the cache's signature vouches for what the Nix cloud built, as the release key does for the mirror's tree ([release-integrity](../decisions/release-integrity.md)). Only the app is pinned, and nothing but a tag's: the main branch's app is built where it is run.

## Decisions

- [desktop-app](../decisions/desktop-app.md): the node in the app's process, the wallet from the node's own origin, and a Nix package first.
