// Builds Vorstand Deploy effect programs (`bin/apply` or `bin/plan`) for
// `dassie-release` and `dassie-website` natively in vbuild CAS.

import { chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import process from "node:process";

function argValue(flag) {
  const idx = process.argv.indexOf(flag);
  if (idx === -1 || idx + 1 >= process.argv.length) return null;
  return process.argv[idx + 1];
}

const target = argValue("--target");
const mode = argValue("--mode");
const outDir = argValue("--out");
const tcDir = argValue("--toolchain");
const srcDir = argValue("--src") || "/work/src";

if (target !== "dassie-release" && target !== "dassie-website") {
  throw new Error(`--target must be dassie-release or dassie-website, got ${target}`);
}
if (mode !== "apply" && mode !== "plan") {
  throw new Error(`--mode must be apply or plan, got ${mode}`);
}
if (!outDir || !tcDir) {
  throw new Error("--out and --toolchain are required");
}

const binDir = join(outDir, "bin");
const shareDir = join(outDir, "share", "deploy");
mkdirSync(binDir, { recursive: true });
mkdirSync(shareDir, { recursive: true });

let scriptName;
if (target === "dassie-release") {
  scriptName = "release-effect.mjs";
  copyFileSync(join(srcDir, "nix", "deploy", "release-effect.mjs"), join(shareDir, scriptName));
  if (mode === "apply") {
    const builtDir = argValue("--release-binaries");
    if (!builtDir || !existsSync(builtDir)) {
      throw new Error("--release-binaries is required for dassie-release apply");
    }
    mkdirSync(join(shareDir, "built"), { recursive: true });
    for (const bin of ["dassie-x64", "dassie-arm64", "dassie-release"]) {
      const dst = join(shareDir, "built", bin);
      copyFileSync(join(builtDir, bin), dst);
      chmodSync(dst, 0o755);
    }
    cpSync(join(srcDir, "resources", "systemd"), join(shareDir, "systemd"), { recursive: true });
    copyFileSync(join(srcDir, "resources", "minisign.pub"), join(shareDir, "minisign.pub"));
    copyFileSync(join(srcDir, "resources", "installer", "install.sh"), join(shareDir, "install.sh"));
    copyFileSync(join(srcDir, "scripts", "release.ts"), join(shareDir, "release.ts"));

    mkdirSync(join(shareDir, "flake"), { recursive: true });
    for (const f of ["flake.nix", "package.nix", "module.nix"]) {
      copyFileSync(join(srcDir, "nix", "flake", f), join(shareDir, "flake", f));
    }
    const rootLock = JSON.parse(readFileSync(join(srcDir, "flake.lock"), "utf8"));
    const narrowedLock = {
      nodes: {
        nixpkgs: {
          locked: rootLock.nodes.nixpkgs.locked,
          original: rootLock.nodes.nixpkgs.original,
        },
        root: { inputs: { nixpkgs: "nixpkgs" } },
      },
      root: "root",
      version: 7,
    };
    writeFileSync(join(shareDir, "flake", "flake.lock"), `${JSON.stringify(narrowedLock, null, 2)}\n`);
  }
} else {
  scriptName = "website-effect.mjs";
  copyFileSync(join(srcDir, "nix", "deploy", "website-effect.mjs"), join(shareDir, scriptName));
  if (mode === "apply") {
    const distDir = argValue("--website-dist");
    if (!distDir || !existsSync(distDir)) {
      throw new Error("--website-dist is required for dassie-website apply");
    }
    cpSync(distDir, join(shareDir, "dist"), { recursive: true });
    // check.sh resolves `../../apps/website/{headers.json,src/docs.ts}` relative to its own directory.
    mkdirSync(join(shareDir, "scripts", "website"), { recursive: true });
    mkdirSync(join(shareDir, "apps", "website", "src"), { recursive: true });
    copyFileSync(join(srcDir, "scripts", "website", "check.sh"), join(shareDir, "scripts", "website", "check.sh"));
    chmodSync(join(shareDir, "scripts", "website", "check.sh"), 0o755);
    copyFileSync(join(srcDir, "apps", "website", "headers.json"), join(shareDir, "apps", "website", "headers.json"));
    copyFileSync(join(srcDir, "apps", "website", "src", "docs.ts"), join(shareDir, "apps", "website", "src", "docs.ts"));
    // Wrapper check.sh at shareDir/check.sh forwarding to shareDir/scripts/website/check.sh
    writeFileSync(
      join(shareDir, "check.sh"),
      `#!/bin/sh\nexec "$(dirname "$0")/scripts/website/check.sh" "$@"\n`,
      { mode: 0o755 },
    );
  }
}

const caBundle = join(tcDir, "share", "vbuild", "ca-bundle.crt");
const entryPath = join(binDir, mode);
const wrapper = `#!/bin/sh
set -eu
HERE="$(cd "$(dirname "$0")/.." && pwd -P)"
export PATH="${join(tcDir, "bin")}\${PATH:+:\$PATH}"
export SSL_CERT_FILE="${caBundle}"
export NODE_EXTRA_CA_CERTS="${caBundle}"
export CURL_CA_BUNDLE="${caBundle}"
exec "${join(tcDir, "bin", "node")}" "$HERE/share/deploy/${scriptName}" ${mode} "$HERE/share/deploy" "$@"
`;
writeFileSync(entryPath, wrapper, { mode: 0o755 });
// Ensure parent directories are traversable
chmodSync(dirname(entryPath), 0o755);
