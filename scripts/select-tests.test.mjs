import assert from "node:assert/strict";
import test from "node:test";

import { buildNextestFilter, selectPlan } from "./select-tests.mjs";

function graph() {
  return {
    members: [
      "zaino",
      "zaino-config",
      "zaino-daemon",
      "zaino-harness",
      "zaino-protocol",
      "zaino-relay",
    ],
    reverseDeps: new Map([
      ["zaino", new Set()],
      ["zaino-config", new Set(["zaino", "zaino-daemon", "zaino-harness"])],
      ["zaino-daemon", new Set()],
      ["zaino-harness", new Set(["zaino-daemon"])],
      ["zaino-protocol", new Set(["zaino", "zaino-daemon", "zaino-harness", "zaino-relay"])],
      ["zaino-relay", new Set(["zaino", "zaino-daemon"])],
    ]),
  };
}

test("docs-only changes skip Rust compilation and tests", () => {
  const plan = selectPlan({
    changedFiles: ["docs/design/DESIGN.md", "README.md", "AGENTS.md"],
    workspaceGraph: graph(),
  });
  assert.equal(plan.fullWorkspace, false);
  assert.deepEqual(plan.crates, []);
  assert.equal(plan.runTidy, false);
  assert.equal(plan.runScripts, false);
  assert.equal(plan.runLint, false);
  assert.equal(buildNextestFilter(plan), null);
});

test("ARCHITECTURE.md and Dockerfile run tidy only", () => {
  const plan = selectPlan({
    changedFiles: ["ARCHITECTURE.md", "Dockerfile"],
    workspaceGraph: graph(),
  });
  assert.equal(plan.fullWorkspace, false);
  assert.deepEqual(plan.crates, []);
  assert.equal(plan.runTidy, true);
  assert.equal(plan.runLint, false);
  assert.equal(buildNextestFilter(plan), "binary(tidy)");
  assert.equal(buildNextestFilter(plan, { excludeTidy: true }), null);
});

test("script changes run script tests without Rust crates", () => {
  const plan = selectPlan({
    changedFiles: ["scripts/measure.mjs"],
    workspaceGraph: graph(),
  });
  assert.equal(plan.fullWorkspace, false);
  assert.deepEqual(plan.crates, []);
  assert.equal(plan.runScripts, true);
  assert.equal(plan.runTidy, false);
  assert.equal(plan.runLint, false);
});

test("global manifest or check script changes trigger full workspace", () => {
  for (const file of [
    "Cargo.toml",
    "Cargo.lock",
    "clippy.toml",
    ".github/workflows/quality.yml",
    "scripts/check.mjs",
    "scripts/select-tests.mjs",
    "unknown-root-file.txt",
  ]) {
    const plan = selectPlan({
      changedFiles: [file],
      workspaceGraph: graph(),
    });
    assert.equal(plan.fullWorkspace, true, `expected full workspace for ${file}`);
    assert.equal(plan.crates.length, 6);
    assert.equal(plan.runTidy, true);
    assert.equal(plan.runScripts, true);
    assert.equal(plan.runLint, true);
  }
});

test("client-only changes select zaino and tidy without zaino-daemon", () => {
  const plan = selectPlan({
    changedFiles: ["crates/zaino/src/ui/shell.rs"],
    workspaceGraph: graph(),
  });
  assert.equal(plan.fullWorkspace, false);
  assert.deepEqual(plan.crates, ["zaino"]);
  assert.equal(plan.zainoIntegrationOnly, false);
  assert.equal(plan.runTidy, true);
  assert.equal(plan.runLint, true);
  assert.equal(buildNextestFilter(plan), "(package(=zaino) | binary(tidy))");
  assert.equal(
    buildNextestFilter(plan, { excludeTidy: true }),
    "package(=zaino) & not binary(tidy)",
  );
});

test("daemon-only changes select zaino-daemon plus zaino integration tests", () => {
  const plan = selectPlan({
    changedFiles: ["crates\\zaino-daemon\\src\\server.rs"],
    workspaceGraph: graph(),
  });
  assert.equal(plan.fullWorkspace, false);
  assert.deepEqual(plan.crates, ["zaino-daemon"]);
  assert.equal(plan.zainoIntegrationOnly, true);
  assert.equal(plan.runTidy, true);
  assert.equal(plan.runLint, true);
  assert.equal(
    buildNextestFilter(plan),
    "(package(=zaino-daemon) | (package(=zaino) & binary(integration)))",
  );
});

test("harness changes include zaino-daemon and zaino integration tests", () => {
  const plan = selectPlan({
    changedFiles: ["crates/zaino-harness/src/claude.rs"],
    workspaceGraph: graph(),
  });
  assert.equal(plan.fullWorkspace, false);
  assert.deepEqual(plan.crates, ["zaino-daemon", "zaino-harness"]);
  assert.equal(plan.zainoIntegrationOnly, true);
  assert.equal(plan.runTidy, true);
});

test("relay changes include relay, daemon, and client", () => {
  const plan = selectPlan({
    changedFiles: ["crates/zaino-relay/src/lib.rs"],
    workspaceGraph: graph(),
  });
  assert.equal(plan.fullWorkspace, false);
  assert.deepEqual(plan.crates, ["zaino", "zaino-daemon", "zaino-relay"]);
  assert.equal(plan.zainoIntegrationOnly, false);
  assert.equal(plan.runTidy, true);
});

test("protocol changes expand to all dependents", () => {
  const plan = selectPlan({
    changedFiles: ["crates/zaino-protocol/src/lib.rs"],
    workspaceGraph: graph(),
  });
  assert.deepEqual(plan.crates, [
    "zaino",
    "zaino-daemon",
    "zaino-harness",
    "zaino-protocol",
    "zaino-relay",
  ]);
  assert.equal(plan.zainoIntegrationOnly, false);
  assert.equal(plan.runTidy, true);
});
