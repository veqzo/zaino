# Native Rich Views instead of web pages in agent messages

Agents often explain structure, numbers or comparisons better with a picture than with text. Zaino lets a **Harness** send a **Rich View** as typed data through an MCP tool of the **Daemon**. The **Client** draws it with a small catalog of GPUI widgets. No HTML, CSS or script from an agent runs in the Client.

## Considered Options

- **HTML artifacts in an embedded WebView**: Agents can draw anything, and other tools do it this way. But a WebView costs memory for each view, looks foreign next to the quiet Client, runs agent-written script next to the user's code, and needs about five times the tokens.
- **Only Markdown, with images for diagrams**: Simple and safe, but the result is not clickable, does not follow the theme or the UI scale, and the agent must render the image itself.
- **A fenced JSON block in the message text**: Works without MCP, but the text stream shows half-finished JSON, and the Daemon cannot refuse invalid data before the user sees it.

## Consequences

- The catalog limits what an agent can show. A new kind of view needs a Client release. Unknown or invalid data falls back to a code block.
- Every **Session** gets the tool, not only Sessions whose **Role** includes the orchestration server. The tool descriptions are part of the **Effective config** token count.
- A view has no side effects: it cannot send a prompt or run a command. This keeps the permission flow of the **Session** as the only way to act.
- The data is stored in the Session history. Its schema needs versioning, because old Sessions must still open.
