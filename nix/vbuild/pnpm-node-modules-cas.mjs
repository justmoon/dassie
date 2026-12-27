#!/usr/bin/env node
// Materializes a standard pnpm-style isolated `node_modules/.pnpm/` + per-member
// `node_modules/` + `.bin/` layout from CAS-mounted npm packages
// (`/work/pkgs/npm/<pkg>/<ver>`), driven by a pnpm v9 `pnpm-lock.yaml`.
//
// Zero external dependencies (Node 26 built-ins only). Used by declarative
// `BUILD.toml` targets and OCI builders that mount npm packages via CAS
// (`kind = "pnpm-lock"`).
//
// Integrity verification: `vbuild-core` (`load_pnpm`) parses `pnpm-lock.yaml`
// and `vbuild-ci` (`pkg_fetch`) downloads each tarball strictly from
// allowlisted registry hosts (`registry.npmjs.org`, `npm.jsr.io`), verifies its
// SHA-512 `integrity` digest from `pnpm-lock.yaml` before unpacking into CAS,
// and mounts the verified, content-addressed directories read-only under
// `/work/pkgs/npm/` before this script runs.

import {
  chmodSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, normalize, relative, resolve } from "node:path";
import process from "node:process";
import { pathToFileURL } from "node:url";
import { gunzipSync, gzipSync } from "node:zlib";

function unquoteYamlKey(raw) {
  const s = raw.trim();
  if (
    s.length >= 2 &&
    ((s.startsWith("'") && s.endsWith("'")) || (s.startsWith('"') && s.endsWith('"')))
  ) {
    return s.slice(1, -1);
  }
  return s;
}

function parseInlineList(raw) {
  const s = raw.trim();
  if (!s.startsWith("[") || !s.endsWith("]")) return null;
  const inner = s.slice(1, -1).trim();
  if (!inner) return [];
  return inner.split(",").map((item) => unquoteYamlKey(item));
}

function platformListMatches(list, target) {
  let hasPositive = false;
  let positiveHit = false;
  for (const item of list) {
    if (item.startsWith("!")) {
      if (item.slice(1) === target) return false;
    } else {
      hasPositive = true;
      if (item === target) positiveHit = true;
    }
  }
  return hasPositive ? positiveHit : true;
}

function matchesLinuxX64Glibc(meta) {
  if (!meta) return true;
  if (meta.os && !platformListMatches(meta.os, "linux")) return false;
  if (meta.cpu && !platformListMatches(meta.cpu, "x64")) return false;
  if (meta.libc && !platformListMatches(meta.libc, "glibc")) return false;
  return true;
}

export function parsePnpmPackageKey(rawKey) {
  const paren = rawKey.indexOf("(");
  const base = paren === -1 ? rawKey : rawKey.slice(0, paren);
  const at = base.lastIndexOf("@");
  if (at <= 0) {
    throw new Error(`invalid pnpm package key: ${rawKey}`);
  }
  const name = base.slice(0, at);
  const version = base.slice(at + 1);
  if (!name || !version) {
    throw new Error(`invalid pnpm package key: ${rawKey}`);
  }
  return { name, version };
}

function isSafeNpmName(name) {
  if (!name || name.startsWith("/") || name.includes("\\") || name.includes("\0")) return false;
  const parts = name.split("/");
  if (parts.length === 1) {
    return parts[0] !== "." && parts[0] !== ".." && !parts[0].startsWith("@");
  }
  if (parts.length === 2) {
    return (
      parts[0].startsWith("@") &&
      parts[0].length > 1 &&
      parts[1].length > 0 &&
      parts[1] !== "." &&
      parts[1] !== ".."
    );
  }
  return false;
}

function isSafePathSegment(seg) {
  return (
    typeof seg === "string" &&
    seg.length > 0 &&
    seg !== "." &&
    seg !== ".." &&
    !seg.includes("/") &&
    !seg.includes("\\") &&
    !seg.includes("\0")
  );
}

function isSafeImporterDir(dir) {
  if (dir === ".") return true;
  if (!dir || dir.startsWith("/") || dir.includes("\\") || dir.includes("\0")) return false;
  return dir.split("/").every((seg) => isSafePathSegment(seg));
}

