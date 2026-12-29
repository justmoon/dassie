# Build system

**Areas:** [Engineering](../engineering.md), [Release](../areas/release.md)

## Decision

Follow Vorstand: `vbuild` CAS (`BUILD.toml`, `nix/toolchains/`, `nix/vbuild/`, `nix/deploy/`) for CI and Vorstand Deploy effects (`dassie-website`, `dassie-release`) on Vorstand Code (`NXV CI`), a Nix flake (`flake.nix`) for local release builds, desktop packaging and dev shells, and plain `cargo` and `node --run` locally. The release binaries are cross-compiled from one Linux builder with musl, and the wallet is built in the sandbox from the lockfile's hashes.

**Why `vbuild` for CI:** Running Dassie's CI natively in `vbuild` CAS on Vorstand Code avoids per-commit Nix flake evaluation, evaluates only the changed action graph from `Cargo.toml` and `BUILD.toml`, shares per-crate `rustc` compilation across commits and pull requests via CAS, and isolates each action in a hermetic Kata microVM with integrity-verified CAS mounts for `Cargo.lock` and `pnpm-lock.yaml` (downloading strictly from allowlisted hosts and checking every SHA-512/SHA-256 digest before mounting read-only).

**Accepted trade-offs vs. the Nix flake checks:** `vbuild-core` runs per-crate `cargo clippy --tests` and `cargo test` natively rather than `crate2nix` + `cargo-nextest` (so per-crate tests run in-process without nextest's `--no-tests=fail` or 2-minute per-test timeout, `cargo clippy --tests` does not lint examples by default, and `cargo-nix-current`, `nixos-units`, `installer`, and `desktop` are flake-only checks run by `nix flake check` rather than `BUILD.toml`). Nothing enforces `pnpm-workspace.yaml`'s `minimumReleaseAge` against the registries before a merge in the offline `vbuild` sandbox.

The TypeScript checks build in the sandbox too, offline: the packages from the lockfile's hashes, dprint's plugins from the checksums `dprint.json` pins, and the binaries the tests run built once as an internal CAS producer (`e2e-binaries`).

## Rejected

- *GitHub Actions with `cargo-zigbuild` or `cross`:* no reproducible builds by default.
- *The TypeScript checks on a CI runner, beside the flake:* the Rust they test is built a second time, nothing is kept by input, so every change runs them all, and on a machine the end-to-end tests' fixed ports are shared with whatever else runs.
