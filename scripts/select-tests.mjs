import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const TIDY_ROOT_FILES = new Set([
  "ARCHITECTURE.md",
  "Dockerfile",
  ".dockerignore",
  "compose.example.yaml",
]);

const FULL_WORKSPACE_ROOT_FILES = new Set([
  "Cargo.toml",
  "Cargo.lock",
  "clippy.toml",
  "rustfmt.toml",
  "deny.toml",
  "rust-toolchain.toml",
  "scripts/check.mjs",
  "scripts/select-tests.mjs",
]);

const FULL_WORKSPACE_PREFIXES = [".cargo/", ".config/", ".github/"];

const DOC_ONLY_ROOT_FILES = new Set([
  "README.md",
  "AGENTS.md",
  "CHANGELOG.md",
  "LICENSE",
  "LICENSE-APACHE",
  "LICENSE-MIT",
  ".gitignore",
  ".editorconfig",
]);

function normalizePath(filePath) {
  return filePath.replace(/\\/g, "/").replace(/^\.\//, "");
}

function isDocOnly(filePath) {
  if (filePath.startsWith("docs/")) {
    return true;
  }
  if (DOC_ONLY_ROOT_FILES.has(filePath)) {
    return true;
  }
  if (!filePath.includes("/") && filePath.endsWith(".md") && filePath !== "ARCHITECTURE.md") {
    return true;
  }
  return false;
}

function isFullWorkspaceFile(filePath) {
  if (FULL_WORKSPACE_ROOT_FILES.has(filePath)) {
    return true;
  }
  return FULL_WORKSPACE_PREFIXES.some((prefix) => filePath.startsWith(prefix));
}

export function loadWorkspaceGraph(env = process.env) {
  const result = spawnSync(
    "cargo",
    ["metadata", "--no-deps", "--format-version", "1", "--offline", "--locked"],
    {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
      env,
    },
  );
  if (result.error || result.status !== 0) {
    throw new Error(
      `cargo metadata failed: ${result.stderr || result.error?.message || result.status}`,
    );
  }
  const metadata = JSON.parse(result.stdout);
  const memberNames = new Set(metadata.packages.map((pkg) => pkg.name));
  const reverseDeps = new Map();
  for (const name of memberNames) {
    reverseDeps.set(name, new Set());
  }
  for (const pkg of metadata.packages) {
    for (const dep of pkg.dependencies) {
      if (memberNames.has(dep.name) && dep.name !== pkg.name) {
        reverseDeps.get(dep.name).add(pkg.name);
      }
    }
  }
  return {
    members: [...memberNames].sort(),
    reverseDeps,
  };
}

export function selectPlan({ changedFiles, workspaceGraph }) {
  const allMembers = [...workspaceGraph.members].sort();
  if (!changedFiles) {
    return {
      fullWorkspace: true,
      crates: allMembers,
      zainoIntegrationOnly: false,
      runTidy: true,
      runScripts: true,
      runLint: true,
      reason: "could not determine changed files",
    };
  }

  const normalized = [...new Set(changedFiles.map(normalizePath).filter(Boolean))];
  if (normalized.length === 0) {
    return {
      fullWorkspace: false,
      crates: [],
      zainoIntegrationOnly: false,
      runTidy: false,
      runScripts: false,
      runLint: false,
      reason: "no changed files",
    };
  }

  const memberSet = new Set(allMembers);
  const directCrates = new Set();
  let runTidy = false;
  let runScripts = false;
  let runLint = false;

  for (const file of normalized) {
    if (isFullWorkspaceFile(file)) {
      return {
        fullWorkspace: true,
        crates: allMembers,
        zainoIntegrationOnly: false,
        runTidy: true,
        runScripts: true,
        runLint: true,
        reason: `global config or check script changed (${file})`,
      };
    }

    if (TIDY_ROOT_FILES.has(file)) {
      runTidy = true;
      continue;
    }

    if (isDocOnly(file)) {
      continue;
    }

    if (file.startsWith("scripts/")) {
      runScripts = true;
      continue;
    }

    if (file.startsWith("crates/")) {
      const parts = file.split("/");
      const crateName = parts[1];
      if (!memberSet.has(crateName)) {
        return {
          fullWorkspace: true,
          crates: allMembers,
          zainoIntegrationOnly: false,
          runTidy: true,
          runScripts: true,
          runLint: true,
          reason: `unrecognized crate path (${file})`,
        };
      }
      directCrates.add(crateName);
      runLint = true;
      if (
        file.endsWith(".rs") ||
        file.endsWith("Cargo.toml") ||
        file.endsWith("clippy.toml") ||
        file.endsWith("tidy_size_baseline.toml")
      ) {
        runTidy = true;
      }
      continue;
    }

    return {
      fullWorkspace: true,
      crates: allMembers,
      zainoIntegrationOnly: false,
      runTidy: true,
      runScripts: true,
      runLint: true,
      reason: `unclassified root file changed (${file})`,
    };
  }

  const affected = new Set(directCrates);
  const queue = [...directCrates];
  while (queue.length > 0) {
    const current = queue.pop();
    const dependents = workspaceGraph.reverseDeps.get(current);
    if (!dependents) {
      continue;
    }
    for (const dependent of dependents) {
      if (!affected.has(dependent)) {
        affected.add(dependent);
        queue.push(dependent);
      }
    }
  }

  const crates = [...affected].sort();
  // crates/zaino/tests/integration/ spawns the real zaino-daemon binary, which is
  // not a Cargo dependency. Keep those integration tests in scope whenever
  // zaino-daemon is affected without running zaino's GPUI lib unit tests.
  const zainoIntegrationOnly = affected.has("zaino-daemon") && !affected.has("zaino");
  const fullWorkspace = crates.length === allMembers.length && runScripts && runTidy;

  const reasons = [];
  if (directCrates.size > 0) {
    reasons.push(`crates: ${[...directCrates].sort().join(", ")}`);
  }
  if (runScripts) {
    reasons.push("scripts");
  }
  if (runTidy && directCrates.size === 0) {
    reasons.push("tidy inputs");
  }
  if (reasons.length === 0) {
    reasons.push("docs only");
  }

  return {
    fullWorkspace,
    crates,
    zainoIntegrationOnly,
    runTidy,
    runScripts,
    runLint,
    reason: reasons.join(" + "),
  };
}

export function buildNextestFilter(plan, { excludeTidy = false } = {}) {
  if (plan.fullWorkspace) {
    return excludeTidy ? "not binary(tidy)" : null;
  }
  const terms = plan.crates.map((name) => `package(=${name})`);
  if (plan.zainoIntegrationOnly) {
    terms.push("(package(=zaino) & binary(integration))");
  }
  if (plan.runTidy && !plan.crates.includes("zaino-daemon") && !excludeTidy) {
    terms.push("binary(tidy)");
  }
  if (terms.length === 0) {
    return null;
  }
  const joined = terms.length === 1 ? terms[0] : `(${terms.join(" | ")})`;
  if (excludeTidy) {
    return `${joined} & not binary(tidy)`;
  }
  return joined;
}

function gitLines(args, env = process.env) {
  const result = spawnSync("git", args, {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "ignore"],
    env,
  });
  if (result.error || result.status !== 0) {
    return null;
  }
  return result.stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

export function changedFilesFromGit({
  base = null,
  includeWorkingTree = true,
  env = process.env,
} = {}) {
  let diffFiles = null;
  if (base) {
    diffFiles =
      gitLines(["diff", "--name-only", `${base}...HEAD`], env) ??
      gitLines(["diff", "--name-only", base, "HEAD"], env);
  } else {
    let resolvedBase = null;
    for (const ref of ["origin/main", "main"]) {
      const out = gitLines(["merge-base", "HEAD", ref], env);
      if (out && out.length > 0) {
        resolvedBase = out[0];
        break;
      }
    }
    if (resolvedBase) {
      diffFiles = gitLines(["diff", "--name-only", `${resolvedBase}...HEAD`], env);
    }
  }
  if (diffFiles === null) {
    return null;
  }
  if (!includeWorkingTree) {
    return [...new Set(diffFiles)];
  }
  const workingTree = [
    gitLines(["diff", "--name-only"], env),
    gitLines(["diff", "--cached", "--name-only"], env),
    gitLines(["ls-files", "--others", "--exclude-standard"], env),
  ];
  if (workingTree.some((set) => set === null)) {
    return null;
  }
  return [...new Set([...diffFiles, ...workingTree.flat()])];
}

const isMain = process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1];
if (isMain) {
  let base = null;
  let includeWorkingTree = true;
  for (const arg of process.argv.slice(2)) {
    if (arg.startsWith("--base=")) {
      base = arg.slice("--base=".length);
    } else if (arg === "--committed-only") {
      includeWorkingTree = false;
    } else if (arg !== "--json") {
      console.error(
        "Usage: node scripts/select-tests.mjs [--base=<ref>] [--committed-only] [--json]",
      );
      process.exit(1);
    }
  }
  const workspaceGraph = loadWorkspaceGraph();
  const changedFiles = changedFilesFromGit({ base, includeWorkingTree });
  const plan = selectPlan({ changedFiles, workspaceGraph });
  console.log(JSON.stringify(plan, null, 2));
}