export function snapshotKeyForDep(depAlias, ver) {
  if (ver.startsWith("link:") || ver.startsWith("file:")) {
    return null;
  }
  const paren = ver.indexOf("(");
  const head = paren === -1 ? ver : ver.slice(0, paren);
  const tail = paren === -1 ? "" : ver.slice(paren);
  // Aliased dependency: `real-pkg@1.2.3(peer@...)` or `@scope/real@1.2.3(...)`
  const at = head.lastIndexOf("@");
  if (at > 0) {
    return `${head}${tail}`;
  }
  return `${depAlias}@${ver}`;
}

export function resolveWorkspaceLinkDir(importerDir, ver) {
  if (!ver.startsWith("link:")) return null;
  const rel = ver.slice("link:".length);
  const joined = importerDir === "." ? rel : `${importerDir}/${rel}`;
  const norm = normalize(joined).replaceAll("\\", "/").replace(/\/+$/, "");
  if (norm === "" || norm === "." || norm.startsWith("..") || norm.startsWith("/")) return null;
  if (!isSafeImporterDir(norm)) return null;
  return norm;
}

export function parsePnpmLock(rawYaml) {
  const importers = new Map();
  const pkgMeta = new Map();
  const snapshots = new Map();
  let hasPatchedDependencies = false;

  let section = "";
  let curImporter = null;
  let curDepGroup = "";
  let curDepAlias = null;
  let curPkgKey = null;
  let curPkgListField = null;
  let curSnapKey = null;
  let curSnapGroup = "";

  for (const rawLine of rawYaml.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const indent = rawLine.length - rawLine.trimStart().length;

    if (indent === 0) {
      curImporter = null;
      curDepGroup = "";
      curDepAlias = null;
      curPkgKey = null;
      curPkgListField = null;
      curSnapKey = null;
      curSnapGroup = "";
      if (trimmed === "importers:") section = "importers";
      else if (trimmed === "packages:") section = "packages";
      else if (trimmed === "snapshots:") section = "snapshots";
      else if (trimmed.startsWith("patchedDependencies:")) {
        hasPatchedDependencies = true;
        section = "";
      } else section = "";
      continue;
    }

    if (section === "importers") {
      if (indent === 2) {
        const colon = trimmed.lastIndexOf(":");
        if (colon !== -1) {
          const rest = trimmed.slice(colon + 1).trim();
          if (rest === "" || rest === "{}") {
            curImporter = unquoteYamlKey(trimmed.slice(0, colon));
            if (!isSafeImporterDir(curImporter)) {
              throw new Error(`unsafe importer path in pnpm-lock.yaml: ${curImporter}`);
            }
            if (!importers.has(curImporter)) importers.set(curImporter, []);
            curDepGroup = "";
            curDepAlias = null;
          }
        }
      } else if (indent === 4 && trimmed.endsWith(":") && curImporter !== null) {
        const g = trimmed.slice(0, -1);
        curDepGroup =
          g === "dependencies" || g === "devDependencies" || g === "optionalDependencies" ? g : "";
        curDepAlias = null;
      } else if (indent === 6 && trimmed.endsWith(":") && curImporter !== null && curDepGroup) {
        curDepAlias = unquoteYamlKey(trimmed.slice(0, -1));
      } else if (
        indent === 8 &&
        trimmed.startsWith("version:") &&
        curImporter !== null &&
        curDepAlias !== null
      ) {
        const ver = unquoteYamlKey(trimmed.slice("version:".length));
        importers.get(curImporter).push({
          alias: curDepAlias,
          version: ver,
          optional: curDepGroup === "optionalDependencies",
          dev: curDepGroup === "devDependencies",
        });
        curDepAlias = null;
      }
      continue;
    }

    if (section === "packages") {
      if (indent === 2 && trimmed.endsWith(":")) {
        const rawKey = unquoteYamlKey(trimmed.slice(0, -1));
        const { name, version } = parsePnpmPackageKey(rawKey);
        if (!isSafeNpmName(name) || !isSafePathSegment(version)) {
          throw new Error(`unsafe package key in pnpm-lock.yaml: ${rawKey}`);
        }
        curPkgKey = `npm:${name}@${version}`;
        curPkgListField = null;
        if (!pkgMeta.has(curPkgKey)) pkgMeta.set(curPkgKey, {});
      } else if (indent === 4 && curPkgKey !== null) {
        curPkgListField = null;
        const colon = trimmed.indexOf(":");
        if (colon !== -1) {
          const field = trimmed.slice(0, colon).trim();
          const val = trimmed.slice(colon + 1).trim();
          if (field === "os" || field === "cpu" || field === "libc") {
            const list = parseInlineList(val);
            if (list) {
              pkgMeta.get(curPkgKey)[field] = list;
            } else if (val === "") {
              pkgMeta.get(curPkgKey)[field] = [];
              curPkgListField = field;
            }
          } else if (field === "resolution") {
            if (val.includes("type: directory") || val.includes("type: git") || val.includes("commit:")) {
              pkgMeta.get(curPkgKey).disqualified = true;
            }
          }
        }
      } else if (indent === 6 && curPkgKey !== null) {
        if (curPkgListField && trimmed.startsWith("- ")) {
          pkgMeta.get(curPkgKey)[curPkgListField].push(unquoteYamlKey(trimmed.slice(2)));
        } else if (
          trimmed.startsWith("type: directory") ||
          trimmed.startsWith("type: git") ||
          trimmed.startsWith("commit:")
        ) {
          pkgMeta.get(curPkgKey).disqualified = true;
        }
      }
      continue;
    }

    if (section === "snapshots") {
      if (indent === 2) {
        const colon = trimmed.lastIndexOf(":");
        if (colon !== -1) {
          curSnapKey = unquoteYamlKey(trimmed.slice(0, colon));
          if (!snapshots.has(curSnapKey)) snapshots.set(curSnapKey, []);
          curSnapGroup = "";
        }
      } else if (indent === 4 && trimmed.endsWith(":") && curSnapKey !== null) {
        const g = trimmed.slice(0, -1);
        curSnapGroup = g === "dependencies" || g === "optionalDependencies" ? g : "";
      } else if (indent === 6 && curSnapKey !== null && curSnapGroup) {
        const colon = trimmed.indexOf(":");
        if (colon !== -1) {
          const alias = unquoteYamlKey(trimmed.slice(0, colon));
          const ver = unquoteYamlKey(trimmed.slice(colon + 1));
          snapshots.get(curSnapKey).push({
            alias,
            version: ver,
            optional: curSnapGroup === "optionalDependencies",
          });
        }
      }
    }
  }

  return { importers, pkgMeta, snapshots, hasPatchedDependencies };
}

