import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { pathToFileURL } from "node:url";

// Only these generated subdirectories inside <checkout>/target may be deleted.
const KNOWN_TOP_LEVEL_DIRS = ["mutants", "llvm-cov-target", "tmp"];

export function formatBytes(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = bytes;
  let unitIndex = -1;
  while (value >= 1024 && unitIndex < units.length - 1) {
    value /= 1024;
    unitIndex += 1;
  }
  return `${value.toFixed(1)} ${units[unitIndex]}`;
}

function lstatOrNull(p) {
  try {
    return fs.lstatSync(p);
  } catch (err) {
    if (err && err.code === "ENOENT") return null;
    throw err;
  }
}

/**
 * Computes the apparent size of a file or directory without following symlinks or junctions.
 */
export function dirSizeBytes(rootPath) {
  const rootStat = lstatOrNull(rootPath);
  if (!rootStat || rootStat.isSymbolicLink()) return 0;
  if (!rootStat.isDirectory()) return rootStat.size;

  let total = 0;
  const stack = [rootPath];
  while (stack.length > 0) {
    const dir = stack.pop();
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      const fullPath = path.join(dir, entry.name);
      const stat = lstatOrNull(fullPath);
      if (!stat || stat.isSymbolicLink()) continue;
      if (stat.isDirectory()) {
        stack.push(fullPath);
      } else if (stat.isFile()) {
        total += stat.size;
      }
    }
  }
  return total;
}

function isStrictlyInside(parentReal, childPath) {
  const childReal = fs.realpathSync(childPath);
  const rel = path.relative(parentReal, childReal);
  return rel !== "" && !rel.startsWith("..") && !path.isAbsolute(rel);
}

function listOtherWorktreeTargets(checkoutRoot) {
  const result = spawnSync("git", ["worktree", "list", "--porcelain"], {
    cwd: checkoutRoot,
    encoding: "utf8",
  });
  if (result.status !== 0 || !result.stdout) return [];

  const checkoutReal = fs.realpathSync(checkoutRoot);
  const reports = [];
  for (const line of result.stdout.split(/\r?\n/)) {
    if (!line.startsWith("worktree ")) continue;
    const wtPath = line.slice("worktree ".length).trim();
    if (!wtPath) continue;
    let wtReal;
    try {
      wtReal = fs.realpathSync(wtPath);
    } catch {
      continue;
    }
    if (wtReal === checkoutReal) continue;
    const wtTarget = path.join(wtPath, "target");
    const stat = lstatOrNull(wtTarget);
    if (!stat || stat.isSymbolicLink() || !stat.isDirectory()) continue;
    reports.push({ worktree: wtPath, target: wtTarget, bytes: dirSizeBytes(wtTarget) });
  }
  return reports;
}

export function cleanTarget({
  checkoutRoot = process.cwd(),
  apply = false,
  cargoIncremental = process.env.CARGO_INCREMENTAL,
  includeWorktrees = true,
  log = (msg) => console.log(msg),
} = {}) {
  const targetDir = path.join(checkoutRoot, "target");
  const targetStat = lstatOrNull(targetDir);

  if (!targetStat) {
    log(`No target/ directory found in ${checkoutRoot}.`);
    return { removed: [], skipped: [], reported: [], freedBytes: 0, refused: false };
  }
  if (targetStat.isSymbolicLink() || !targetStat.isDirectory()) {
    throw new Error(
      `Refusing to inspect ${targetDir}: target must be a real directory, not a symlink or file.`,
    );
  }

  const targetReal = fs.realpathSync(targetDir);
  const removed = [];
  const skipped = [];
  const reported = [];
  let freedBytes = 0;

  const candidates = [];

  const incrementalDir = path.join(targetDir, "debug", "incremental");
  const incStat = lstatOrNull(incrementalDir);
  if (incStat) {
    if (incStat.isSymbolicLink() || !incStat.isDirectory()) {
      skipped.push({ path: incrementalDir, reason: "not a real directory (symlink/junction or file)" });
    } else if (cargoIncremental === "0") {
      candidates.push({ path: incrementalDir, label: "debug/incremental" });
    } else {
      skipped.push({
        path: incrementalDir,
        label: "debug/incremental",
        bytes: dirSizeBytes(incrementalDir),
        reason: "CARGO_INCREMENTAL is not 0",
      });
    }
  }

  for (const name of KNOWN_TOP_LEVEL_DIRS) {
    const dir = path.join(targetDir, name);
    const stat = lstatOrNull(dir);
    if (!stat) continue;
    if (stat.isSymbolicLink() || !stat.isDirectory()) {
      skipped.push({ path: dir, label: name, reason: "not a real directory (symlink/junction or file)" });
      continue;
    }
    candidates.push({ path: dir, label: name });
  }

  for (const candidate of candidates) {
    if (!isStrictlyInside(targetReal, candidate.path)) {
      skipped.push({ path: candidate.path, label: candidate.label, reason: "escapes target/" });
      continue;
    }
    const bytes = dirSizeBytes(candidate.path);
    if (apply) {
      fs.rmSync(candidate.path, { recursive: true, force: false });
      removed.push({ path: candidate.path, label: candidate.label, bytes });
      freedBytes += bytes;
      log(`Removed target/${candidate.label} (${formatBytes(bytes)})`);
    } else {
      log(`Would remove target/${candidate.label} (${formatBytes(bytes)})`);
      reported.push({ path: candidate.path, label: candidate.label, bytes });
    }
  }

  // Report unknown top-level directories without deleting them.
  const ignoredTopLevel = new Set(["debug", "release", ...KNOWN_TOP_LEVEL_DIRS]);
  const topEntries = fs.readdirSync(targetDir, { withFileTypes: true });
  for (const entry of topEntries) {
    if (ignoredTopLevel.has(entry.name)) continue;
    const entryPath = path.join(targetDir, entry.name);
    const stat = lstatOrNull(entryPath);
    if (!stat || stat.isSymbolicLink() || !stat.isDirectory()) continue;
    const bytes = dirSizeBytes(entryPath);
    reported.push({ path: entryPath, label: entry.name, bytes, unknown: true });
    log(`Kept target/${entry.name} (${formatBytes(bytes)}) [not in known generated folders]`);
  }

  for (const entry of skipped) {
    const sizeText = entry.bytes !== undefined ? ` (${formatBytes(entry.bytes)})` : "";
    log(`Skipped ${path.relative(checkoutRoot, entry.path)}${sizeText}: ${entry.reason}`);
  }

  if (includeWorktrees) {
    const others = listOtherWorktreeTargets(checkoutRoot);
    if (others.length > 0) {
      log("Other worktree target/ directories (report only, never deleted):");
      for (const wt of others) {
        log(`  ${wt.worktree}: ${formatBytes(wt.bytes)}`);
      }
    }
  }

  if (apply) {
    log(`Total freed: ${formatBytes(freedBytes)}`);
  } else {
    log("Dry run only. Re-run with --apply to remove the listed generated folders.");
  }

  return { removed, skipped, reported, freedBytes, refused: false };
}

function main() {
  const args = process.argv.slice(2);
  let apply = false;
  for (const arg of args) {
    if (arg === "--apply") {
      apply = true;
    } else if (arg === "--dry-run") {
      apply = false;
    } else {
      console.error("Usage: node scripts/clean-target.mjs [--dry-run|--apply]");
      process.exit(1);
    }
  }

  try {
    cleanTarget({ apply });
  } catch (err) {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  main();
}
