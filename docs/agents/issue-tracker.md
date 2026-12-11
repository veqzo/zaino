# Issue tracker: GitHub

Issues and specs for this repo live as GitHub issues. Use the `gh` CLI for all operations. The repo is private. Keep secrets, hostnames of private services and personal data out of issues anyway.

## Conventions

- **Create an issue** with `gh issue create --title "..." --body-file $bodyFile.FullName`. See the PowerShell example below.
- **Read an issue** with the bounded PowerShell queries below.
- **List issues**: `gh issue list --state open --json number,title,labels --jq '.[] | "\(.number): \(.title)"'` with `--label` and `--state` filters.
- **Make an issue a sub-issue of a spec**: `gh issue create --parent <spec> ...`, or `gh issue edit <spec> --add-sub-issue <child>`.
- **Blocking**: GitHub's native issue dependencies. `gh issue create --blocked-by <n>,<n> ...` or `gh issue edit <child> --add-blocked-by <blocker>`. A ticket is unblocked when every blocker is closed.
- **Count open blockers**: `gh issue view <n> --json blockedBy --jq '[.blockedBy.nodes[] | select(.state == "OPEN")] | length'`. 0 means the ticket can start.
- **Comment on an issue**: `gh issue comment <number> --body "..."`
- **Apply / remove labels**: `gh issue edit <number> --add-label "..."` / `--remove-label "..."`
- **Close**: post the explanation with `gh issue comment <number> --body "..."`, then `gh issue close <number>`.

Inside a clone, `gh` infers the repo from the Git remotes. Before creating the first issue of a session, check the target with `gh repo view --json nameWithOwner --jq '.nameWithOwner'`. File issues only into the user's own repo.

Issue writes need no approval. Pushes and PR writes need approval (`rules/git-workflow.md`).

## PowerShell examples

Write multi-line Markdown to a temporary file. Use the same `--body-file` option for multi-line comments.

```powershell
$bodyFile = New-TemporaryFile
try {
    [IO.File]::WriteAllLines($bodyFile.FullName, @(
        'Describe the change.'
        ''
        '- [ ] State the acceptance criteria.'
    ))
    gh issue create --title "Issue title" --body-file $bodyFile.FullName
} finally {
    Remove-Item -LiteralPath $bodyFile.FullName
}
```

Set `$issueNumber` to the ticket number. Read the issue and the ten most recent comments. For older comments, set `$page` to the page you need.

```powershell
gh issue view $issueNumber --json number,title,state,labels,body --jq '{number,title,state,labels:[.labels[].name],body:.body[:12000]}'
gh issue view $issueNumber --json comments --jq '.comments[-10:] | map({url,body})'
gh api "repos/veqzo/Zaino/issues/$issueNumber/comments?per_page=20&page=$page" --jq 'map({url:.html_url,body})'
```

## Agent workflow

- **Frontier**: the open sub-issues of the spec with no open blocker. These tickets can start now.
- **Progress**: after each step, the agent that works on a ticket posts one short comment: the step, the commit and the next step.
- **Continue**: another agent continues a ticket with `Continue #<n>. Read the ticket comments and the branch diff.`
- **Labels**: create the label set with `node ~/.claude/scripts/github/labels.js`. See `docs/agents/triage-labels.md`.

## Pull requests as a triage surface

**PRs as a request surface: no.** _(Set to `yes` if this repo treats external PRs as feature requests; `/triage` reads this flag.)_

When set to `yes`, PRs run through the same labels and states as issues, with the `gh pr` equivalents (`gh pr view`, `gh pr diff`, `gh pr comment`, `gh pr edit --add-label`, `gh pr close`). These are PR writes, so they need approval.

GitHub shares one number space across issues and PRs. Try `gh pr view 42 --json number,title --jq '{number,title}'`, then use the issue read above if the number identifies an issue.

## When a skill says "publish to the issue tracker"

Create a GitHub issue.

## When a skill says "fetch the relevant ticket"

Read it as in **Read an issue** above.
