import { spawnSync } from "node:child_process";

function cargo(...args) {
  const result = spawnSync("cargo", args, {
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
  if (result.status !== 0) {
    console.error(`cargo ${args.join(" ")} failed`);
    process.stderr.write(result.stdout ?? "");
    process.stderr.write(result.stderr ?? "");
    if (result.error) console.error(result.error.message);
    process.exit(result.status ?? 1);
  }
}

cargo("fmt", "--all", "--check");
cargo("lint");
// Keep the warm local run short. CI also runs the process and Git suites.
const selection = process.argv.includes("--ci")
  ? ["--no-fail-fast"]
  : ["--max-fail=5", "-E", "kind(lib) | package(=zaino-protocol) | test(/^tidy::/)"];
cargo("nextest", "run", "--workspace", "--locked", ...selection);
cargo("test", "--workspace", "--doc", "--locked");