function normalizeMtimes(dir) {
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    const st = lstatSync(full);
    if (st.isSymbolicLink()) continue;
    if (st.isDirectory()) {
      normalizeMtimes(full);
    }
    utimesSync(full, 0, 0);
  }
  utimesSync(dir, 0, 0);
}

function linkBins(pkgDir, binDir) {
  const pkgJsonPath = join(pkgDir, "package.json");
  if (!existsSync(pkgJsonPath)) return;
  let pkgJson;
  try {
    pkgJson = JSON.parse(readFileSync(pkgJsonPath, "utf8"));
  } catch {
    return;
  }
  const bins = [];
  if (typeof pkgJson.bin === "string" && typeof pkgJson.name === "string") {
    const baseName = pkgJson.name.includes("/") ? pkgJson.name.split("/").pop() : pkgJson.name;
    bins.push([baseName, pkgJson.bin]);
  } else if (pkgJson.bin && typeof pkgJson.bin === "object") {
    for (const [binName, relTarget] of Object.entries(pkgJson.bin)) {
      if (typeof relTarget === "string") bins.push([binName, relTarget]);
    }
  }
  if (bins.length === 0) return;
  mkdirSync(binDir, { recursive: true });
  for (const [binName, relTarget] of bins) {
    if (!isSafePathSegment(binName)) continue;
    const absTarget = resolve(pkgDir, relTarget);
    if (!absTarget.startsWith(`${resolve(pkgDir)}/`) || !existsSync(absTarget)) continue;
    try {
      chmodSync(absTarget, 0o755);
    } catch {
      // Ignore if read-only.
    }
    const linkPath = join(binDir, binName);
    rmSync(linkPath, { force: true });
    symlinkSync(relative(binDir, absTarget), linkPath);
  }
}

