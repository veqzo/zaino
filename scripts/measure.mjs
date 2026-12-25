import { spawn, execFileSync } from "node:child_process";
import { once } from "node:events";
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { loadavg, tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline/promises";
import { setTimeout as wait } from "node:timers/promises";
import {
  cpuResolutionMs, evaluateMeasurement, platformKey, snapshot, warmup, windowFailure, windowState,
} from "./measure-process.mjs";

const windows = process.platform === "win32";
const desktop = process.platform !== "linux" || Boolean(process.env.DISPLAY || process.env.WAYLAND_DISPLAY);
const platform = platformKey(process.platform, process.arch, desktop);
const cpuStepMs = cpuResolutionMs();
const budgets = JSON.parse(readFileSync(new URL("./budgets.json", import.meta.url)))[platform] ?? {};
const cargo = args => execFileSync("cargo", args, { encoding: "utf8" });
const target = JSON.parse(cargo(["metadata", "--no-deps", "--format-version=1"])).target_directory;
for (const args of [["--workspace", "--bins"], ["-p", "zaino-daemon", "--example", "measure_rpc"]])
  execFileSync("cargo", ["build", "--release", "--locked", ...args], {stdio:"inherit"});
const binary = name => join(target, "release", name + (windows ? ".exe" : ""));
const daemon = binary("zaino-daemon");
const client = binary("zaino");
const probe = binary("examples/measure_rpc");
const fake = binary("fake-acp-agent");
const rows = {};
function record(key, value) {
  const budget = budgets[key];
  const {measured, over, result} = evaluateMeasurement(key, value, budget, cpuStepMs);
  if (over) process.exitCode = 1;
  rows[key] = {value: measured ? value : "not measured", budget: budget ?? "—", result};
}

function archives(home) {
  const events = Array.from({length:2000}, (_, i) => JSON.stringify({
    session_id:"SESSION", seq:i+1, timestamp_ms:i+1, event:{kind:"agent_message_chunk", text:"hello"},
  }) + "\n").join("");
  for (let i=0; i<300; i++) {
    const id = "archive-" + i;
    const dir = join(home, "data", "sessions", id);
    mkdirSync(dir, {recursive:true});
    writeFileSync(join(dir,"meta.json"), JSON.stringify({
      cwd:join(home,"repo"), supports_load_session:false,
      dto:{id, workspace_id:"fixture", harness:"agy", state:"idle", archived:true,
        latest_seq:2000, created_at_ms:1, updated_at_ms:2000},
    }));
    writeFileSync(join(dir,"events.jsonl"), events.replaceAll("SESSION", id));
  }
}

const abort = new AbortController();
for (const signal of ["SIGINT","SIGTERM"]) process.on(signal, () => abort.abort());
const pause = ms => wait(ms, undefined, {signal:abort.signal});
let windowProbe = true;
let permissionReported = false;

async function waitForWindow(pid, deadline) {
  let last = {state:"missing"};
  while (performance.now() < deadline) {
    last = windowState(pid);
    if (last.state === "shown" || last.state === "minimized" || last.state === "unavailable") return last;
    if (performance.now() < deadline) await pause(30);
  }
  return last.state === "missing" && last.reason
    ? last
    : {state:"missing", reason:"window was not found within 10 s"};
}

function reportWindowCheck(observation) {
  if (observation.permission) {
    windowProbe = false;
    if (!permissionReported) {
      console.error(observation.message);
      permissionReported = true;
    }
    return true;
  }
  return false;
}

async function sample(scenario, processes) {
  console.error(scenario, "load (1/5/15 min)", windows ? "unavailable" : loadavg());
  const before = processes.map(p => p && snapshot(p.pid));
  if (processes.some(Boolean)) await pause(7000);
  for (const [i, name] of ["daemon","client"].entries()) {
    const first = before[i];
    const last = first && snapshot(processes[i].pid);
    const counts = Object.entries(last?.switches ?? {});
    const switches = counts.reduce((total,[tid,n]) => total+n-(first.switches[tid] ?? 0),0);
    record(scenario+"."+name+".cpu_ms", last?.cpu - first?.cpu);
    record(scenario+"."+name+".rss_MiB", last && Math.ceil(last.rss));
    record(scenario+"."+name+".wakeups_proxy", counts.length ? switches : undefined);
    // macOS reports process switches only, so it has no thread count.
    record(scenario+"."+name+".threads", process.platform === "darwin" || !counts.length ? undefined : counts.length);
  }
}

async function stop(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const done = once(child, "exit");
  if (windows) {
    execFileSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], {stdio:"ignore", timeout:5000});
  } else {
    child.stdin.end();
    if (child.spawnfile === client) child.kill();
  }
  const timer = setTimeout(() => child.kill("SIGKILL"), 3000);
  try { await done; } finally { clearTimeout(timer); }
}

