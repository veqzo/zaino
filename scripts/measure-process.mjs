import { spawnSync } from "node:child_process";
import { readFileSync, readdirSync } from "node:fs";

const QUERY_TIMEOUT_MS = 15000;
const STARTUP_TIMEOUT_MS = 60000;

function run(tool, args, { timeout = QUERY_TIMEOUT_MS } = {}) {
  const result = spawnSync(tool, args, {
    encoding: "utf8", timeout, stdio: ["ignore", "pipe", "pipe"], windowsHide: true,
  });
  if (result.error) {
    const error = new Error(`${tool} failed: ${result.error.message}`);
    error.code = result.error.code;
    throw error;
  }
  if (result.status !== 0) {
    const output = (result.stderr || result.stdout || "").trim();
    const error = new Error(`${tool} failed with status ${result.status}${output ? `: ${output}` : ""}`);
    error.status = result.status;
    error.stdout = result.stdout;
    error.stderr = result.stderr;
    throw error;
  }
  return (result.stdout || "").trim();
}

let linuxTicks;
function clkTck() {
  if (linuxTicks === undefined) linuxTicks = Number(run("getconf", ["CLK_TCK"]));
  return linuxTicks;
}

export function cpuResolutionMs(platform = process.platform) {
  if (platform === "win32") return 1000 / 64;
  if (platform === "darwin") return 10;
  if (platform === "linux") return 1000 / clkTck();
  throw new Error(`Unsupported platform: ${platform}`);
}

export function platformKey(platform = process.platform, arch = process.arch, desktop = platform !== "linux") {
  return `${platform}-${arch}-${desktop ? "desktop" : "headless"}`;
}

export function evaluateMeasurement(key, value, budget, cpuStepMs = 0) {
  const measured = Number.isFinite(value) && value >= 0;
  const step = key.endsWith(".cpu_ms") ? cpuStepMs : 0;
  const over = measured && Number.isFinite(budget) && value > budget
    && value - budget >= step - 1e-9;
  return {
    measured, over,
    result: !measured ? "not measured" : over ? "over" : budget == null ? "no budget" : "pass",
  };
}

const WINDOWS_WINDOW_TYPE = `Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class ZainoMeasureWindow {
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
}
"@`;

const WINDOWS_WARMUP = `
$ErrorActionPreference = 'Stop'
$p = Get-Process -Id $PID
Get-CimInstance Win32_PerfRawData_PerfProc_Thread -Filter "IDProcess=$PID" |
  Select-Object -First 1 | Out-Null
${WINDOWS_WINDOW_TYPE}
[ZainoMeasureWindow]::IsIconic($p.MainWindowHandle) | Out-Null
[ZainoMeasureWindow]::IsWindowVisible($p.MainWindowHandle) | Out-Null
'ok'`;

const POWERSHELL_ARGS = ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"];

function powershell(code, options) {
  return run("powershell.exe", [...POWERSHELL_ARGS, code], options);
}

export function warmup({ platform = process.platform, run: invoke = run } = {}) {
  if (platform !== "win32") return;
  invoke("powershell.exe", [...POWERSHELL_ARGS, WINDOWS_WARMUP], { timeout: STARTUP_TIMEOUT_MS });
}

export function snapshot(pid) {
  if (process.platform === "linux") {
    const dir = `/proc/${pid}`;
    const stat = readFileSync(`${dir}/stat`, "utf8").split(") ").at(-1).split(" ");
    const cpu = (Number(stat[11]) + Number(stat[12])) * 1000 / clkTck();
    const rss = Number(readFileSync(`${dir}/status`, "utf8").match(/VmRSS:\s+(\d+)/)?.[1]) / 1024;
    const switches = {};
    for (const tid of readdirSync(`${dir}/task`)) {
      try {
        const status = readFileSync(`${dir}/task/${tid}/status`, "utf8");
        switches[tid] = Number(status.match(/^voluntary_ctxt_switches:\s+(\d+)/m)?.[1]);
      } catch (error) {
        if (error.code !== "ENOENT") throw error;
      }
    }
    return { cpu, rss, switches };
  }
  if (process.platform === "win32") {
    return JSON.parse(powershell(`
      $ErrorActionPreference = 'Stop'
      $p = Get-Process -Id ${pid}
      $counts = @{}
      Get-CimInstance Win32_PerfRawData_PerfProc_Thread -Filter "IDProcess=${pid}" |
        ForEach-Object { $counts[[string]$_.IDThread] = [double]$_.ContextSwitchesPersec }
      @{cpu=$p.TotalProcessorTime.TotalMilliseconds; rss=$p.WorkingSet64/1MB; switches=$counts} |
        ConvertTo-Json -Compress`));
  }
  const [time, kb] = run("ps", ["-p", String(pid), "-o", "time=,rss="]).split(/\s+/);
  const cpu = time.split(":").reduce((seconds, part) => seconds * 60 + Number(part), 0) * 1000;
  let switches = {};
  try {
    const count = run("top", ["-l", "1", "-pid", String(pid), "-stats", "pid,csw"])
      .match(new RegExp(`^\\s*${pid}\\s+(\\d+)\\s*$`, "m"));
    if (count) switches[pid] = Number(count[1]);
  } catch { /* Restricted task counters. */ }
  return { cpu, rss: Number(kb) / 1024, switches };
}

