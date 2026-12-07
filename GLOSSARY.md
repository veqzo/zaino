# Zaino

An agentic development environment that runs and orchestrates several coding agents, and manages their configuration across agents and devices.

## Language

**ADE**:
Agentic development environment. The product: an app that runs and orchestrates several **Harnesses**.
_Avoid_: harness, IDE, agent app

**Harness**:
An external coding agent program that runs the model loop, for example Claude Code, Codex CLI, Gemini CLI or agy. The **ADE** drives Harnesses; it does not contain one.
_Avoid_: provider, model, agent runtime

**Daemon**:
The headless process of the **ADE** that drives **Harnesses** and owns their state. It can run on a remote machine.
_Avoid_: backend, server, host

**Client**:
The desktop app of the **ADE** that connects to one or more **Daemons**.
_Avoid_: frontend, UI, app

**Bridge**:
The process that connects a **Client** to a remote **Daemon** over SSH.
_Avoid_: tunnel, proxy, relay

**Workspace**:
A directory on a **Daemon**, a git repository or a git worktree, in which **Sessions** run.
_Avoid_: project, repo, folder

**Session**:
One conversation between the user and a **Harness** in a **Workspace**. It has one **Role**.
_Avoid_: agent, chat, thread

**Agent config**:
The files that shape how a **Harness** behaves: skills, rules files (CLAUDE.md, AGENTS.md, GEMINI.md), MCP server configs and command permission policies.
_Avoid_: coding configs, settings, dotfiles

**Skill package**:
A set of skills installed from a git repository. Local patches and license notices stay in place when the package is updated.
_Avoid_: plugin, bundle, skill pack

**Drift**:
A difference between the native **Agent config** files of a **Harness** and the files that the **ADE** generated for it, for example after a hand edit.
_Avoid_: out of sync, mismatch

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
