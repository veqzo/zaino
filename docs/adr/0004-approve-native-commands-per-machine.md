# Approve native commands on each Machine

Accepted for [#78](https://github.com/veqzo/Zaino/issues/78).

Anyone who can push to the Store remote can propose changes to hook and MCP commands. Zaino uses option A. A Machine approves each new or changed command before generation can install it in Claude Code or agy. This applies to CLI generate, CLI sync, `config.regenerate` and `sync.run`. Drift and ownership checks still apply.

On the first generate with no approval record, Zaino approves the commands already in the current native files. The Store itself supplies no bootstrap approvals. Zaino records initialization even when the native files contain no commands. Later native edits require approval before Zaino can generate the edited command from the Store.

Approvals use a SHA-256 hash of normalized command templates before Machine-local substitution. These include the command, ordered arguments, stdio environment templates, URL and transport. MCP names and Harnesses scope MCP approvals. agy hook names scope agy approvals. Claude Code has no native hook names, so its approvals use the event and matcher. Previews show the command with its `${VAR}` references and omit environment and header values. Zaino stores the record in the Daemon's Machine-local data directory. It uses mode `0600` on Unix and an owner-only ACL on Windows. Older approvals for substituted commands and MCP entries with an environment may become pending once after upgrade.

CLI generate asks for approval when stdin is a terminal. Refusal leaves the entry pending. Without a terminal, and during sync or RPC generation, Zaino reports pending entries and continues with eligible work. The native carryover rules retain previous entries when they can identify them. `zaino-daemon approve` lists pending entries. Pass IDs or `--all` to approve native entries (`--all` skips `workspace` script entries, which require explicit IDs). The authenticated `config.approve` RPC lists pending entries or accepts their IDs. Approval records a decision. The next generate or sync applies it. A Store change after review produces a different ID when it changes the approved fields.

A refused Session records pending commands for its Role. Review them with `zaino-daemon approve`. Each `generate` rebuilds the native pending list for the Machine. If it drops a command for another Role, the next refused Session adds it again.

Effective config uses the same Machine approval for Store hooks and Store MCP probes, including cached estimates. It reports an unknown estimate with a pending approval hint until approval. Project probes use the request's explicit opt-in for files outside the Store.

Each top-level `[claude]` setting needs its own Machine approval, including plugin marketplaces, enabled plugins, and unknown keys. The only exception is a boolean `spinnerTipsEnabled`. It controls the display of tips under the spinner. Extend this list only after checking the setting and its value type in the [Claude Code settings documentation](https://code.claude.com/docs/en/settings#precedence-examples). Policy and hook generation still own the reserved `permissions` and `hooks` sections.

The ID covers the entire key value before Machine-local substitution. Existing approval records and IDs stay valid. On an initialized Machine, a newly gated Store value becomes pending unless its ID already has approval. An installed value can stay on disk while its replacement is pending. Machines without a record still bootstrap from their current native files.

We defer commit signatures. Signatures verify a commit's signer. They would require signing keys and a trusted signer list on each Machine, and a valid signature would still leave users responsible for reviewing command changes.

Script hooks include the script's SHA-256 and the content-addressed path of the script tree in the approval ID. The Daemon copies the approved tree into Machine-local data before installing a hook. The copy keeps relative imports between files under `hooks/scripts/` working. Any change in that tree requires renewed approval for its script hooks. Older script approval IDs become pending and need no approval-record migration. Before the first sync with this version, generate and approve the existing script hooks from a trusted Store revision to replace native paths that still point into the Store. Script snapshots remain on disk so an installed hook can keep using its approved bytes while an update is pending or another write fails.

An inline command can reference an external file. An installed executable, external script dependency, remote MCP service or Machine-local variable can also change independently of the approved definition.
