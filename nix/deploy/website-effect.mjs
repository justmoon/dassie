// Vorstand Deploy automatic website effect for dassie.land (`effects.x86_64-linux.dassie-website`).
//
// In `plan` mode: prints the site file count and target bucket (`gs://dassie-website`).
// In `apply` mode:
//   1. Obtains a GCP OAuth2 access token from the GKE Workload Identity
//      metadata server (`website-deploy@dassie-390023.iam.gserviceaccount.com`).
//   2. Lists existing objects in `gs://dassie-website` with their MD5 hashes.
//   3. Uploads `assets/**` first with `Cache-Control: public, max-age=31536000, immutable`
//      (skipping objects whose MD5 already matches), then non-asset pages with
//      `Cache-Control: no-cache`, and finally deletes objects no longer in the build.
//   4. Runs `check.sh https://dassie.land/` to verify live headers, redirects, and MIME types.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { extname, join } from "node:path";
import process from "node:process";

const BUCKET = process.env.DASSIE_WEBSITE_BUCKET || "dassie-website";
const SITE_URL = process.env.DASSIE_WEBSITE_URL || "https://dassie.land/";

const MIME_BY_EXT = {
  ".css": "text/css; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".ico": "image/x-icon",
  ".js": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".png": "image/png",
  ".svg": "image/svg+xml",
  ".txt": "text/plain; charset=utf-8",
  ".wasm": "application/wasm",
  ".webp": "image/webp",
  ".woff2": "font/woff2",
  ".xml": "application/xml; charset=utf-8",
};

function contentTypeFor(relPath) {
  return MIME_BY_EXT[extname(relPath).toLowerCase()] || "application/octet-stream";
}

function md5Base64(bytes) {
  return createHash("md5").update(bytes).digest("base64");
}

function walkFiles(root, prefix = "") {
  const out = [];
  for (const name of readdirSync(root).sort()) {
    const full = join(root, name);
    const rel = prefix ? `${prefix}/${name}` : name;
    if (statSync(full).isDirectory()) {
      out.push(...walkFiles(full, rel));
    } else {
      out.push({ rel, full });
    }
  }
  return out;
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

async function listBucketObjects(token) {
  const objects = new Map();
  let pageToken = "";
  while (true) {
    const qs = new URLSearchParams({
      fields: "nextPageToken,items(name,md5Hash,contentType,cacheControl)",
    });
    if (pageToken) qs.set("pageToken", pageToken);
    const res = await fetch(`https://storage.googleapis.com/storage/v1/b/${BUCKET}/o?${qs}`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    if (!res.ok) {
      throw new Error(`GCS list ${BUCKET}: ${res.status} ${await res.text()}`);
    }
    const data = await res.json();
    for (const item of data.items ?? []) {
      objects.set(item.name, item);
    }
    if (!data.nextPageToken) break;
    pageToken = data.nextPageToken;
  }
  return objects;
}

async function uploadObject(token, objectName, bytes, { contentType, cacheControl }) {
  const url = `https://storage.googleapis.com/upload/storage/v1/b/${BUCKET}/o?uploadType=multipart`;
  const boundary = `vbuild_${createHash("sha256").update(objectName).digest("hex").slice(0, 16)}`;
  const meta = JSON.stringify({ name: objectName, contentType, cacheControl });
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
  if (!res.ok) {
    throw new Error(`GCS upload ${objectName}: ${res.status} ${await res.text()}`);
  }
}

async function deleteObject(token, objectName) {
  const encoded = encodeURIComponent(objectName);
  const res = await fetch(`https://storage.googleapis.com/storage/v1/b/${BUCKET}/o/${encoded}`, {
    method: "DELETE",
    headers: { Authorization: `Bearer ${token}` },
  });
  if (res.status !== 404 && !res.ok) {
    throw new Error(`GCS delete ${objectName}: ${res.status} ${await res.text()}`);
  }
}

async function main() {
  const [mode, shareDir] = process.argv.slice(2);
  if (mode !== "plan" && mode !== "apply") {
    throw new Error(`usage: website-effect.mjs <plan|apply> <share-dir>`);
  }
  const distDir = join(shareDir, "dist");
  if (mode === "plan") {
    console.log(`dassie-website plan: would publish built site to gs://${BUCKET} and verify ${SITE_URL}`);
    return;
  }
  if (!existsSync(join(distDir, "index.html")) || !existsSync(join(distDir, "assets"))) {
    throw new Error(`${distDir} is not a built site: missing index.html or assets/`);
  }

  const allFiles = walkFiles(distDir);
  const assets = allFiles.filter((f) => f.rel.startsWith("assets/"));
  const pages = allFiles.filter((f) => !f.rel.startsWith("assets/"));

  const token = await metadataToken();
  const existing = await listBucketObjects(token);
  const wanted = new Set(allFiles.map((f) => f.rel));

  let uploaded = 0;
  let skipped = 0;
  for (const [group, cacheControl] of [
    [assets, "public, max-age=31536000, immutable"],
    [pages, "no-cache"],
  ]) {
    for (const f of group) {
      const bytes = readFileSync(f.full);
      const md5 = md5Base64(bytes);
      const contentType = contentTypeFor(f.rel);
      const cur = existing.get(f.rel);
      if (cur && cur.md5Hash === md5 && cur.contentType === contentType && cur.cacheControl === cacheControl) {
        skipped++;
        continue;
      }
      await uploadObject(token, f.rel, bytes, { contentType, cacheControl });
      uploaded++;
    }
  }

  let deleted = 0;
  for (const name of existing.keys()) {
    if (!wanted.has(name)) {
      await deleteObject(token, name);
      deleted++;
    }
  }
  console.log(`gs://${BUCKET}: uploaded ${uploaded}, unchanged ${skipped}, deleted ${deleted}`);

  execFileSync("bash", [join(shareDir, "scripts", "website", "check.sh"), SITE_URL], {
    stdio: "inherit",
  });
}

await main();
