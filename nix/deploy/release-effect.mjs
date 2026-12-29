// Vorstand Deploy manual release effect for Dassie (`effects.x86_64-linux.dassie-release`).
//
// In `plan` mode: prints what would be packaged, signed, and published without
// accessing Secret Manager or GCP.
// In `apply` mode:
//   1. Validates `DEPLOY_VERSION` (SemVer `X.Y.Z`) and checks that
//      `dassie-x64 --version` matches `dassie <DEPLOY_VERSION>` before touching
//      Secret Manager.
//   2. Obtains a GCP OAuth2 access token from the GKE Workload Identity
//      metadata server (`dassie-release@dassie-390023.iam.gserviceaccount.com`).
//   3. Reads `dassie-minisign-secret-key` (and optional `dassie-minisign-password`)
//      from Secret Manager in `dassie-390023`.
//   4. Packages deterministic `dassie-<version>-linux-{x64,arm64}.tar.gz`,
//      `flake.tar.gz`, `SHA256SUMS`, `meta/latest`, and `install.sh`, signs
//      `SHA256SUMS` with `minisign`, and verifies the signed tree with
//      `dassie-release verify`.
//   5. Uploads versioned files immutably to `gs://get.dassie.land/<version>/`
//      (verifying byte-for-byte equality on 412 AlreadyExists), updates
//      `meta/latest` (unless superseded by a newer release) and `install.sh`,
//      and validates + patches `/flake/latest.tar.gz` on the `get-dassie-land`
//      Compute URL map using `routeFlake` / `routes` from `scripts/flake-latest.ts`.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  closeSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const PROJECT = "dassie-390023";
const BUCKET = process.env.DASSIE_MIRROR_BUCKET || "get.dassie.land";
const URL_MAP = "get-dassie-land";
const HOST = "get.dassie.land";
const FLAKE_PATH = "/flake/latest.tar.gz";
const SEMVER_RE = /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/;

function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function gzipFile(srcPath, dstPath) {
  const fd = openSync(dstPath, "w");
  try {
    execFileSync("gzip", ["-9", "--no-name", "-c", srcPath], {
      stdio: ["ignore", fd, "inherit"],
    });
  } finally {
    closeSync(fd);
  }
}

async function metadataToken() {
  const res = await fetch(
    "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token",
    { headers: { "Metadata-Flavor": "Google" } },
  );
  if (!res.ok) {
    throw new Error(`metadata server token request failed: ${res.status} ${await res.text()}`);
  }
  const data = await res.json();
  if (!data.access_token) throw new Error("metadata server returned no access_token");
  return data.access_token;
}

async function accessSecret(token, name, required) {
  const url =
    `https://secretmanager.googleapis.com/v1/projects/${PROJECT}/secrets/${name}/versions/latest:access`;
  const res = await fetch(url, { headers: { Authorization: `Bearer ${token}` } });
  if ((res.status === 404 || res.status === 403) && !required) return null;
  if (!res.ok) {
    throw new Error(`Secret Manager ${name}: ${res.status} ${await res.text()}`);
  }
  const data = await res.json();
  const b64 = data?.payload?.data;
  if (!b64) throw new Error(`Secret Manager ${name}: empty payload`);
  return Buffer.from(b64, "base64").toString("utf8");
}

async function gcsDownload(token, objectName) {
  const encoded = encodeURIComponent(objectName);
  const url = `https://storage.googleapis.com/storage/v1/b/${BUCKET}/o/${encoded}?alt=media`;
  const res = await fetch(url, { headers: { Authorization: `Bearer ${token}` } });
  if (res.status === 404) return null;
  if (!res.ok) {
    throw new Error(`GCS download ${objectName}: ${res.status} ${await res.text()}`);
  }
  return Buffer.from(await res.arrayBuffer());
}