export function resolveClosureForMembers(lock, members, { prodOnly = false } = {}) {
  if (lock.hasPatchedDependencies) {
    throw new Error("pnpm-lock.yaml declares patchedDependencies (unsupported)");
  }

  const impQueue = [];
  const visitedImporters = new Set();
  const seedMembers = members.length > 0 ? members : [...lock.importers.keys()].sort();
  for (const m of seedMembers) {
    if (!isSafeImporterDir(m)) {
      throw new Error(`unsafe importer path: ${JSON.stringify(m)}`);
    }
    if (!lock.importers.has(m)) {
      throw new Error(`pnpm-lock.yaml missing importer ${JSON.stringify(m)}`);
    }
    if (!visitedImporters.has(m)) {
      visitedImporters.add(m);
      impQueue.push(m);
    }
  }

  const visitedSnaps = new Map(); // snapKey -> { name, version }
  const snapDeps = new Map(); // snapKey -> Map<alias, { snapKey, pkgName }>
  const importerLinks = new Map(); // importer -> Map<alias, { kind: "snap", snapKey, pkgName } | { kind: "ws", dir }>
  const snapQueue = [];

  function registerDep(alias, version, optional) {
    if (!isSafeNpmName(alias)) {
      throw new Error(`unsafe npm alias: ${alias}`);
    }
    const snapKey = snapshotKeyForDep(alias, version);
    if (!snapKey) {
      throw new Error(`unsupported dependency version ${alias}@${version}`);
    }
    const { name, version: pkgVer } = parsePnpmPackageKey(snapKey);
    if (!isSafeNpmName(name) || !isSafePathSegment(pkgVer)) {
      throw new Error(`unsafe npm package key: ${snapKey}`);
    }
    const meta = lock.pkgMeta.get(`npm:${name}@${pkgVer}`);
    if (meta?.disqualified) {
      throw new Error(`unsupported git/directory package ${name}@${pkgVer}`);
    }
    if (!matchesLinuxX64Glibc(meta)) {
      if (optional) return null;
      throw new Error(`non-optional package ${name}@${pkgVer} does not match linux/x64/glibc`);
    }
    if (!visitedSnaps.has(snapKey)) {
      visitedSnaps.set(snapKey, { name, version: pkgVer });
      snapQueue.push(snapKey);
    }
    return { snapKey, pkgName: name };
  }

  function setUniqueLink(map, alias, entry, context) {
    const existing = map.get(alias);
    if (existing) {
      if (JSON.stringify(existing) !== JSON.stringify(entry)) {
        throw new Error(`conflicting duplicate alias ${alias} in ${context}`);
      }
      return;
    }
    map.set(alias, entry);
  }

  while (impQueue.length > 0) {
    const imp = impQueue.shift();
    const links = new Map();
    importerLinks.set(imp, links);
    for (const dep of lock.importers.get(imp) ?? []) {
      if (prodOnly && dep.dev) continue;
      if (dep.version.startsWith("link:")) {
        const linkedDir = resolveWorkspaceLinkDir(imp, dep.version);
        if (!linkedDir || !lock.importers.has(linkedDir)) {
          throw new Error(`invalid workspace link ${dep.version} in importer ${imp}`);
        }
        setUniqueLink(links, dep.alias, { kind: "ws", dir: linkedDir }, imp);
        if (!visitedImporters.has(linkedDir)) {
          visitedImporters.add(linkedDir);
          impQueue.push(linkedDir);
        }
      } else {
        const reg = registerDep(dep.alias, dep.version, dep.optional);
        if (reg) setUniqueLink(links, dep.alias, { kind: "snap", ...reg }, imp);
      }
    }
  }

  while (snapQueue.length > 0) {
    const snapKey = snapQueue.shift();
    if (!lock.snapshots.has(snapKey)) {
      throw new Error(`pnpm-lock.yaml missing snapshots entry for ${snapKey}`);
    }
    const depsMap = new Map();
    snapDeps.set(snapKey, depsMap);
    for (const dep of lock.snapshots.get(snapKey)) {
      const reg = registerDep(dep.alias, dep.version, dep.optional);
      if (reg) setUniqueLink(depsMap, dep.alias, reg, snapKey);
    }
  }

  return { visitedSnaps, snapDeps, importerLinks };
}

function writeOctal(buf, offset, length, value) {
  const oct = value.toString(8).padStart(length - 1, "0");
  buf.write(oct, offset, length - 1, "ascii");
  buf[offset + length - 1] = 0;
}

