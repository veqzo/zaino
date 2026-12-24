import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync } from "node:fs";

const run = (tool, args) => execFileSync(tool, args, {
  encoding: "utf8", timeout: 4000, stdio: ["ignore", "pipe", "ignore"],
}).trim();
const powershell = code => run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", code]);
const read = path => readFileSync(path, "utf8");
const ticks = process.platform === "linux" ? Number(run("getconf", ["CLK_TCK"])) : null;

export function snapshot(pid) {
  if (process.platform === "linux") {
    const dir = `/proc/${pid}`;
    const stat = read(dir + "/stat").split(") ").at(-1).split(" ");
    const cpu = (Number(stat[11]) + Number(stat[12])) * 1000 / ticks;
    const rss = Number(read(dir + "/status").match(/VmRSS:\s+(\d+)/)?.[1]) / 1024;
    const switches = {};
    for (const tid of readdirSync(dir + "/task")) {
      try {
        const status = read(`${dir}/task/${tid}/status`);
        switches[tid] = Number(status.match(/^voluntary_ctxt_switches:\s+(\d+)/m)?.[1]);
      } catch (error) {
        if (error.code !== "ENOENT") throw error;
      }
    }
    return {cpu, rss, switches};
  }
  if (process.platform === "win32") {
    return JSON.parse(powershell(`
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
  return {cpu, rss: Number(kb) / 1024, switches};
}

export function visible(pid) {
  if (process.platform === "win32")
    return Number(powershell(`(Get-Process -Id ${pid}).MainWindowHandle.ToInt64()`)) > 0;
  if (process.platform === "darwin")
    return run("osascript", ["-e", `tell application "System Events" to count windows of first process whose unix id is ${pid}`]) > 0;
  try {
    return Boolean(run("xdotool", ["search", "--onlyvisible", "--pid", String(pid)]));
  } catch (error) {
    if (error.status === 1) return false;
    throw error;
  }
}
