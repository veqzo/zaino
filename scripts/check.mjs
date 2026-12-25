import { spawnSync } from "node:child_process";

function run(env, command, args) {
  const result = spawnSync(command, args, {
    stdio: "inherit",
    env: { ...process.env, ...env },
  });
  if (result.status !== 0) {
    console.error(`${command} ${args.join(" ")} failed`);
    if (result.error) console.error(result.error.message);
    process.exit(result.status ?? 1);
  }
}

const cargo = (...args) => run({}, "cargo", args);

// The suites were CI jobs. Bare --ci runs all of them on this machine.
// "policy" needs cargo-deny, cargo-audit, cargo-llvm-cov and cargo-mutants.
const [mode, suite] = process.argv.slice(2);
if (suite === undefined || suite === "lint") {
  cargo("fmt", "--all", "--check");
  cargo("lint");
}
// Keep the warm local run short. --ci also runs the process and Git suites.
if (suite === undefined || suite === "tests") {
  run({}, process.execPath, ["--test", "scripts/measure.test.mjs"]);
  const selection = mode === "--ci"
    ? ["--no-fail-fast"]
    : ["--max-fail=5", "-E", "kind(lib) | package(=zaino-protocol) | test(/^tidy::/)"];
  cargo("nextest", "run", "--workspace", "--locked", ...selection);
  cargo("test", "--workspace", "--doc", "--locked");
}
if (mode === "--ci" && (suite === undefined || suite === "policy")) {
  cargo("deny", "--locked", "check");
  cargo("audit");
  // Linux floor. Other platforms may report other line counts.
  cargo("llvm-cov", "--locked", "-p", "zaino-protocol", "--summary-only", "--fail-under-lines", "82.96");
  // A mutation can leave parameters unused. Test the changed behavior anyway.
  run(
    { CARGO_BUILD_WARNINGS: "warn", CARGO_INCREMENTAL: "1" },
    "cargo",
    ["mutants", "-p", "zaino-protocol", "-f", "harness_kind.rs", "-f", "bind.rs", "-C=--locked", "-o", "target"],
  );
}