function makeTarHeader(name, size, mode, typeflag) {
  const hdr = Buffer.alloc(512);
  const nameBuf = Buffer.from(name, "utf8");
  nameBuf.copy(hdr, 0, 0, Math.min(nameBuf.length, 100));
  writeOctal(hdr, 100, 8, mode & 0o777);
  writeOctal(hdr, 108, 8, 0); // uid
  writeOctal(hdr, 116, 8, 0); // gid
  writeOctal(hdr, 124, 12, size);
  writeOctal(hdr, 136, 12, 0); // mtime = 0
  hdr.fill(0x20, 148, 156); // checksum placeholder
  hdr[156] = typeflag.charCodeAt(0);
  hdr.write("ustar\0", 257, 6, "ascii");
  hdr.write("00", 263, 2, "ascii");
  let sum = 0;
  for (let i = 0; i < 512; i++) sum += hdr[i];
  const chk = sum.toString(8).padStart(6, "0");
  hdr.write(chk, 148, 6, "ascii");
  hdr[154] = 0;
  hdr[155] = 0x20;
  return hdr;
}

function padTarBlock(len) {
  const rem = len % 512;
  return rem === 0 ? 0 : 512 - rem;
}

function makePaxPathRecord(relPath) {
  const body = ` path=${relPath}\n`;
  let len = Buffer.byteLength(body, "utf8") + 1;
  while (true) {
    const rec = `${len}${body}`;
    const actual = Buffer.byteLength(rec, "utf8");
    if (actual === len) return Buffer.from(rec, "utf8");
    len = actual;
  }
}

/**
 * Deterministically packs a symlink-free directory tree into a POSIX USTAR+PAX
 * `.tar.gz` archive (sorted entries, 0:0 ownership, zeroed mtime, regular files
 * only). Fails closed on symlinks or unsupported file types.
 */
export function packDirToTarGz(srcDir, outPath) {
  const root = resolve(srcDir);
  const chunks = [];
  function walk(dir, prefix) {
    const entries = readdirSync(dir, { withFileTypes: true }).sort((a, b) =>
      a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
    );
    for (const entry of entries) {
      const abs = join(dir, entry.name);
      const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
      const st = lstatSync(abs);
      if (st.isSymbolicLink()) {
        throw new Error(`packDirToTarGz: symlink not allowed: ${rel}`);
      }
      if (st.isDirectory()) {
        walk(abs, rel);
      } else if (st.isFile()) {
        const data = readFileSync(abs);
        const mode = (st.mode & 0o111) !== 0 ? 0o555 : 0o444;
        if (Buffer.byteLength(rel, "utf8") > 100) {
          const pax = makePaxPathRecord(rel);
          chunks.push(makeTarHeader("PaxHeader", pax.length, 0o644, "x"));
          chunks.push(pax);
          const paxPad = padTarBlock(pax.length);
          if (paxPad > 0) chunks.push(Buffer.alloc(paxPad));
        }
        chunks.push(makeTarHeader(rel, data.length, mode, "0"));
        chunks.push(data);
        const pad = padTarBlock(data.length);
        if (pad > 0) chunks.push(Buffer.alloc(pad));
      } else {
        throw new Error(`packDirToTarGz: unsupported file type: ${rel}`);
      }
    }
  }
  walk(root, "");
  chunks.push(Buffer.alloc(1024)); // EOF two 512-byte zero blocks
  const gz = gzipSync(Buffer.concat(chunks), { level: 6 });
  // Zero gzip header mtime (bytes 4..8) and OS byte (byte 9) for cross-platform determinism.
  gz[4] = 0;
  gz[5] = 0;
  gz[6] = 0;
  gz[7] = 0;
  gz[9] = 3; // Unix
  mkdirSync(dirname(resolve(outPath)), { recursive: true });
  writeFileSync(outPath, gz);
}

/**
 * Extracts a `.tar.gz` archive produced by `packDirToTarGz` into `dstDir`,
 * validating every path against absolute paths and `..` traversal and accepting
 * only regular files, directories, and PAX `path=` headers.
 */
