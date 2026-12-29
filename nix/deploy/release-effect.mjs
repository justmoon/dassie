// Vorstand Deploy manual release effect for Dassie (`effects.x86_64-linux.dassie-release`).
//
// In `plan` mode: prints what would be packaged, signed, and published without
// accessing Secret Manager or GCP.
// In `apply` mode:
//   1. Validates `DEPLOY_VERSION` (SemVer `X.Y.Z`).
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
//      and points `get.dassie.land/flake/latest.tar.gz` at `<version>` in the
//      `get-dassie-land` Compute URL map.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";

const PROJECT = "dassie-390023";
const BUCKET = process.env.DASSIE_MIRROR_BUCKET || "get.dassie.land";
const URL_MAP = "get-dassie-land";
const HOST = "get.dassie.land";
const MATCHER = "get-dassie-land-flake";
const FLAKE_PATH = "/flake/latest.tar.gz";
const SEMVER_RE = /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/;

function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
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
  if (res.status === 404 && !required) return null;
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
  const gz = execFileSync("gzip", ["-9", "--no-name", "-c", tarPath]);
  writeFileSync(gzPath, gz);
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
  const gz = execFileSync("gzip", ["-9", "--no-name", "-c", tarPath]);
  writeFileSync(gzPath, gz);
  return gzPath;
}

function routeFlake(map, version) {
  const hostRules = map.hostRules ?? [];
  const pathMatchers = map.pathMatchers ?? [];
  const existing = pathMatchers.find((m) => m.name === MATCHER);
  const service = existing?.defaultService ?? map.defaultService;
  if (!service) {
    throw new Error(`URL map ${URL_MAP} has no defaultService for ${HOST}`);
  }
  const rule = {
    priority: 1,
    matchRules: [{ fullPathMatch: FLAKE_PATH }],
    service,
    routeAction: { urlRewrite: { pathPrefixRewrite: `/${version}/flake.tar.gz` } },
    headerAction: {
      responseHeadersToAdd: [
        {
          headerName: "Link",
          headerValue: `<https://${HOST}/${version}/flake.tar.gz>; rel="immutable"`,
          replace: true,
        },
      ],
    },
  };
  const nextMatchers = existing
    ? pathMatchers.map((m) => (m.name === MATCHER ? { ...m, routeRules: [rule] } : m))
    : [...pathMatchers, { name: MATCHER, defaultService: service, routeRules: [rule] }];
  const hasHostRule = hostRules.some((r) => r.pathMatcher === MATCHER);
  const nextHostRules = hasHostRule
    ? hostRules
    : [...hostRules, { hosts: [HOST], pathMatcher: MATCHER }];
  return { ...map, hostRules: nextHostRules, pathMatchers: nextMatchers };
}

async function updateFlakeLatestRoute(token, version) {
  const base = `https://compute.googleapis.com/compute/v1/projects/${PROJECT}/global/urlMaps/${URL_MAP}`;
  for (let attempt = 0; attempt < 3; attempt++) {
    const getRes = await fetch(base, { headers: { Authorization: `Bearer ${token}` } });
    if (!getRes.ok) {
      throw new Error(`Compute GET urlMap: ${getRes.status} ${await getRes.text()}`);
    }
    const current = await getRes.json();
    const updated = routeFlake(current, version);
    const patchRes = await fetch(base, {
      method: "PATCH",
      headers: {
        Authorization: `Bearer ${token}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        fingerprint: current.fingerprint,
        hostRules: updated.hostRules,
        pathMatchers: updated.pathMatchers,
      }),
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
    console.log(`dassie-release plan: would package, minisign, verify, and publish to gs://${BUCKET}`);
    console.log(`  x64 binary:   ${join(shareDir, "built", "dassie-x64")}`);
    console.log(`  arm64 binary: ${join(shareDir, "built", "dassie-arm64")}`);
    console.log(`  verifier:     ${join(shareDir, "built", "dassie-release")}`);
    console.log(`  public key:   ${join(shareDir, "minisign.pub")}`);
    return;
  }

  const version = (process.env.DEPLOY_VERSION || "").trim();
  if (!SEMVER_RE.test(version)) {
    throw new Error(`DEPLOY_VERSION must be SemVer X.Y.Z, got ${JSON.stringify(version)}`);
  }

  const token = await metadataToken();
  const secretKey = await accessSecret(token, "dassie-minisign-secret-key", true);
  const password = await accessSecret(token, "dassie-minisign-password", false);

  const workDir = mkdtempSync(join(tmpdir(), "dassie-release-"));
  try {
    const keyPath = join(workDir, "minisign.key");
    writeFileSync(keyPath, secretKey.endsWith("\n") ? secretKey : `${secretKey}\n`, { mode: 0o600 });

    const bundleX64 = buildBundle(
      workDir,
      join(shareDir, "built", "dassie-x64"),
      join(shareDir, "systemd"),
      version,
      "x64",
    );
    const bundleArm64 = buildBundle(
      workDir,
      join(shareDir, "built", "dassie-arm64"),
      join(shareDir, "systemd"),
      version,
      "arm64",
    );
    const flakeGz = buildFlakeTarball(
      workDir,
      join(shareDir, "flake"),
      version,
      { x64: bundleX64, arm64: bundleArm64 },
    );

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
    writeFileSync(join(builtTree, "meta", "latest"), `${version}\n`);

    const pubKeyLine = readFileSync(join(shareDir, "minisign.pub"), "utf8").split("\n")[1]?.trim();
    if (!pubKeyLine) throw new Error("minisign.pub missing key line");
    const installScript = readFileSync(join(shareDir, "install.sh"), "utf8")
      .replaceAll("@RELEASE_KEY@", pubKeyLine);
    writeFileSync(join(builtTree, "install.sh"), installScript, { mode: 0o755 });

    const signedTree = join(workDir, "signed");
    execFileSync(
      process.execPath,
      [
        join(shareDir, "release.ts"),
        builtTree,
        signedTree,
        "--secret-key",
        keyPath,
        "--public-key",
        join(shareDir, "minisign.pub"),
        "--verifier",
        join(shareDir, "built", "dassie-release"),
        "--version",
        version,
      ],
      {
        stdio: "inherit",
        env: {
          ...process.env,
          ...(password !== null ? { MINISIGN_PASSWORD: password } : {}),
        },
      },
    );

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
        execFileSync(join(shareDir, "built", "dassie-release"), ["supersedes", version, current], {
          stdio: "inherit",
        });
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
      await updateFlakeLatestRoute(token, version);
      console.log(`routed https://${HOST}${FLAKE_PATH} -> /${version}/flake.tar.gz`);
    }
    console.log(`published dassie ${version} to gs://${BUCKET}`);
  } finally {
    rmSync(workDir, { recursive: true, force: true });
  }
}

await main();
