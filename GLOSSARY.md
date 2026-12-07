# Paseo-rewrite (working title)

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
A named job for an agent, for example planner, implementer, explorer or reviewer. It selects a **Harness**, a model and the subset of **Agent config** that loads for that job.
_Avoid_: profile

**Effective config**:
The **Agent config** that one session actually loads, after its **Role**, **Harness** and directory are applied.
_Avoid_: resolved config, active config
