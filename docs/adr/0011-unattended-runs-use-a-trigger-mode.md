# Run unattended turns in the mode of their trigger

Accepted for [#533](https://github.com/veqzo/Zaino/issues/533).

A **Heartbeat**, **Schedule** or PR Watch starts a turn that nobody watches. Every **Harness** may run such a turn. Its native permission rules and hooks apply as in a normal **Session**.

Each trigger has an optional mode, which is a mode ID of the Harness. Without one, the turn uses the asking mode of the Harness, not a mode that skips prompts. A Harness without an asking mode keeps the current mode of the Session. The user can choose any mode that the Harness offers, including one that skips all prompts. If the Harness does not accept the mode, the run is refused. After a Heartbeat or PR Watch turn, the Session returns to the mode that the user chose.

The Daemon denies each permission request that reaches it in an unattended turn.

Only the user sets the mode. An agent that creates a trigger through MCP cannot set it, so that trigger uses the default. A child Session that an unattended turn starts also uses the default, because mode IDs differ between Harnesses.

## Considered Options

- **Refuse every unattended run**: Safe, but leaves the triggers without use.
- **Approve the native rules and hooks per repository**: Needs a complete list of the sources that can approve an action without the Daemon. We could not prove such a list for Claude Code, which also reloads settings during a turn.
- **Decide each tool call in a Zaino hook, or run in a sandbox**: Adds a second permission system beside the one of each Harness.

## Consequences

- Rules and hooks in a repository can let commands run while the user is away. A change to the repository can widen them. Zaino does not show or approve them for unattended runs.
- In a mode that skips all prompts, every command runs.
- The risk is highest for a PR Watch, because its prompt carries text that other people wrote.
