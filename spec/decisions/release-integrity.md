# Release integrity

**Areas:** [Release](../areas/release.md)

## Facts

The original's bundles are unsigned, the updater trusts whatever the mirror serves, and releases are uploaded by hand.

## Decision

- **Releases are signed with minisign,** over their sums, with the version in the signed comment so the sums of one release cannot pass for another's. The public key is built into the binary and the install script.
- **The secret key is stored in GCP Secret Manager and usable only by the manual `dassie-release` Vorstand Deploy effect,** triggered by a repository owner from Vorstand Code on a commit on `main` whose CI gates passed; the publisher verifies what it signed with the committed public key (`dassie-release verify`) before it uploads.
- **The mirror's `meta/latest` is not signed, so it never decides direction:** the updater and the installer move on their own only to a later release.
- **Only explicit releases are published,** each signed by the manual `dassie-release` deploy effect when requested. There is no channel but `latest`.
- **Nothing is unpacked before it is verified.**
- **Updates roll back.** The switch is one rename, and a version that does not come up is replaced by the one before. Since a version refuses a database newer than it knows, the daemon copies the database just before it migrates, and a rollback restores the copy; without it, a version that migrated and then failed would leave the node down.
- **The installer needs no extra tool:** it verifies with minisign where there is one, and else with OpenSSL.
- **CI builds a release once, with Nix, and signs what it built** ([build-system](build-system.md)). The archives are deterministic, so the same binaries give the same sums.

## Accepted

- **The signature vouches for one build.** A builder or cache that was tampered with would have its output signed, and nothing shows whether the binaries reproduce on another builder. A second, independent build compared before signing would catch both. It waits ([roadmap](../roadmap.md#rebuilding-releases)): GitHub's runners are very slow, and the project is early and wants to move fast.

## Rejected

- *Sigstore:* its verification needs the network or a bundled trust root, and is heavier to embed.
- *A canary channel built from every change to `main`:* its builds would need signing automatically on every merge rather than only on explicit manual release requests. Pre-releases, if wanted, are `vX.Y.Z-rc.N` releases published manually through `dassie-release` ([roadmap](../roadmap.md#smaller-open-points)).
