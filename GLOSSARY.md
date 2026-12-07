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

**Agent config**:
The files that shape how a **Harness** behaves: skills, rules files (CLAUDE.md, AGENTS.md, GEMINI.md), MCP server configs and profiles.
_Avoid_: coding configs, settings, dotfiles