async function gcsUpload(token, objectName, bytes, { contentType, cacheControl, immutable }) {
  const qs = new URLSearchParams({ uploadType: "multipart" });
  if (immutable) qs.set("ifGenerationMatch", "0");
  const url = `https://storage.googleapis.com/upload/storage/v1/b/${BUCKET}/o?${qs}`;
  const boundary = `vbuild_${sha256Hex(Buffer.from(objectName)).slice(0, 16)}`;
  const meta = JSON.stringify({
    name: objectName,
    contentType,
    cacheControl,
  });
  const body = Buffer.concat([
    Buffer.from(
      `--${boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n${meta}\r\n` +
        `--${boundary}\r\nContent-Type: ${contentType}\r\n\r\n`,
    ),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  const res = await fetch(url, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": `multipart/related; boundary=${boundary}`,
    },
    body,
  });
  if (immutable && res.status === 412) {
    const existing = await gcsDownload(token, objectName);
    if (!existing || !existing.equals(bytes)) {
      throw new Error(`${objectName} is already published with different bytes`);
    }
    return "unchanged";
  }
  if (!res.ok) {
    throw new Error(`GCS upload ${objectName}: ${res.status} ${await res.text()}`);
  }
  return "uploaded";
}

function buildBundle(workDir, binPath, systemdDir, version, arch) {
  const stage = join(workDir, `bundle-${arch}`);
  mkdirSync(join(stage, "dassie", "bin"), { recursive: true });
  mkdirSync(join(stage, "dassie", "share", "systemd"), { recursive: true });
  copyFileSync(binPath, join(stage, "dassie", "bin", "dassie"));
  chmodSync(join(stage, "dassie", "bin", "dassie"), 0o755);
  for (const name of readdirSync(systemdDir).sort()) {
    const dst = join(stage, "dassie", "share", "systemd", name);
    copyFileSync(join(systemdDir, name), dst);
    chmodSync(dst, 0o644);
  }
  const tarPath = join(workDir, `dassie-${version}-linux-${arch}.tar`);
  const gzPath = `${tarPath}.gz`;
  execFileSync("tar", [
    "--sort=name",
    "--mtime=@0",
    "--owner=0",
    "--group=0",
    "--numeric-owner",
    "--format=gnu",
    "-C",
    stage,
    "-cf",
    tarPath,
    "dassie",
  ]);
  gzipFile(tarPath, gzPath);
  return gzPath;
}

function buildFlakeTarball(workDir, flakeDir, version, bundlePaths) {
  const stage = join(workDir, "flake-stage", "dassie-flake");
  mkdirSync(stage, { recursive: true });
  for (const file of ["flake.nix", "package.nix", "module.nix", "flake.lock"]) {
    const dst = join(stage, file);
    copyFileSync(join(flakeDir, file), dst);
    chmodSync(dst, 0o644);
  }
  const bundles = {};
  for (const [arch, system] of [["x64", "x86_64-linux"], ["arm64", "aarch64-linux"]]) {
    const file = `dassie-${version}-linux-${arch}.tar.gz`;
    bundles[system] = {
      file,
      sha256: sha256Hex(readFileSync(bundlePaths[arch])),
    };
  }
  const releaseJsonPath = join(stage, "release.json");
  writeFileSync(
    releaseJsonPath,
    JSON.stringify({ version, mirror: `https://${HOST}`, bundles }, null, 2) + "\n",
  );
  chmodSync(releaseJsonPath, 0o644);
  const tarPath = join(workDir, "flake.tar");
  const gzPath = join(workDir, "flake.tar.gz");
  execFileSync("tar", [
    "--sort=name",
    "--mtime=@0",
    "--owner=0",
    "--group=0",
    "--numeric-owner",
    "--format=gnu",
    "-C",
    join(workDir, "flake-stage"),
    "-cf",
    tarPath,
    "dassie-flake",
  ]);
  gzipFile(tarPath, gzPath);
  return gzPath;
}

/**
 * Packages the release bundles, flake tarball, SHA256SUMS, meta/latest, and
 * install.sh, signs SHA256SUMS with minisign, and verifies the signed tree.
 * Exported for unit testing.
 */
