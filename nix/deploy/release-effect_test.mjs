// Tests `stageAndSignRelease` in `nix/deploy/release-effect.mjs` end-to-end
// on the `release` toolchain (`tar`, `gzip`, `minisign`, `node`) with >2.5 MiB
// incompressible binaries, `testdata/release`'s test key, `scripts/release.ts`,
// and `dassie-release verify`.

import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { stageAndSignRelease } from "./release-effect.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));

test("stageAndSignRelease packages >2 MiB binaries, signs, and verifies with dassie-release", () => {
  const verifier = process.env.DASSIE_RELEASE_VERIFIER
    || join(root, "target", "e2e", "dassie-release");
  assert.ok(existsSync(verifier), `missing verifier: ${verifier}`);

  const workDir = mkdtempSync(join(tmpdir(), "dassie-release-effect-test-"));
  try {
    // 2.5 MiB incompressible payload exercises streaming gzip past Node's 1 MiB default maxBuffer.
    const x64Bin = join(workDir, "dassie-x64");
    const arm64Bin = join(workDir, "dassie-arm64");
    writeFileSync(x64Bin, randomBytes(2_500_000), { mode: 0o755 });
    writeFileSync(arm64Bin, randomBytes(2_500_000), { mode: 0o755 });

    const flakeDir = join(workDir, "flake");
    mkdirSync(flakeDir, { recursive: true });
    for (const f of ["flake.nix", "package.nix", "module.nix"]) {
      writeFileSync(
        join(flakeDir, f),
        readFileSync(join(root, "nix", "flake", f)),
      );
    }
    writeFileSync(
      join(flakeDir, "flake.lock"),
      '{"nodes":{},"root":"root","version":7}\n',
    );

    const { signedTree, files } = stageAndSignRelease({
      workDir,
      version: "0.4.6",
      x64Bin,
      arm64Bin,
      systemdDir: join(root, "resources", "systemd"),
      flakeDir,
      installTemplate: join(root, "resources", "installer", "install.sh"),
      publicKeyPath: join(root, "testdata", "release", "test.pub"),
      secretKeyPath: join(root, "testdata", "release", "test.key"),
      password: "",
      verifierBin: verifier,
      releaseScript: join(root, "scripts", "release.ts"),
    });

    assert.deepEqual(files, [
      "dassie-0.4.6-linux-arm64.tar.gz",
      "dassie-0.4.6-linux-x64.tar.gz",
      "flake.tar.gz",
    ]);
    // meta/latest must have no trailing newline.
    assert.equal(
      readFileSync(join(signedTree, "meta", "latest"), "utf8"),
      "0.4.6",
    );
    assert.ok(existsSync(join(signedTree, "0.4.6", "SHA256SUMS.minisig")));
  } finally {
    rmSync(workDir, { recursive: true, force: true });
  }
});