export function classifyMacWindowError(text) {
  const value = String(text ?? "");
  if (/not allowed assistive access|-1719\b/i.test(value)) {
    return {
      permission: true,
      setting: "Accessibility",
      message: "System Events permission is missing. Open System Settings → Privacy & Security → Accessibility, allow the terminal that runs this script, then run it again.",
    };
  }
  if (/not authorized to send apple events|-1743\b/i.test(value)) {
    return {
      permission: true,
      setting: "Automation",
      message: "System Events permission is missing. Open System Settings → Privacy & Security → Automation and allow the terminal that runs this script to control System Events, then run it again.",
    };
  }
  return null;
}

function parseWindowState(output) {
  const state = String(output ?? "").trim().split(/\r?\n/).at(-1).trim();
  if (state === "shown" || state === "minimized" || state === "missing") return { state };
  return { state: "missing", reason: `unexpected window probe output: ${state || "empty"}` };
}

function summarize(text) {
  return String(text ?? "").trim().split(/\r?\n/).filter(Boolean).at(-1) || "window probe failed";
}

function windowsWindowScript(pid) {
  return `
$ErrorActionPreference = 'Stop'
$p = Get-Process -Id ${pid} -ErrorAction SilentlyContinue
if ($null -eq $p -or $p.MainWindowHandle.ToInt64() -eq 0) {
  'missing'
} else {
  ${WINDOWS_WINDOW_TYPE}
  $h = $p.MainWindowHandle
  if ([ZainoMeasureWindow]::IsIconic($h)) { 'minimized' }
  elseif ([ZainoMeasureWindow]::IsWindowVisible($h)) { 'shown' }
  else { 'missing' }
}`;
}

function macWindowScript(pid) {
  return `tell application "System Events"
  set p to first process whose unix id is ${pid}
  set ws to windows of p
  if (count of ws) is 0 then return "missing"
  set w to item 1 of ws
  try
    if value of attribute "AXMinimized" of w is true then return "minimized"
  on error
  end try
  if visible of p is false then return "missing"
  return "shown"
end tell`;
}

export function windowState(pid, { platform = process.platform, run: invoke = run } = {}) {
  if (platform === "win32") {
    let output;
    try {
      output = invoke("powershell.exe", [...POWERSHELL_ARGS, windowsWindowScript(pid)]);
    } catch (error) {
      return { state: "unavailable", reason: `PowerShell window query failed: ${error.message}` };
    }
    return parseWindowState(output);
  }
  if (platform === "darwin") {
    let output;
    try {
      output = invoke("osascript", ["-e", macWindowScript(pid)]);
    } catch (error) {
      const text = [error.stderr, error.message].filter(Boolean).join(" ").trim();
      const denied = classifyMacWindowError(text);
      if (denied) return { state: "unavailable", ...denied, reason: denied.message };
      return { state: "missing", reason: summarize(text) };
    }
    return parseWindowState(output);
  }
  if (platform === "linux") {
    let visible;
    try {
      visible = invoke("xdotool", ["search", "--onlyvisible", "--pid", String(pid)]);
    } catch (error) {
      if (error.status !== 1)
        return { state: "unavailable", reason: `xdotool window query failed: ${error.message}` };
      visible = "";
    }
    if (visible) return { state: "shown" };
    try {
      const all = invoke("xdotool", ["search", "--pid", String(pid)]);
      return all ? { state: "minimized" } : { state: "missing" };
    } catch (error) {
      if (error.status === 1) return { state: "missing" };
      return { state: "unavailable", reason: `xdotool window query failed: ${error.message}` };
    }
  }
  return { state: "unavailable", reason: `unsupported platform: ${platform}` };
}

export function windowFailure(scenario, expected, observation) {
  if (!observation) return `${scenario}: window state is unavailable`;
  if (observation.state === "unavailable")
    return `${scenario}: ${observation.reason ?? observation.message ?? "window state is unavailable"}`;
  if (observation.state === "missing")
    return `${scenario}: ${observation.reason ?? "window was not found"}`;
  if (expected === "shown") {
    if (observation.state === "shown") return null;
    if (observation.state === "minimized") return `${scenario}: window is minimized`;
  }
  if (expected === "minimized") {
    if (observation.state === "minimized") return null;
    if (observation.state === "shown") return `${scenario}: window is not minimized`;
  }
  return `${scenario}: unexpected window state ${observation.state}`;
}
