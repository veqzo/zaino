import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";

const NEXTEST_VERSION = "0.9.154";
const FAST_FILTER = "kind(lib) | package(=zaino-protocol)";
const TIDY_FILTER = "not binary(tidy)";
const DOCTEST_FENCE_RE = /^[ \t]*\/\/[\/!][ \t]*```/m;

const rawArgs = process.argv.slice(2);
let mode;
let suite;
let profile;

for (const arg of rawArgs) {
  if (arg === "--ci" || arg === "--worker" || arg === "--fast") {
    if (mode !== undefined) {
      console.error(`Unexpected extra mode flag: ${arg}`);
      process.exit(1);
    }
    mode = arg;
  } else if (arg === "lint" || arg === "tests" || arg === "policy") {
    if (suite !== undefined) {
      console.error(`Unexpected extra suite argument: ${arg}`);
      process.exit(1);
    }
    suite = arg;
  } else if (arg.startsWith("--profile=")) {
    profile = arg.slice("--profile=".length);
  } else {
    console.error(
      "Usage: node scripts/check.mjs [--ci|--worker|--fast] [lint|tests|policy] [--profile=<name>]",
    );
    process.exit(1);
  }
}

if (mode === "--worker" && profile === undefined) {
  profile = "worker";
}

// Respect an explicit CARGO_BUILD_JOBS. In solo/CI runs without one, cap at 6 CPUs.
const baseEnv = { ...process.env };
if (mode === "--ci" && !baseEnv.CARGO_BUILD_JOBS) {
  const cpus = typeof os.availableParallelism === "function"
    ? os.availableParallelism()
    : os.cpus().length;
  baseEnv.CARGO_BUILD_JOBS = String(Math.min(6, Math.max(1, cpus)));
}

function run(env, command, args) {
  const result = spawnSync(command, args, {
    stdio: "inherit",
    env: { ...baseEnv, ...env },
  });
  if (result.status !== 0) {
    console.error(`${command} ${args.join(" ")} failed`);
    if (result.error) console.error(result.error.message);
    process.exit(result.status ?? 1);
  }
}

const cargo = (...args) => run({}, "cargo", args);

function gitLines(args) {
  const result = spawnSync("git", args, {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "ignore"],
    env: baseEnv,
  });
  if (result.error || result.status !== 0) {
    return null;
  }
  return result.stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function changedPathsSinceBase() {
  let base = null;
  for (const ref of ["origin/main", "main"]) {
    const out = gitLines(["merge-base", "HEAD", ref]);
    if (out && out.length > 0) {
      base = out[0];
      break;
    }
  }
  if (!base) {
    return null;
  }
  const sets = [
    gitLines(["diff", "--name-only", "--diff-filter=ACMR", `${base}...HEAD`]),
    gitLines(["diff", "--name-only", "--diff-filter=ACMR"]),
    gitLines(["diff", "--cached", "--name-only", "--diff-filter=ACMR"]),
    gitLines(["ls-files", "--others", "--exclude-standard"]),
  ];
  if (sets.some((set) => set === null)) {
    return null;
  }
  return [...new Set(sets.flat())];
}

function checkFormatting() {
  if (mode === "--ci") {
    cargo("fmt", "--all", "--check");
    return;
  }
  const changed = changedPathsSinceBase();
  if (changed === null || changed.includes("rustfmt.toml")) {
    cargo("fmt", "--all", "--check");
    return;
  }
  const rsFiles = changed.filter((file) => file.endsWith(".rs") && fs.existsSync(file));
  if (rsFiles.length === 0) {
    return;
  }
  if (rsFiles.length > 64) {
    cargo("fmt", "--all", "--check");
    return;
  }
  const probe = spawnSync("rustfmt", ["--version"], { stdio: "ignore", env: baseEnv });
  if (probe.error || probe.status !== 0) {
    cargo("fmt", "--all", "--check");
    return;
  }
  run({}, "rustfmt", ["--check", ...rsFiles]);
}

function ensureNextest() {
  const result = spawnSync("cargo", ["nextest", "--version"], {
    stdio: "ignore",
    env: baseEnv,
  });
  if (result.error || result.status !== 0) {
    console.error(
      `cargo-nextest is required but was not found. Install it with:\n  cargo install --locked cargo-nextest --version ${NEXTEST_VERSION}`,
    );
    process.exit(result.status || 1);
  }
}

function hasDoctests(rootDir) {
  const stack = [rootDir];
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
      if (entry.isDirectory()) {
        stack.push(fullPath);
      } else if (entry.isFile() && entry.name.endsWith(".rs")) {
        const text = fs.readFileSync(fullPath, "utf8");
        if (DOCTEST_FENCE_RE.test(text)) {
          return true;
        }
      }
    }
  }
  return false;
}

function resolveTargetDir() {
  const configured = baseEnv.CARGO_TARGET_DIR;
  if (!configured) {
    return path.join(process.cwd(), "target");
  }
  return path.isAbsolute(configured)
    ? configured
    : path.resolve(process.cwd(), configured);
}

const targetDir = resolveTargetDir();
const exeExt = process.platform === "win32" ? ".exe" : "";

const runsLint = suite === undefined || suite === "lint";
const runsTests = suite === undefined || suite === "tests";
const runsTidyEarly = runsTests && (runsLint || mode === "--fast");

if (runsLint) {
  checkFormatting();
}

if (runsTidyEarly) {
  ensureNextest();
  // Tidy runs before Clippy so a size or baseline failure stops the check early.
  const tidyArgs = ["nextest", "run", "--workspace", "--locked", "--test", "tidy"];
  if (profile) {
    tidyArgs.push("--profile", profile);
  }
  cargo(...tidyArgs);
}

if (runsLint) {
  cargo("lint");
}

if (runsTests) {
  ensureNextest();
  run({}, process.execPath, ["--test", "scripts/measure.test.mjs", "scripts/clean-target.test.mjs"]);

  // Nextest builds zaino-daemon and fake-acp-agent via CARGO_BIN_EXE_* in the
  // same feature-unified test build, avoiding a separate non-dev `--bins` pass.
  const nextestEnv = {};
  if (mode !== "--fast") {
    if (baseEnv.ZAINO_DAEMON_BIN === undefined) {
      nextestEnv.ZAINO_DAEMON_BIN = path.join(targetDir, "debug", `zaino-daemon${exeExt}`);
    }
    if (baseEnv.ZAINO_FAKE_ACP_BIN === undefined) {
      nextestEnv.ZAINO_FAKE_ACP_BIN = path.join(targetDir, "debug", `fake-acp-agent${exeExt}`);
    }
  }

  const nextestArgs = ["nextest", "run", "--workspace", "--locked"];
  if (profile) {
    nextestArgs.push("--profile", profile);
  }
  if (mode === "--fast") {
    nextestArgs.push("--max-fail=5", "-E", FAST_FILTER);
  } else if (runsTidyEarly) {
    nextestArgs.push("--no-fail-fast", "-E", TIDY_FILTER);
  } else {
    nextestArgs.push("--no-fail-fast");
  }
  run(nextestEnv, "cargo", nextestArgs);

  const cratesDir = path.join(process.cwd(), "crates");
  if (hasDoctests(cratesDir)) {
    cargo("test", "--workspace", "--doc", "--locked");
  } else {
    console.log("Skipping cargo test --workspace --doc --locked: 0 doctest blocks found in crates/.");
  }
}

// "policy" needs cargo-deny, cargo-audit, cargo-llvm-cov and cargo-mutants.
if (mode === "--ci" && (suite === undefined || suite === "policy")) {
  cargo("deny", "--locked", "check");
  cargo("audit");
  // Linux floor. Other platforms may report other line counts.
  cargo("llvm-cov", "--locked", "-p", "zaino-protocol", "--summary-only", "--fail-under-lines", "82.96");
  // A mutation can leave parameters unused. Test the changed behavior anyway.
  // Keep mutants artifacts out of the main target/debug/incremental directory.
  const mutantsDir = path.join(targetDir, "mutants");
  run(
    {
      CARGO_BUILD_WARNINGS: "warn",
      CARGO_INCREMENTAL: "1",
      CARGO_TARGET_DIR: mutantsDir,
    },
    "cargo",
    ["mutants", "-p", "zaino-protocol", "-f", "harness_kind.rs", "-f", "bind.rs", "-C=--locked", "-o", mutantsDir],
  );
}
