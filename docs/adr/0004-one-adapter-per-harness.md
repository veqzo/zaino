# One adapter per Harness behind the closed Harness enum

Zaino must make it easy to add Harnesses (Codex, OpenCode, Gemini CLI and others) after Claude Code and agy. So all Harness-specific code lives in one adapter module per Harness, behind the closed `Harness` enum. The rest of the Daemon and the Client never name a Harness. Everything that ACP standardizes (Sessions, events, permissions, model and mode, commands, `usage_update`) runs on one generic Session path. An adapter supplies only what differs between Harnesses:

| Slot | What the adapter supplies |
|---|---|
| Native generation | Native files from the Store (Phase 1) |
| Launch | ACP command and arguments |
| Session config plan | Session config dir, environment variable names and files (ADR 0003) |
| Login check | Whether a Lineup switch to this Harness can start a Session |
| Usage reader | Sessionless Usage limit read and its refresh rule |
| Limit signal | How an in-Session Usage limit hit shows up |
| Guards | Native form of permission policies and hook matchers |
| ACP update normalization | Maps Harness-specific ACP updates to the standard updates the shared Session path reads (for example, agy `update_steps` as a main plan update) |

A new Harness is one new enum variant plus one adapter module. The exhaustive enum makes the compiler list every slot that is still missing.

## Considered Options

- **Harness-specific branches where they are needed**: fastest for two Harnesses, but each new Harness means a search across the whole codebase, and missed branches fail at runtime.
- **Open adapter registry or plugins**: adds Harnesses without a rebuild, but loses exhaustive checks, and plugins are out of scope until after the public release.

## Consequences

- The interface must also fit Codex, which has no session dir (ADR 0003 exception: shared `~/.codex` and `-c` overrides), and OpenCode, which speaks ACP natively. Check new slots against both before you add them.
- A tidy check must keep Harness names out of code outside the adapter modules and the enum. Phase 1 code that branches on a Harness outside its adapter moves behind the interface first.
- A Harness without ACP still needs an ACP adapter program first (ADR 0001).

## Adapter dry run

These are proposed slot implementations for future Harnesses. The
Daemon would execute the returned plans and read their results.

| Slot | Codex | OpenCode |
|---|---|---|
| Native generation | Plan the shared instructions, rules, and other native configuration described in ADR 0003. | Plan native config and instruction files from the Store. |
| Launch | Supply the `codex-acp` command with the Session's `-c` overrides. | Supply the native ACP command and its arguments. |
| Session config plan | Use shared `~/.codex` for subscription login. Plan Role-specific paths and `-c` overrides without a private config root. With API key login, plan a private `CODEX_HOME` per ADR 0003. | Plan the selected Role's native configuration and pass its location to the native ACP process. |
| Login check | Check the selected login mode for the shared subscription or API key. Keep credentials at the original location. | Check the configured provider's login prerequisites. |
| Usage reader | Return a refresh plan if the selected login exposes a sessionless usage source. Otherwise report unsupported. | Select a reader and refresh rule by provider capability. Report unsupported when the provider has no reader. |
| Limit signal | Translate limit details surfaced by the adapter, including reset time when present. | Translate provider limit details surfaced over native ACP and keep unknown fields absent. |
| Guards | Compile the Role policy into native rules and Session overrides. The shared rules contain only the part common to all Roles. | Compile the Role policy into native permission configuration. Route standard ACP permission requests through the generic Session path. |
| ACP update normalization | Keep standard ACP plan updates unchanged. Map a native Step tool call to a main ACP plan update; leave unknown shapes unchanged. | Keep standard ACP plan updates unchanged. Map any non-standard Step update to a main ACP plan update; leave unknown shapes unchanged. |

A Session config plan needs to express file outputs, optional config
roots, environment variable names, and launch overrides independently.
A usage reader needs to distinguish unavailable support from a failed read.
