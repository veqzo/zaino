import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";

import {
  buildNextestFilter,
  changedFilesFromGit,
  loadWorkspaceGraph,
  selectPlan,
} from "./select-tests.mjs";

const NEXTEST_VERSION = "0.9.154";
const FAST_FILTER = "kind(lib) | package(=zaino-protocol)";
const TIDY_FILTER = "not binary(tidy)";
const DOCTEST_FENCE_RE = /^[ \t]*\/\/[\/!][ \t]*```/m;
const SCRIPT_TESTS = [
  "scripts/measure.test.mjs",
  "scripts/clean-target.test.mjs",
  "scripts/select-tests.test.mjs",
];

const rawArgs = process.argv.slice(2);
let mode;
let suite;
let profile;
let changedOnly = false;
let baseRef = null;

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
  } else if (arg === "--changed") {
    changedOnly = true;
  } else if (arg.startsWith("--base=")) {
    baseRef = arg.slice("--base=".length);
  } else if (arg.startsWith("--profile=")) {
    profile = arg.slice("--profile=".length);
  } else {
    console.error(
      "Usage: node scripts/check.mjs [--ci|--worker|--fast] [--changed] [--base=<ref>] [lint|tests|policy] [--profile=<name>]",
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

function checkFormatting() {
  if (mode === "--ci" && !changedOnly) {
    cargo("fmt", "--all", "--check");
    return;
  }
  const changed = changedFilesFromGit({
    base: baseRef,
    includeWorkingTree: mode !== "--ci",
    env: baseEnv,
  });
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

let plan = null;
if (changedOnly) {
  const workspaceGraph = loadWorkspaceGraph(baseEnv);
  const changedFiles = changedFilesFromGit({
    base: baseRef,
    includeWorkingTree: mode !== "--ci",
    env: baseEnv,
  });
  plan = selectPlan({ changedFiles, workspaceGraph });
  console.log(
    `Selected checks (--changed): ${plan.reason} [full=${plan.fullWorkspace}, crates=${plan.crates.join(",") || "none"}, tidy=${plan.runTidy}, scripts=${plan.runScripts}]`,
  );
}

const runsLint = suite === undefined || suite === "lint";
const runsTests = suite === undefined || suite === "tests";
const shouldRunLint = runsLint && (!plan || plan.fullWorkspace || plan.runLint);
const shouldRunTidy = !plan || plan.fullWorkspace || plan.runTidy;
const runsTidyEarly = runsTests && shouldRunTidy && (runsLint || mode === "--fast");

if (shouldRunLint) {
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

if (shouldRunLint) {
  if (!plan || plan.fullWorkspace) {
    cargo("lint");
  } else if (plan.crates.length > 0) {
    cargo(
      "clippy",
      ...plan.crates.flatMap((crate) => ["-p", crate]),
      "--all-targets",
      "--all-features",
      "--locked",
      "--",
      "-D",
      "warnings",
    );
  }
} else if (runsLint && plan) {
  console.log(`Skipping lint: ${plan.reason}.`);
}

if (runsTests) {
  if (!plan || plan.fullWorkspace || plan.runScripts) {
    run({}, process.execPath, ["--test", ...SCRIPT_TESTS]);
  }

  const nextestFilter = plan
    ? buildNextestFilter(plan, { excludeTidy: runsTidyEarly })
    : runsTidyEarly
      ? TIDY_FILTER
      : null;

  const shouldRunNextest = !plan || plan.fullWorkspace || nextestFilter !== null;
  if (shouldRunNextest) {
    ensureNextest();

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

    const tidyOnly = plan && !plan.fullWorkspace && plan.crates.length === 0 && !plan.zainoIntegrationOnly && plan.runTidy;
    const nextestArgs = tidyOnly
      ? ["nextest", "run", "-p", "zaino-daemon", "--locked", "--test", "tidy"]
      : ["nextest", "run", "--workspace", "--locked"];
    if (profile) {
      nextestArgs.push("--profile", profile);
    }
    if (!tidyOnly) {
      if (mode === "--fast") {
        const combinedFilter = nextestFilter
          ? `(${nextestFilter}) & (${FAST_FILTER})`
          : FAST_FILTER;
        nextestArgs.push("--max-fail=5", "-E", combinedFilter);
      } else {
        nextestArgs.push("--no-fail-fast");
        if (nextestFilter) {
          nextestArgs.push("-E", nextestFilter);
        }
      }
    }
    run(nextestEnv, "cargo", nextestArgs);

    const cratesDir = path.join(process.cwd(), "crates");
    if (hasDoctests(cratesDir)) {
      cargo("test", "--workspace", "--doc", "--locked");
    } else {
      console.log("Skipping cargo test --workspace --doc --locked: 0 doctest blocks found in crates/.");
    }
  } else {
    console.log(`Skipping Rust tests: ${plan.reason}.`);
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