export function extractTarGzToDir(archivePath, dstDir) {
  const tar = gunzipSync(readFileSync(archivePath));
  const resolvedDst = resolve(dstDir);
  mkdirSync(resolvedDst, { recursive: true });
  let off = 0;
  let nextPaxPath = null;
  while (off + 512 <= tar.length) {
    const hdr = tar.subarray(off, off + 512);
    off += 512;
    let allZero = true;
    for (let i = 0; i < 512; i++) {
      if (hdr[i] !== 0) {
        allZero = false;
        break;
      }
    }
    if (allZero) break;

    const rawName = hdr.subarray(0, 100).toString("utf8").replace(/\0.*$/, "");
    const mode = parseInt(hdr.subarray(100, 108).toString("ascii").replace(/\0.*$/, "").trim() || "644", 8);
    const size = parseInt(hdr.subarray(124, 136).toString("ascii").replace(/\0.*$/, "").trim() || "0", 8);
    const typeflag = String.fromCharCode(hdr[156]);
    const prefix = hdr.subarray(345, 500).toString("utf8").replace(/\0.*$/, "");
    const dataEnd = off + size;
    if (dataEnd > tar.length) {
      throw new Error("extractTarGzToDir: truncated tar entry");
    }
    const payload = tar.subarray(off, dataEnd);
    off = dataEnd + padTarBlock(size);

    if (typeflag === "x") {
      const text = payload.toString("utf8");
      let p = 0;
      while (p < text.length) {
        const sp = text.indexOf(" ", p);
        if (sp === -1) break;
        const recLen = parseInt(text.slice(p, sp), 10);
        const rec = text.slice(sp + 1, p + recLen);
        if (rec.startsWith("path=")) {
          nextPaxPath = rec.slice("path=".length).replace(/\n$/, "");
        }
        p += recLen;
      }
      continue;
    }

    const rel = nextPaxPath ?? (prefix ? `${prefix}/${rawName}` : rawName);
    nextPaxPath = null;
    if (
      !rel ||
      rel.startsWith("/") ||
      rel.includes("\0") ||
      rel.split("/").some((seg) => seg === ".." || seg === ".")
    ) {
      throw new Error(`extractTarGzToDir: unsafe tar path: ${JSON.stringify(rel)}`);
    }
    const target = join(resolvedDst, rel);
    if (typeflag === "5") {
      mkdirSync(target, { recursive: true });
    } else if (typeflag === "0" || typeflag === "\0") {
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, payload);
      chmodSync(target, (mode & 0o111) !== 0 ? 0o555 : 0o444);
    } else {
      throw new Error(`extractTarGzToDir: unsupported tar entry type '${typeflag}' for ${rel}`);
    }
  }
}

export function materializeNodeModules({
  lockPath,
  pkgsDir,
  pkgsArchive = null,
  wsRoot,
  outRoot,
  members,
  prodOnly = false,
}) {
  let tempExtractDir = null;
  try {
    let effectivePkgsDir = pkgsDir;
    if (pkgsArchive) {
      tempExtractDir = mkdtempSync(join(tmpdir(), "pnpm-cas-pkgs-"));
      extractTarGzToDir(pkgsArchive, tempExtractDir);
      effectivePkgsDir = tempExtractDir;
    }
    return materializeNodeModulesFromDir({
      lockPath,
      pkgsDir: effectivePkgsDir,
      wsRoot,
      outRoot,
      members,
      prodOnly,
    });
  } finally {
    if (tempExtractDir) {
      rmSync(tempExtractDir, { recursive: true, force: true });
    }
  }
}

