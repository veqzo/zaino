import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  classifyMacWindowError,
  cpuResolutionMs,
  evaluateMeasurement,
  platformKey,
  snapshot,
  warmup,
  windowFailure,
  windowState,
} from "./measure-process.mjs";

test("CPU resolution is known for Linux, Windows and macOS", () => {
  assert.equal(cpuResolutionMs("win32"), 15.625);
  assert.equal(cpuResolutionMs("darwin"), 10);
  if (process.platform === "linux") {
    const ticks = Number(execFileSync("getconf", ["CLK_TCK"], { encoding: "utf8" }).trim());
    assert.equal(cpuResolutionMs("linux"), 1000 / ticks);
  }
});

test("a CPU value less than one step over budget is not a failure", () => {
  assert.deepEqual(evaluateMeasurement("idle.daemon.cpu_ms", 15, 10, 10), {
    measured: true,
    over: false,
    result: "pass",
  });
  assert.deepEqual(evaluateMeasurement("idle.daemon.cpu_ms", 5, 0, 10), {
    measured: true,
    over: false,
    result: "pass",
  });
});

test("a CPU value one full step over budget is a failure", () => {
  assert.deepEqual(evaluateMeasurement("idle.daemon.cpu_ms", 20, 10, 10), {
    measured: true,
    over: true,
    result: "over",
  });
});

test("non-CPU limits keep the strict comparison", () => {
  assert.equal(evaluateMeasurement("idle.daemon.rss_MiB", 13, 12, 10).over, true);
  assert.equal(evaluateMeasurement("idle.daemon.rss_MiB", 12, 12, 10).over, false);
});

test("window failures name the scenario and the reason", () => {
  assert.equal(
    windowFailure("idle.client", "shown", { state: "minimized" }),
    "idle.client: window is minimized",
  );
  assert.equal(
    windowFailure("idle.client", "shown", { state: "missing" }),
    "idle.client: window was not found",
  );
  assert.equal(
    windowFailure("idle.client", "shown", { state: "missing", reason: "window was not found within 10 s" }),
    "idle.client: window was not found within 10 s",
  );
  assert.equal(
    windowFailure("minimized.client", "minimized", { state: "shown" }),
    "minimized.client: window is not minimized",
  );
  assert.equal(windowFailure("idle.client", "shown", { state: "shown" }), null);
  assert.equal(windowFailure("minimized.client", "minimized", { state: "minimized" }), null);
});

test("macOS System Events permission errors give the setting to change", () => {
  const accessibility = classifyMacWindowError(
    "execution error: System Events got an error: osascript is not allowed assistive access. (-1719)",
  );
  assert.equal(accessibility?.permission, true);
  assert.match(accessibility.message, /System Settings/);
  assert.match(accessibility.message, /Privacy & Security/);
  assert.match(accessibility.message, /Accessibility/);

  const automation = classifyMacWindowError(
    "execution error: Not authorized to send Apple events to System Events. (-1743)",
  );
  assert.equal(automation?.permission, true);
  assert.match(automation.message, /Automation/);

  assert.equal(
    classifyMacWindowError("execution error: System Events got an error: Application isn't running. (-600)"),
    null,
  );
});

test("macOS windowState separates permission, minimized and missing states", () => {
  const denied = windowState(42, {
    platform: "darwin",
    run: () => {
      throw Object.assign(new Error("osascript failed"), {
        stderr: "execution error: System Events got an error: osascript is not allowed assistive access. (-1719)",
      });
    },
  });
  assert.equal(denied.state, "unavailable");
  assert.equal(denied.permission, true);
  assert.match(denied.message, /Accessibility/);

  const minimized = windowState(42, { platform: "darwin", run: () => "minimized" });
  assert.equal(minimized.state, "minimized");

  const missing = windowState(42, {
    platform: "darwin",
    run: () => {
      throw Object.assign(new Error("osascript failed"), {
        stderr: "execution error: System Events got an error: Can't get first process whose unix id is 42. (-1728)",
      });
    },
  });
  assert.equal(missing.state, "missing");
  assert.match(missing.reason, /Can't get first process/);
});

test("Windows windowState keeps minimized apart from shown", () => {
  for (const state of ["shown", "minimized", "missing"])
    assert.equal(windowState(7, { platform: "win32", run: () => state }).state, state);
});

test("Linux windowState separates shown, minimized and missing windows", () => {
  const shown = windowState(9, {
    platform: "linux",
    run: () => "1001\n",
  });
  assert.equal(shown.state, "shown");

  let calls = 0;
  const minimized = windowState(9, {
    platform: "linux",
    run: () => {
      calls++;
      if (calls === 1) throw Object.assign(new Error("no visible window"), { status: 1 });
      return "1001\n";
    },
  });
  assert.equal(minimized.state, "minimized");

  const missing = windowState(9, {
    platform: "linux",
    run: () => {
      throw Object.assign(new Error("no window"), { status: 1 });
    },
  });
  assert.equal(missing.state, "missing");
});

test("Windows PowerShell is warmed before queries with a startup timeout", () => {
  const calls = [];
  warmup({
    platform: "win32",
    run: (tool, args, options) => {
      calls.push({ tool, args, options });
      return "ok";
    },
  });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].tool, "powershell.exe");
  assert.ok(calls[0].options.timeout >= 30000);
  assert.match(calls[0].args.join(" "), /Get-CimInstance/);
});

test("warmup is a no-op on Linux and macOS", () => {
  let called = false;
  const run = () => {
    called = true;
  };
  warmup({ platform: "linux", run });
  warmup({ platform: "darwin", run });
  assert.equal(called, false);
});

test("platform keys include Windows and macOS desktops", () => {
  assert.equal(platformKey("win32", "x64", true), "win32-x64-desktop");
  assert.equal(platformKey("darwin", "arm64", true), "darwin-arm64-desktop");
  assert.equal(platformKey("linux", "x64", false), "linux-x64-headless");
  assert.equal(platformKey("linux", "x64", true), "linux-x64-desktop");
});

test(
  "warmup lets the first Windows snapshot finish",
  { skip: process.platform !== "win32" },
  () => {
    warmup();
    const value = snapshot(process.pid);
    assert.ok(Number.isFinite(value.cpu));
    assert.ok(Number.isFinite(value.rss));
  },
);