export function stageAndSignRelease({
  workDir,
  version,
  x64Bin,
  arm64Bin,
  systemdDir,
  flakeDir,
  installTemplate,
  publicKeyPath,
  secretKeyPath,
  password,
  verifierBin,
  releaseScript,
}) {
  const bundleX64 = buildBundle(workDir, x64Bin, systemdDir, version, "x64");
  const bundleArm64 = buildBundle(workDir, arm64Bin, systemdDir, version, "arm64");
  const flakeGz = buildFlakeTarball(workDir, flakeDir, version, {
    x64: bundleX64,
    arm64: bundleArm64,
  });

  const builtTree = join(workDir, "built");
  const verDir = join(builtTree, version);
  mkdirSync(verDir, { recursive: true });
  mkdirSync(join(builtTree, "meta"), { recursive: true });

  const files = [
    `dassie-${version}-linux-arm64.tar.gz`,
    `dassie-${version}-linux-x64.tar.gz`,
    "flake.tar.gz",
  ];
  copyFileSync(bundleArm64, join(verDir, files[0]));
  copyFileSync(bundleX64, join(verDir, files[1]));
  copyFileSync(flakeGz, join(verDir, files[2]));

  const sumsLines = files.map((f) => `${sha256Hex(readFileSync(join(verDir, f)))}  ${f}`);
  writeFileSync(join(verDir, "SHA256SUMS"), `${sumsLines.join("\n")}\n`);
  // `dassie-release verify` and `scripts/release.ts` require meta/latest with no trailing newline.
  writeFileSync(join(builtTree, "meta", "latest"), version);

  const pubKeyLine = readFileSync(publicKeyPath, "utf8").split("\n")[1]?.trim();
  if (!pubKeyLine) throw new Error(`${publicKeyPath} missing key line`);
  const installScript = readFileSync(installTemplate, "utf8")
    .replaceAll("@RELEASE_KEY@", pubKeyLine);
  writeFileSync(join(builtTree, "install.sh"), installScript, { mode: 0o755 });

  const signedTree = join(workDir, "signed");
  execFileSync(
    process.execPath,
    [
      releaseScript,
      builtTree,
      signedTree,
      "--secret-key",
      secretKeyPath,
      "--public-key",
      publicKeyPath,
      "--verifier",
      verifierBin,
      "--version",
      version,
    ],
    {
      stdio: "inherit",
      env: {
        ...process.env,
        ...(password !== null && password !== undefined ? { MINISIGN_PASSWORD: password } : {}),
      },
    },
  );
  return { signedTree, files };
}