function materializeNodeModulesFromDir({
  lockPath,
  pkgsDir,
  wsRoot,
  outRoot,
  members,
  prodOnly = false,
}) {
  const lock = parsePnpmLock(readFileSync(lockPath, "utf8"));
  const { visitedSnaps, snapDeps, importerLinks } = resolveClosureForMembers(lock, members, {
    prodOnly,
  });

  const resolvedOutRoot = resolve(outRoot);
  const resolvedWsRoot = resolve(wsRoot);
  const resolvedPkgsDir = resolve(pkgsDir);
  const pnpmDir = join(resolvedOutRoot, ".pnpm");

  // Assign deterministic snapshot directory names (`s0`, `s1`, ...) in sorted key order.
  const sortedSnapKeys = [...visitedSnaps.keys()].sort();
  const snapDirName = new Map();
  sortedSnapKeys.forEach((key, idx) => snapDirName.set(key, `s${idx}`));

  rmSync(pnpmDir, { recursive: true, force: true });
  mkdirSync(pnpmDir, { recursive: true });

  // 1. Copy each package payload into `<outRoot>/.pnpm/<sN>/node_modules/<pkgName>`.
  for (const snapKey of sortedSnapKeys) {
    const { name, version } = visitedSnaps.get(snapKey);
    const srcDir = join(resolvedPkgsDir, name, version);
    if (!existsSync(srcDir)) {
      throw new Error(`missing CAS npm package directory: ${srcDir}`);
    }
    const destDir = join(pnpmDir, snapDirName.get(snapKey), "node_modules", name);
    mkdirSync(dirname(destDir), { recursive: true });
    cpSync(srcDir, destDir, { recursive: true, dereference: true });
    normalizeMtimes(destDir);
  }

  // 2. Wire sibling dependency symlinks + snapshot-level `.bin` inside each snapshot.
  for (const snapKey of sortedSnapKeys) {
    const selfDir = join(pnpmDir, snapDirName.get(snapKey), "node_modules");
    const selfBinDir = join(selfDir, ".bin");
    const { name: selfName } = visitedSnaps.get(snapKey);
    for (const [alias, target] of (snapDeps.get(snapKey) ?? new Map()).entries()) {
      if (alias === selfName) continue;
      const linkPath = join(selfDir, alias);
      const targetDir = join(pnpmDir, snapDirName.get(target.snapKey), "node_modules", target.pkgName);
      mkdirSync(dirname(linkPath), { recursive: true });
      rmSync(linkPath, { recursive: true, force: true });
      symlinkSync(relative(dirname(linkPath), targetDir), linkPath);
      linkBins(targetDir, selfBinDir);
    }
  }

  // 3. Wire each importer's `node_modules/` (root `.` -> `<outRoot>`, others -> `<wsRoot>/<imp>/node_modules`).
  for (const [imp, links] of importerLinks.entries()) {
    const nmDir = imp === "." ? resolvedOutRoot : join(resolvedWsRoot, imp, "node_modules");
    const binDir = join(nmDir, ".bin");
    mkdirSync(nmDir, { recursive: true });
    for (const [alias, entry] of links.entries()) {
      const linkPath = join(nmDir, alias);
      mkdirSync(dirname(linkPath), { recursive: true });
      rmSync(linkPath, { recursive: true, force: true });
      if (entry.kind === "snap") {
        const targetDir = join(pnpmDir, snapDirName.get(entry.snapKey), "node_modules", entry.pkgName);
        symlinkSync(relative(dirname(linkPath), targetDir), linkPath);
        linkBins(targetDir, binDir);
      } else {
        const wsTarget = join(resolvedWsRoot, entry.dir);
        symlinkSync(relative(dirname(linkPath), wsTarget), linkPath);
      }
    }
  }

  return {
    snapshotCount: sortedSnapKeys.length,
    importerCount: importerLinks.size,
  };
}

function parseArgs(argv) {
  const opts = {
    lockPath: null,
    pkgsDir: "/work/pkgs/npm",
    pkgsArchive: null,
    wsRoot: null,
    outRoot: null,
    members: [],
    prodOnly: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--lock") opts.lockPath = argv[++i];
    else if (a === "--pkgs") opts.pkgsDir = argv[++i];
    else if (a === "--pkgs-archive") opts.pkgsArchive = argv[++i];
    else if (a === "--ws") opts.wsRoot = argv[++i];
    else if (a === "--out-root") opts.outRoot = argv[++i];
    else if (a === "--member") opts.members.push(argv[++i]);
    else if (a === "--prod-only") opts.prodOnly = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  if (!opts.lockPath) throw new Error("missing required --lock <path>");
  if (!opts.wsRoot && !opts.outRoot) throw new Error("missing required --ws or --out-root");
  if (!opts.wsRoot) opts.wsRoot = dirname(resolve(opts.outRoot));
  if (!opts.outRoot) opts.outRoot = join(resolve(opts.wsRoot), "node_modules");
  return opts;
}

if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  const argv = process.argv.slice(2);
  if (argv[0] === "--pack-dir") {
    if (argv.length !== 3) {
      throw new Error("usage: pnpm-node-modules-cas.mjs --pack-dir <src-dir> <out.tar.gz>");
    }
    packDirToTarGz(argv[1], argv[2]);
  } else {
    const opts = parseArgs(argv);
    materializeNodeModules(opts);
  }
}
