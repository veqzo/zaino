import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { cleanTarget } from "./clean-target.mjs";

function makeFixture() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "zaino-clean-target-"));
  return root;
}

function writeFile(filePath, content = "x".repeat(128)) {
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  fs.writeFileSync(filePath, content);
}

test("dry-run reports known generated folders without deleting them", () => {
  const root = makeFixture();
  try {
    writeFile(path.join(root, "target/mutants/a.bin"));
    writeFile(path.join(root, "target/llvm-cov-target/b.bin"));
    writeFile(path.join(root, "target/tmp/c.bin"));
    writeFile(path.join(root, "target/debug/incremental/inc.bin"));
    writeFile(path.join(root, "target/custom-dir/keep.bin"));

    const logs = [];
    const result = cleanTarget({
      checkoutRoot: root,
      apply: false,
      cargoIncremental: "0",
      includeWorktrees: false,
      log: (m) => logs.push(m),
    });

    assert.equal(result.removed.length, 0);
    assert.ok(fs.existsSync(path.join(root, "target/mutants/a.bin")));
    assert.ok(fs.existsSync(path.join(root, "target/llvm-cov-target/b.bin")));
    assert.ok(fs.existsSync(path.join(root, "target/tmp/c.bin")));
    assert.ok(fs.existsSync(path.join(root, "target/debug/incremental/inc.bin")));
    assert.ok(fs.existsSync(path.join(root, "target/custom-dir/keep.bin")));
    assert.ok(logs.some((l) => l.includes("Dry run only")));
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("--apply removes only known generated folders and respects CARGO_INCREMENTAL", () => {
  const root = makeFixture();
  try {
    writeFile(path.join(root, "target/mutants/a.bin"));
    writeFile(path.join(root, "target/llvm-cov-target/b.bin"));
    writeFile(path.join(root, "target/tmp/c.bin"));
    writeFile(path.join(root, "target/debug/incremental/inc.bin"));
    writeFile(path.join(root, "target/debug/deps/keep.rlib"));
    writeFile(path.join(root, "target/debug/build/keep.out"));
    writeFile(path.join(root, "target/custom-dir/keep.bin"));

    cleanTarget({
      checkoutRoot: root,
      apply: true,
      cargoIncremental: "1",
      includeWorktrees: false,
      log: () => {},
    });

    assert.equal(fs.existsSync(path.join(root, "target/mutants")), false);
    assert.equal(fs.existsSync(path.join(root, "target/llvm-cov-target")), false);
    assert.equal(fs.existsSync(path.join(root, "target/tmp")), false);
    assert.equal(fs.existsSync(path.join(root, "target/debug/incremental/inc.bin")), true);
    assert.equal(fs.existsSync(path.join(root, "target/debug/deps/keep.rlib")), true);
    assert.equal(fs.existsSync(path.join(root, "target/debug/build/keep.out")), true);
    assert.equal(fs.existsSync(path.join(root, "target/custom-dir/keep.bin")), true);

    cleanTarget({
      checkoutRoot: root,
      apply: true,
      cargoIncremental: "0",
      includeWorktrees: false,
      log: () => {},
    });

    assert.equal(fs.existsSync(path.join(root, "target/debug/incremental")), false);
    assert.equal(fs.existsSync(path.join(root, "target/debug/deps/keep.rlib")), true);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("skips symlinked generated directory and never follows it", () => {
  const root = makeFixture();
  const outside = makeFixture();
  try {
    writeFile(path.join(outside, "secret.txt"), "do not delete");
    fs.mkdirSync(path.join(root, "target"), { recursive: true });
    const linkPath = path.join(root, "target/mutants");
    fs.symlinkSync(outside, linkPath, process.platform === "win32" ? "junction" : "dir");

    const result = cleanTarget({
      checkoutRoot: root,
      apply: true,
      cargoIncremental: "0",
      includeWorktrees: false,
      log: () => {},
    });

    assert.equal(result.removed.length, 0);
    assert.ok(result.skipped.some((s) => s.label === "mutants"));
    assert.equal(fs.existsSync(path.join(outside, "secret.txt")), true);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
    fs.rmSync(outside, { recursive: true, force: true });
  }
});

test("refuses when target itself is a symlink", () => {
  const root = makeFixture();
  const outside = makeFixture();
  try {
    writeFile(path.join(outside, "mutants/a.bin"));
    fs.symlinkSync(outside, path.join(root, "target"), process.platform === "win32" ? "junction" : "dir");

    assert.throws(
      () =>
        cleanTarget({
          checkoutRoot: root,
          apply: true,
          cargoIncremental: "0",
          includeWorktrees: false,
          log: () => {},
        }),
      /Refusing to inspect/,
    );
    assert.equal(fs.existsSync(path.join(outside, "mutants/a.bin")), true);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
    fs.rmSync(outside, { recursive: true, force: true });
  }
});