async function run(archived) {
  const listener = createServer();
  listener.listen(0,"127.0.0.1");
  await once(listener,"listening");
  const bind = "127.0.0.1:" + listener.address().port;
  listener.close();
  const home = mkdtempSync(join(tmpdir(),"zaino-measure-"));
  const env = {
    HOME:home, USERPROFILE:home, APPDATA:home, LOCALAPPDATA:home, TMPDIR:home, TMP:home, TEMP:home,
    ZAINO_HOME:home, ZAINO_CONFIG_DIR:join(home,"config"), ZAINO_STORE_DIR:join(home,".zaino"),
    ZAINO_CLIENT_CONFIG_DIR:join(home,"client"), ZAINO_DATA_DIR:join(home,"data"),
    ZAINO_WORKSPACE_ROOT:join(home,"workspaces"), ZAINO_BIND:bind, ZAINO_PARENT_WATCH:"1",
    ZAINO_DAEMON_BIN:daemon, XDG_CONFIG_HOME:home, XDG_CACHE_HOME:home, XDG_DATA_HOME:home,
  };
  for (const key of ["PATH","SystemRoot","ComSpec","PATHEXT","DISPLAY","XAUTHORITY","WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR","LD_LIBRARY_PATH","VK_DRIVER_FILES","LANG","RUST_LOG"])
    if (process.env[key]) env[key] = process.env[key];
  const options = {cwd:home,env,stdio:["pipe","ignore","ignore"]};
  const serverOptions = {...options, stdio:["pipe","ignore","inherit"]};
  const command = (file,...args) => execFileSync(file,args,{...options,timeout:15000});
  let server, app, input;
  try {
    command(daemon,"init","--machine","measure");
    command("git","init","repo");
    command("git","-C","repo","-c","user.name=Measure","-c","user.email=test@example.invalid","commit","--allow-empty","-m","fixture");
    appendFileSync(join(home,"config","daemon.toml"),
      `\n[programs.agy]\ncommand = ${JSON.stringify(fake)}\nargs = ["--record-launch", "launch.json", "--scenario", "hold_open"]\n`);
    const login = join(home,".gemini","antigravity-cli");
    mkdirSync(login,{recursive:true});
    writeFileSync(join(login,"antigravity-oauth-token"),"synthetic fixture",{mode:0o600});
    if (archived) archives(home);
    const label = archived ? "archives" : "idle";
    const start = performance.now();
    server = spawn(daemon,["serve"],serverOptions);
    while (!existsSync(join(home,"data","auth-token"))) {
      if (server.exitCode !== null || performance.now()-start>15000) throw Error("Daemon startup failed");
      await pause(5);
    }
    command(probe,"ready");
    record(label+".daemon.reply_ms",Math.ceil(performance.now()-start));
    if (archived) command(probe,"archives");
    if (desktop) {
      const launch = performance.now();
      app = spawn(client,[],options);
      let shown = false;
      if (windowProbe) {
        const observation = await waitForWindow(app.pid, launch + 10000);
        shown = observation.state === "shown";
        if (!shown) {
          if (!reportWindowCheck(observation))
            console.error(windowFailure(label + ".client.window_ms", "shown", observation));
        }
      }
      record(label+".client.window_ms",shown ? Math.ceil(performance.now()-launch) : undefined);
      input = createInterface({input:process.stdin,output:process.stderr});
      input.on("SIGINT", () => abort.abort());
    } else record(label+".client.window_ms");
    async function measure(name, instruction, expected = "shown") {
      if (app) {
        await input.question(instruction+" Press Enter, then return to the requested state within 2 s. ",{signal:abort.signal});
        await pause(2000);
        if (windowProbe) {
          const observation = windowState(app.pid);
          const failure = windowFailure(name + ".client", expected, observation);
          if (failure && !reportWindowCheck(observation)) {
            console.error(failure);
            await sample(name,[server]);
            return;
          }
        }
      } else {
        await sample(name,[server]);
        return;
      }
      await sample(name,[server,app]);
    }
    await measure(label,"Leave the Client idle.");
    if (archived) return;
    if (app) await measure("minimized","Minimize the Client.","minimized");
    else await sample("minimized",[]);
    command(probe,"turn");
    if (app) {
      await measure("turn","Restore the Client and open Measure.");
      await measure("composer","Stop the turn and focus the composer.");
      await measure("lineups","Open Lineups.");
    } else {
      await sample("turn",[server]);
      await sample("composer",[]);
      await sample("lineups",[]);
    }
  } finally {
    input?.close();
    try { await stop(app); } finally {
      await stop(server);
      rmSync(home,{recursive:true,force:true,maxRetries:5});
    }
  }
}

console.error(platform);
console.error(`CPU resolution: ${cpuStepMs} ms`);
record("daemon.bytes",statSync(daemon).size);
record("client.bytes",statSync(client).size);
if (windows) console.error("Warming PowerShell");
warmup();
await run(false);
await run(true);
console.table(rows);
if (process.argv.includes("--json"))
  console.log(JSON.stringify({[platform]:Object.fromEntries(Object.entries(rows)
    .filter(([,row]) => Number.isFinite(row.value)).map(([key,row]) => [key,row.value]))},null,2));
