# Codex in Frost

Use **Codex IDE** in the top bar (shown as **IDE** at compact widths). Check or edit the absolute path of a local project, then start the service. The terminal keeps its own session in the background. Returning to the terminal closes this IDE client.

The IDE uses the installed Codex CLI on PATH and its local login. It opens a private stdio App Server with workspace writes and on-request approvals. Messages go to the selected Codex thread. The first message creates a thread. Use the history control to reopen a conversation for this exact project, or start a new one. A stop request interrupts the current turn. Each approval is scoped to the displayed request. Unsupported requests are declined or reported to the client.

Commands, changes, image views and tools are grouped in the conversation. Expand the disclosure for details. Click a file or image to show the existing Files inspector, then confirm the local read. A local reference must resolve under the project. The IDE does not download remote images from assistant output.

## Navigate a long conversation

Use **上一问** at the end of a conversation to jump to the most recent confirmed prompt. Use **上一问** and **下一问** to move through the loaded prompts in order. The buttons stop at either end. At the top, choose **加载更早的对话记录** when available to load another page.

Scrolling up or jumping to a prompt pauses automatic scrolling while Codex continues to reply. Click **有新消息 · 回到最新** or **回到最新**, or scroll to the bottom, to follow the reply again. Opening search or the history list preserves your reading position. If the server drops your message from its bounded history, Frost shows the oldest message still available. Switching conversations starts at the latest message.

## Find in this conversation

Use **查找对话** or **Ctrl+F** to search the loaded messages, activity details and file paths. The search is local, literal and case-insensitive. Each matching message counts once. **Enter** in the search field or **F3** advances, **Shift+F3** goes back. Results wrap. Loading earlier turns and streaming updates keep the selected message when it still matches. **清空** restores the full transcript. **Esc** closes search before it can interrupt a running turn. Approvals remain available. The history field filters only conversation titles and IDs.

## Drafts and project images

Unsent text and confirmed attachments stay in memory by project and conversation, including a separate draft for a new conversation. Reopening a thread in this panel restores its draft. Clear or send a draft before archiving. If a send fails before a user message is confirmed, Frost restores it in an empty composer or offers **恢复消息** once later edits have been cleared or sent. If the turn finishes without a confirmed user message, use **恢复消息** to review the original input. Check the conversation before sending it again.

Returning to the terminal asks before discarding drafts from any project, recoverable messages or unconfirmed sends. **Esc** cancels this prompt. Only **丢弃并返回终端** discards those drafts and closes the panel. Closing cannot retract messages already submitted.

Click **+ 图片**, enter a project-relative or absolute path, then **确认添加** to check the local file. Up to eight PNG, JPEG, WebP or GIF images of at most 2 MiB each are allowed. Frost rejects paths outside the selected project, parent components, symlinks and `.git` paths. Review the listed paths and enter a message. For attachments, only clicking **发送含 … 张图** submits the message. **Ctrl+Enter** sends text-only messages from the composer. Frost rechecks each file before submitting. The authorized Codex App Server receives `localImage` paths and reads the images after you click send. These paths refer to live files, so keep them unchanged until the turn starts.

## Existing terminal sessions

Running an interactive Codex CLI in a local terminal keeps the original process in control. The reader projects recent decoded text into prompt, answer and activity sections. It can be switched back to raw output at any time. Unrecognized rows remain available in the original terminal. A visible prompt, an approval or a full-screen program takes priority over the reader.

The terminal fallback is a bounded text projection. App Server conversations use structured items, including turn and thread identifiers. The two modes do not automatically attach to or import each other's running turns.
