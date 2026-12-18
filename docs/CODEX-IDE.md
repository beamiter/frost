# Codex in Frost

Use **Codex IDE** in the top bar (shown as **IDE** at compact widths). Check or edit the absolute path of a local project, then start the service. The terminal keeps its own session in the background. Returning to the terminal closes this IDE client.

The IDE uses the installed Codex CLI on PATH and its local login. It opens a private stdio App Server with workspace writes and on-request approvals. Messages go to the selected Codex thread. The first message creates a thread. Use the history control to reopen a conversation for this exact project, or start a new one. A stop request interrupts the current turn. Each approval is scoped to the displayed request. Unsupported requests are declined or reported to the client.

Commands, changes, image views and tools are grouped in the conversation. Expand the disclosure for details. Click a file or image to show the existing Files inspector, then confirm the local read. A local reference must resolve under the project. The IDE does not download remote images from assistant output.

## Existing terminal sessions

Running an interactive Codex CLI in a local terminal keeps the original process in control. The reader projects recent decoded text into prompt, answer and activity sections. It can be switched back to raw output at any time. Unrecognized rows remain available in the original terminal. A visible prompt, an approval or a full-screen program takes priority over the reader.

The terminal fallback is a bounded text projection. App Server conversations use structured items, including turn and thread identifiers. The two modes do not automatically attach to or import each other's running turns.