async function updateFlakeLatestRoute(token, shareDir, version) {
  const { routeFlake, routes, SCHEME } = await import(join(shareDir, "flake-latest.ts"));
  const base = `https://compute.googleapis.com/compute/v1/projects/${PROJECT}/global/urlMaps/${URL_MAP}`;
  for (let attempt = 0; attempt < 3; attempt++) {
    const getRes = await fetch(base, { headers: { Authorization: `Bearer ${token}` } });
    if (!getRes.ok) {
      throw new Error(`Compute GET urlMap: ${getRes.status} ${await getRes.text()}`);
    }
    const current = await getRes.json();
    if (routes(current, version)) return;
    const updated = routeFlake(current, version);

    // Validate against EXTERNAL_MANAGED before patching, matching scripts/flake-latest.ts.
    const valRes = await fetch(`${base}/validate`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${token}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        resource: updated,
        loadBalancingSchemes: [SCHEME],
      }),
    });
    if (!valRes.ok) {
      throw new Error(`Compute validate urlMap: ${valRes.status} ${await valRes.text()}`);
    }
    const valData = await valRes.json();
    if (!valData?.result?.loadSucceeded) {
      throw new Error(`Compute validate urlMap rejected map: ${JSON.stringify(valData)}`);
    }

    const patchRes = await fetch(base, {
      method: "PATCH",
      headers: {
        Authorization: `Bearer ${token}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify(updated),
    });
    if (patchRes.status === 412) continue;
    if (!patchRes.ok) {
      throw new Error(`Compute PATCH urlMap: ${patchRes.status} ${await patchRes.text()}`);
    }
    const op = await patchRes.json();
    const opUrl = op.selfLink;
    if (opUrl) {
      for (let i = 0; i < 60; i++) {
        const pollRes = await fetch(opUrl, { headers: { Authorization: `Bearer ${token}` } });
        if (!pollRes.ok) {
          throw new Error(`Compute poll op: ${pollRes.status} ${await pollRes.text()}`);
        }
        const poll = await pollRes.json();
        if (poll.status === "DONE") {
          if (poll.error) throw new Error(`Compute urlMap update failed: ${JSON.stringify(poll.error)}`);
          return;
        }
        await new Promise((r) => setTimeout(r, 1000));
      }
      throw new Error("timed out waiting for Compute urlMap update");
    }
    return;
  }
  throw new Error("Compute urlMap update conflicted 3 times");
}

async function main() {
  const [mode, shareDir] = process.argv.slice(2);
  if (mode !== "plan" && mode !== "apply") {
    throw new Error(`usage: release-effect.mjs <plan|apply> <share-dir>`);
  }
  if (!shareDir || !existsSync(shareDir)) {
    throw new Error(`missing share directory: ${shareDir}`);
  }

  if (mode === "plan") {
    console.log(
      `dassie-release plan: would verify binary version == DEPLOY_VERSION, package, minisign, verify, publish to gs://${BUCKET}, and route https://${HOST}${FLAKE_PATH}`,
    );
    return;
  }

  const version = (process.env.DEPLOY_VERSION || "").trim();
  if (!SEMVER_RE.test(version)) {
    throw new Error(`DEPLOY_VERSION must be SemVer X.Y.Z, got ${JSON.stringify(version)}`);
  }

  const x64Bin = join(shareDir, "built", "dassie-x64");
  const arm64Bin = join(shareDir, "built", "dassie-arm64");
  const verifierBin = join(shareDir, "built", "dassie-release");

  // Fail closed before reading the signing key if DEPLOY_VERSION disagrees with the compiled binary.
  const builtVersion = execFileSync(x64Bin, ["--version"], { encoding: "utf8" }).trim();
  if (builtVersion !== `dassie ${version}`) {
    throw new Error(
      `DEPLOY_VERSION ${version} does not match compiled binary (${builtVersion}); bump Cargo.toml version first`,
    );
  }

  const token = await metadataToken();
  const secretKey = await accessSecret(token, "dassie-minisign-secret-key", true);
  const password = await accessSecret(token, "dassie-minisign-password", false);

  const workDir = mkdtempSync(join(tmpdir(), "dassie-release-"));
  try {
    const keyPath = join(workDir, "minisign.key");
    writeFileSync(keyPath, secretKey.endsWith("\n") ? secretKey : `${secretKey}\n`, { mode: 0o600 });

    const { signedTree, files } = stageAndSignRelease({
      workDir,
      version,
      x64Bin,
      arm64Bin,
      systemdDir: join(shareDir, "systemd"),
      flakeDir: join(shareDir, "flake"),
      installTemplate: join(shareDir, "install.sh"),
      publicKeyPath: join(shareDir, "minisign.pub"),
      secretKeyPath: keyPath,
      password,
      verifierBin,
      releaseScript: join(shareDir, "release.ts"),
    });

    const uploadFiles = [...files, "SHA256SUMS", "SHA256SUMS.minisig"];
    for (const f of uploadFiles) {
      const status = await gcsUpload(token, `${version}/${f}`, readFileSync(join(signedTree, version, f)), {
        contentType: f.endsWith(".gz") ? "application/gzip" : "text/plain; charset=utf-8",
        cacheControl: "public, max-age=31536000, immutable",
        immutable: true,
      });
      console.log(`mirror ${version}/${f}: ${status}`);
    }

    const currentBuf = await gcsDownload(token, "meta/latest");
    const current = currentBuf ? currentBuf.toString("utf8").trim() : "";
    if (current && current !== version) {
      try {
        execFileSync(verifierBin, ["supersedes", version, current], { stdio: "inherit" });
      } catch (err) {
        if (err && typeof err === "object" && "status" in err && err.status === 1) {
          console.log(`meta/latest names ${current}, newer than ${version}: leaving meta/latest unchanged`);
          return;
        }
        throw err;
      }
    }

    await gcsUpload(token, "meta/latest", readFileSync(join(signedTree, "meta", "latest")), {
      contentType: "text/plain; charset=utf-8",
      cacheControl: "no-cache, max-age=0",
      immutable: false,
    });
    await gcsUpload(token, "install.sh", readFileSync(join(signedTree, "install.sh")), {
      contentType: "text/plain; charset=utf-8",
      cacheControl: "no-cache, max-age=0",
      immutable: false,
    });

    if (BUCKET === HOST) {
      await updateFlakeLatestRoute(token, shareDir, version);
      console.log(`routed https://${HOST}${FLAKE_PATH} -> /${version}/flake.tar.gz`);
    }
    console.log(`published dassie ${version} to gs://${BUCKET}`);
  } finally {
    rmSync(workDir, { recursive: true, force: true });
  }
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  await main();
}
