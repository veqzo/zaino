# Zaino

An agentic development environment that runs and orchestrates several coding agents, and manages their configuration across agents and **Machines**.

## Language

**ADE**:
Agentic development environment. The product: an app that runs and orchestrates several **Harnesses**.
_Avoid_: harness, IDE, agent app

**Harness**:
An external coding agent program that runs the model loop, for example Claude Code, Codex CLI, OpenCode or agy. The **ADE** drives Harnesses; it does not contain one.
_Avoid_: provider, model, agent runtime

**Daemon**:
The headless process of the **ADE** that drives **Harnesses** and owns their state. It can run on a remote machine.
_Avoid_: backend, server, host

**Client**:
The desktop app of the **ADE** that connects to one or more **Daemons**.
_Avoid_: frontend, UI, app

**Bridge**:
The process that connects a **Client** to a remote **Daemon** over SSH.
_Avoid_: tunnel, proxy

**Relay**:
A server that forwards end-to-end encrypted frames between an outbound-connecting **Daemon** and paired **Clients** when SSH is not used.
_Avoid_: bridge, tunnel, proxy

**Workspace**:
A directory on a **Daemon**, a git repository or a git worktree, in which **Sessions** run.
_Avoid_: project, repo, folder

**Session**:
One conversation between the user and a **Harness** in a **Workspace**. It has one **Role**.
_Avoid_: agent, chat, thread

**Message composer**:
The part of the **Client** where the user writes, edits and sends a message to the **Harness** in a **Session**.
_Avoid_: prompt box, chat input

**Rich View**:
An interactive picture, for example a graph, a table or a set of numbers, that a **Harness** adds to its message in a **Session** as data and the **Client** draws. It is not Markdown.
_Avoid_: artifact, widget, canvas, rich text

**Sub-agent**:
Work that a **Harness** starts on its own inside one **Session**, for example through the Claude Code Agent tool. The **Daemon** does not drive it, so it is not a **Session**.
_Avoid_: child session, worker, subagent

**Ticket**:
An issue in an issue tracker that a **Session** works on. A Ticket without a parent is a Ticket without a **Spec**.
_Avoid_: issue, task, work item

**Spec**:
A parent **Ticket** that defines a feature and owns other **Tickets**.
_Avoid_: epic, parent issue

**Ticket binding**:
The link between a **Session** and the **Ticket** it works on now. A Session has one Ticket binding or none. The Ticket can be a **Spec**.
_Avoid_: assignment, attachment, issue link

**Step**:
The item of a **Session**'s or **Sub-agent**'s plan that the **Harness** marks as in progress.
_Avoid_: task, todo, action

**Session state**:
What a **Session** does now, from the **Daemon**'s view: needs you, running, waiting for reply, error or idle.
_Avoid_: status, phase

**Session Progress**:
The **Client** feature that shows what a **Session** is working on. It shows the current **Step** or the **Session** state when available, along with the linked **Ticket** if there is one.
_Avoid_: Ticket and Step progress

**Agent config**:
The files that shape how a **Harness** behaves: skills, rules files (CLAUDE.md, AGENTS.md, GEMINI.md), MCP server configs and command permission policies.
_Avoid_: coding configs, settings, dotfiles

**Guard**:
A permission policy or hook from the **Store** that checks or blocks a **Harness** action. Define it once and apply it in each **Session** in the native form for its **Harness**.

**Skill package**:
A set of skills installed from a git repository. Local patches and license notices stay in place when the package is updated.
_Avoid_: plugin, bundle, skill pack

**Drift**:
A difference between the native **Agent config** files of a **Harness** and the files that the **ADE** generated for it, for example after a hand edit.
_Avoid_: out of sync, mismatch

**Store**:
The folder in which a **Daemon** keeps **Agent config** in Zaino's own format (`~/.zaino`). git syncs it between **Machines**. The generator writes the native files from it.
_Avoid_: repo, source, vault, config folder

**Machine**:
A computer or container where a **Daemon** reads and writes native **Agent config**. Each Machine has a unique name.
_Avoid_: device, host

**Role**:
A named job for an agent, for example planner, implementer, explorer or reviewer. It selects the subset of **Agent config** that loads for that job. It does not select a **Harness**; the active **Lineup** does.
_Avoid_: profile

**Lineup**:
A named set of assignments that gives each **Role** a **Harness** and a model, for example "Claude orchestrates" or "agy only". A **Daemon** has one active Lineup.
_Avoid_: preset, loadout, mode, profile

**Usage limit**:
The amount of work that a **Harness** account can do in a time window, for example five hours or one week. When it is reached, the **Harness** stops until the window resets.
_Avoid_: quota, rate limit, cap

**Effective config**:
The **Agent config** that one session actually loads, after its **Role**, **Harness** and directory are applied.
_Avoid_: resolved config, active config

**Heartbeat**:
A recurring, one-shot, or **Usage limit**-reset trigger on a **Daemon** that wakes an existing **Session** with a saved prompt.
_Avoid_: check-in, ping, cron

**Schedule**:
A recurring, one-shot, or **Usage limit**-reset trigger on a **Daemon** that starts a new **Session** in its own **Workspace** using a **Role** and the active **Lineup**.
_Avoid_: automation, cron job, scheduled task

**PR Watch**:
A trigger on a **Daemon** that wakes an existing **Session** with new reviews and check changes of one pull request.
_Avoid_: PR monitor, PR subscription

**Peer**:
A remote **Daemon** paired with another **Daemon** over the **Relay** or an SSH **Bridge** to run cross-Daemon **Sessions** and share opt-in **Session telemetry**.
_Avoid_: remote host, node, worker daemon

**Session telemetry**:
Machine-local, secret-free metadata emitted by **Sessions**—**Workspace** check failures, user corrections, **Guard** decisions, **Session** errors, and **Usage limits**—used to harden **Workspaces** and **Agent config**.
_Avoid_: setup telemetry, analytics, tracking, logs

**Hardening proposal**:
A verified change to a **Workspace** check, test, **Guard**, or **Agent config** generated from recurring **Session telemetry** to stop a class of agent mistake.
_Avoid_: lint suggestion, fix, rule recommendation

**Workspace environment**:
The deterministic checks, tests, and **Guards** that constrain **Sessions** in a **Workspace**, together with their **Session telemetry** health in the **Client**.
_Avoid_: env vars, dotenv, trust score
