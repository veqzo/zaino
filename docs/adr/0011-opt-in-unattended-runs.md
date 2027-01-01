# Opt in to unattended runs per repository

Accepted for [#428](https://github.com/veqzo/Zaino/issues/428). Not yet implemented: every built-in Harness refuses unattended runs.

A **Heartbeat**, **Schedule** or PR Watch starts a turn that nobody watches. The Daemon denies each request that reaches it in such a turn. A Harness can also approve actions from its own native permission rules and hooks without asking the Daemon, including rules in files inside the repository.

The user opts in per repository on each Machine. Before the opt-in, Zaino shows the native rules and hooks that can approve without the Daemon. The approval covers their content. When they change, unattended runs are refused until the user approves again, as in [ADR 0004](0004-approve-native-commands-per-machine.md). The opt-in applies to every Workspace of that repository, because a Schedule creates a new worktree for each run. PR Watch needs a separate switch, because its prompt carries text that other people wrote.

A Harness supports the opt-in only when Zaino can list every source of those rules and can put the turn in a mode that asks for everything else. Claude Code comes first. OpenCode has no asking mode and stays refused.

We rejected two options. Refusing every unattended run is safe but leaves the triggers without use. Trusting all native rules lets a repository change widen what runs while the user is away.

The approval covers the rule files. It does not cover the scripts or programs that an approved rule runs.
