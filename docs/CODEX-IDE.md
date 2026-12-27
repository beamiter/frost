# Codex in Frost

Use the **Codex IDE** conversation icon below Search in the left activity rail. Check or edit the absolute path of a local project, then start the service. The terminal keeps its own session in the background. Returning to the terminal closes this IDE client.

Opening the IDE or disconnecting focuses the project path field. After connecting, type directly in the message editor. A new or resumed conversation receives focus once when it opens. Incoming updates leave other controls and input method composition alone.

The IDE uses the installed Codex CLI on PATH and its local login. It opens a private stdio App Server with workspace writes and on-request approvals. Messages go to the selected Codex thread. The first message creates a thread. Use the history control to reopen a conversation for this exact project, or start a new one. A stop request interrupts the current turn. Each approval is scoped to the displayed request. Unsupported requests are declined or reported to the client.

Commands, changes, image views and tools are grouped in the conversation. Expand the disclosure for details. Click a file or image to show the existing Files inspector, then confirm the local read. A local reference must resolve under the project. The IDE does not download remote images from assistant output.

The progress bar shows the current plan step, completed count or reasoning summary when provided. Choose **展开** to scroll the full plan and summary independently. **收起** returns that space to the conversation. On compact screens the approval card temporarily uses the transcript area. Review the command or diff and scroll to **请求原文** for the full request before choosing **拒绝** or **仅允许这一次**.

Choose the model and reasoning effort while the IDE is idle. The available
levels come from the local Codex server, including `max`, `ultra` and
`persistent` on models that offer them.

Select **只读**, **工作区写入** (default) or **完全访问**
to set permissions starting with the next message. The selection stays in
effect for later messages in this conversation until you change it.
Confirm full access only for trusted work. It allows commands, network
access and edits outside the project without individual prompts. Starting
or resuming another conversation clears full access. The selection does
not change the global configuration or override managed policies.

Press **Ctrl+V** in the composer to attach a screenshot to the current draft.
Review or remove it before sending. Pasted images are sent inline without
saving files in the project. The limit is eight attachments and 8 MiB of
pasted PNG, JPEG, WebP or GIF data per message. On Linux, image-only clipboard reads use `xclip` on X11 or `wl-paste` on Wayland.

## Navigate a long conversation

Open **提问目录** to see a numbered list of confirmed prompts in the loaded history. Click a preview to jump directly to that prompt. The selected prompt is marked with a dot. **Esc** returns to the same reading position without interrupting a reply. Loading earlier turns updates the count and numbering.

Use **上一问** at the end of a conversation to jump to the most recent confirmed prompt. Use **上一问** and **下一问** to move through the loaded prompts in order. The buttons stop at either end. At the top, choose **加载更早的对话记录** when available to load another page.

Scrolling up or jumping to a prompt pauses automatic scrolling while Codex continues to reply. Click **有新消息 · 回到最新** or **回到最新**, or scroll to the bottom, to follow the reply again. Opening search or the history list preserves your reading position. If the server drops your message from its bounded history, Frost shows the oldest message still available. Switching conversations starts at the latest message.

## Find in this conversation

Use **查找对话** or **Ctrl+F** to search the loaded messages, activity details and file paths. The search is local, literal and case-insensitive. Each matching message counts once. **Enter** in the search field or **F3** advances, **Shift+F3** goes back. Results wrap. Loading earlier turns and streaming updates keep the selected message when it still matches. **清空** restores the full transcript. **Esc** closes search before it can interrupt a running turn. Approvals remain available. The history field filters only conversation titles and IDs.

Choose **全部** for all messages, **提问** for confirmed prompts, **回复** for replies and plans, **操作** for activities, or **变更** to search only recorded file changes and their diff previews. Changing the scope keeps the current match when possible and otherwise selects the first match. Reopening search starts with **全部**.

Enter `#3` to step through the third question, its replies and activities,
one match per nonempty message. Enter `#3 src/main.rs` to search only that
turn for a path. Use `#last` or `#last failed` to follow the most recent
confirmed question. You can combine either selector with a search scope.
The numbers follow the loaded questions and may change when older history
loads. Use `##3` or `##last` to search for the literal text.

Click **定位原文** or press **Alt+Enter** in the search field to read the selected message in context. This closes search, pauses automatic scrolling and opens the selected activity if needed. Other activities retain their previous state. A pending prompt cannot be a jump target. Use **Esc** instead to return to your original position.

## Files mentioned in a conversation

Open **会话文件** to filter the 128 most recent distinct project paths present in loaded messages. The list uses references supplied by Codex and skips pending prompts and unsafe paths. Opening it does no directory scan or file read. **看变更** appears when Codex reported a file change for that path. The file may have changed again or the operation may have failed. Grouped activities without per-file provenance appear as **提及**.

When several loaded messages mention a file, use **上一处** and **下一处** to choose a message. Each message counts once, from oldest to newest. The list starts at the latest mention. Filtering and streaming preserve your selection while that message remains available. **定位** jumps to the selected message and opens its activity if needed. **Esc** returns to the previous reading position, even during a reply.

**预览** opens the Files inspector and asks before reading. It uses the last explicit line and column in the selected message when available. Preview confirmation is tied to the selected Codex project and conversation. Frost checks every directory and the file itself for symbolic links on each read and reload. **插入路径** appends the project-relative path alone to the draft, preserving attachments.

### Trace a file change back to a question

Choose **按提问** in **会话文件** to group indexed file changes by confirmed
question, newest question first. The numbers match **提问目录**, including
after loading earlier history. Questions with no recorded changes and
pending messages are omitted.

Search by question or project-relative path, ignoring case. A match anywhere
in a question displays its entire group. A path match shows the matching
files and their count out of the group total. The timeline has its own
filter, separate from the ordinary file list.
Use **上一页** and **下一页** for more than 24 matches. A large group
can span pages. **看提问** opens the full question.

Enter `#3` to see only question 3. Enter `#3 src/` to filter that question
by path, even when the prompt mentions `src/`. Numbers follow the loaded
question list and may change when you load older history. Use `##3` to
search for the literal text `#3`.

When a filter hides some files, choose **审查匹配** to draft a read-only
review of the matching paths in that question across all pages.

Choose **整组审查** to append a read-only review request to your draft.
The button counts every indexed path in the question, including files hidden
by the filter or on other pages. The request includes the question number
and relative paths. The original prompt and diff stay in the transcript.
The editor keeps your text, images, picks and review marks. An identical
request or an addition exceeding 128 KiB leaves the draft unchanged.
You decide when to send it.

Choose **定位变更** beside a path to expand its last change under that
question, even when Codex changed the file again later. **返回时间线** or
**Esc** returns to the filtered groups. These historical jumps read no
files and preserve your reading marks, notes, selections and draft.

### Track what you have reviewed

Choose **看变更** to jump to the latest recorded change for a file and expand its details. This works even if a later reply links to the file or you picked a different mention. Opening the change leaves your reading marks and picks intact.

Click **未阅** to mark a file as read. The header counts reviewed files across all indexed paths with change records, regardless of the filter. **待审查** shows the remaining paths across all loaded turns. Use **选中当前列表** to prepare a draft from that list. To put a file back, choose **仅变更** and click **已阅**.

**下一未阅 · 全索引** jumps to the latest change for the first unread path across the entire index. The review bar names that path even when a single change covers multiple files. Click **下一未阅 · 全索引** again to advance in file-list order and wrap around. Moving to the next file leaves read marks unchanged. Use **标为已阅** or **撤销已阅** in the review bar to change the current file’s mark. If the source changes or disappears, the mark control is disabled until you navigate to a current change. **返回文件** or **Esc** returns to your filter and selected mentions. Your notes, picks and draft stay intact.

Choose **已阅并下一项** to mark the current file and open the next unread
change across the full index in one click. For the last unread file, use
**标为已阅** to finish and stay on its change.

Use **写批注** or **改批注** in the review bar to annotate the named path, including when the file list filter hides it. Saving, clearing or cancelling a note returns to the same review position. **Esc** cancels the editor first. Opening and saving notes leave read marks unchanged. If the current change is revised, use **下一未阅 · 全索引** to locate its new version before reopening the note.

Reading marks are local to this conversation and project. They survive closing the pane. A new change to a path, an updated diff or status, or the loss of a record from the index clears the affected marks. Marking a file never accepts an approval, reads a file or sends a message.

### Annotate changed files

Use **写批注** beside a changed file and **保存批注** to keep a note in this conversation. Press Enter for a new line. Use **改批注** to edit or clear a note, or Esc to cancel an edit. Each note can contain up to 2,000 Unicode characters. The limit is 32 files per conversation. Notes survive closing the Files pane.

Holding **Esc** dismisses at most one layer. Release it before pressing again to leave another view. During input method composition, candidate **Esc**, **Backspace** and **Delete** do not cancel the note or remove committed text. A **Ctrl+Enter** used to confirm a candidate cannot submit the message.

Choose **批注** to see all annotated files. In this view the filter matches the text of a note or its project-relative path, ignoring case. Only **批注** searches note text. When a change is revised or drops out of the index, its note stays available as **待核对**. Review the new change and choose **按新版保存** before using that note again. If the change is unavailable, you can still copy or clear the note.

**汇总有效批注** appends a question with all current notes and their project-relative paths in save order, even when a filter hides some of them. It skips notes awaiting review. It keeps your draft, images, saved notes and selected locations. If the combined draft would exceed 128 KiB, nothing is appended. Sending, opening files and approving changes remain separate actions.

### Filter conversation history

Open **历史** and type `@review` to find conversations marked **[审查]**, or `@draft` for **[草稿]**. Use `@work` to list conversations with either marker or `@both` to require both. Add a space followed by a title fragment or thread ID to narrow the list, for example `@review orders`. Matching ignores case and surrounding whitespace. Only the first word can be a filter. Use `@@review` to search for the literal text `@review`. A word such as `@reviewed` is already a literal search.

Frost includes the open conversation when its visible markers match. Filtering checks only the displayed conversation markers, titles and IDs. It leaves the active conversation and drafts in place. Note and draft contents stay out of the search.

A new conversation initially shows its thread ID. A pending or rejected first message never becomes its local search title. When the server confirms the first user message, Frost can use that message as the title. Refreshing history uses the names or previews supplied by the server.

### Resume a review

History marks conversations with saved notes or reading marks as **[审查]**. In the same panel and project, Frost keeps the active review and the eight most recently used other reviews in memory. Switching conversations discards file selections and unsaved note edits. Save your note before switching. Frost writes no review data to disk.

When history loads, Frost compares the latest recorded change for each path. Matching completed changes keep their reading marks and current notes even when reloading assigns new local message numbers. A changed, missing, incomplete or possibly truncated diff clears its mark and leaves its note **待核对**. Loading an older page later does not automatically approve that note.

If the first history page fails to load, choose **重试加载** beside the error. This works even when the current filter hides the conversation after it loses its last reading mark. You can also choose the active row marked **[重试]** if it is visible in **历史**. After the retry, inspect and save any notes marked **待核对** again. The active row is disabled while its conversation is already loaded.

Archiving a conversation successfully removes its review. Switching projects, disconnecting explicitly or closing the IDE panel clears all reviews. Conversations without a thread ID cannot retain a review across switches.

### Copy a review checklist

Choose **复制审查清单** in **会话文件** to copy a Markdown task list for a pull request or handoff. It includes all indexed changed files in list order, even when a filter hides them. The heading shows the reviewed count and total. Each relative path appears with its checkbox and any current note as literal text. The heading counts skipped notes that need review without exposing their text.

The checklist omits diffs, commands, transcript contents, line numbers and the project root. Copying leaves the current filter, marks, selections, notes and draft intact. No file is opened and nothing is submitted.

### Prepare a multi-file review

**仅变更** lists paths with any loaded change record. **本轮变更** limits the paths to those with a structured file change after the most recent confirmed question in the loaded conversation. A pending question does not start a turn. If no confirmed question is loaded, the list stays empty until one is available. Both filters leave earlier mentions and your existing selections intact.

Pick a mention with **上一处** or **下一处**, then click **选择**. **选中当前列表** adds paths from the filtered list in display order until you have 32 distinct files. When the remaining capacity is smaller than the list, **加选前 N 项** shows exactly how many more paths will be added. Each selection keeps its original message and line or column, even if you move to another mention or a newer reply arrives.

Open **已选** to see all selected locations in selection order. **定位** and **预览** here use the saved mention. To replace one location, click **取消选择** and select the other mention. **清空已选** removes all selections. Returning to the conversation keeps the selection in memory. Changing project or conversation clears it. If a saved reference changes or disappears from the loaded index, Frost removes it.

**插入已选** appends the entire selection as a list of project-relative paths with available coordinates. **生成审查草稿** includes a request to review correctness, regressions and test coverage without editing files. This is a prompt, so choose **只读** separately if you need read-only permissions. Both actions preserve existing text and images and require you to send manually. Successful insertion clears the selection. If the combined draft exceeds 128 KiB, the draft and selection remain intact.

## Drafts and project images

Choose **复用** beside your prompt to append its text to the draft, or **引用** beside a Codex reply to append a Markdown quote. Continue typing at the end. Both actions keep your existing text and attachments, leave old images behind and wait for you to send. If the combined text would exceed 128 KiB in UTF-8, the draft stays unchanged.

Use **引用代码** beside **复制代码** to append only that code block, including its language tag when safe. Frost chooses a Markdown fence longer than any run of backticks in the code and leaves a blank line for your next instruction. The snippet retains literal links and is never executed or sent automatically.

While a reply streams, you can write the next message, add images or quote the text already shown. Frost keeps this draft separate from the pending submission. **Ctrl+Enter** during a turn does not send or queue anything. An approval temporarily takes the place of the editor and leaves the draft intact.

To guide the active turn, click **补充本轮**. This sends the entire composer as plain text, up to 64 KiB in UTF-8. It requires a running turn that accepts follow-ups, with no pending approval, image or image import. To save the message for the next turn instead, leave it in the editor and click **发送** after the turn ends.

While **补充中…** appears you can keep editing. Frost clears the original text only after the server confirms that specific follow-up in this conversation. New text and attachments stay in place. If the request fails, times out or is interrupted, check the conversation before retrying. Frost keeps your draft and never retries automatically.

Unsent text and confirmed attachments stay in memory by project and conversation, including a separate draft for a new conversation. History marks conversations with unsent or recoverable drafts as **[草稿]** and shows no draft text. Reopening a thread in this panel restores its draft. Clear or send all drafts before archiving. If a submission fails before confirmation, Frost restores it in an empty composer or saves it separately. Use **恢复消息** when the composer is empty or **切换暂存草稿** to cycle between saved messages and your follow-up, including their attachments. Check the conversation before resending an unconfirmed message.

If the server does not confirm a submission, **发送未确认** shows the original text literally. Check the conversation before deciding whether to resend. **复制原文** copies only the original message text, including line breaks and spaces. The reminder, attachment paths and image data are excluded. The button is disabled if the text is empty or contains only whitespace. Copying leaves drafts intact and never retries a send.

Returning to the terminal asks before discarding drafts from any project, recoverable messages or unconfirmed sends. **Esc** cancels this prompt. Only **丢弃并返回终端** discards those drafts and closes the panel. Closing cannot retract messages already submitted.

Click **+ 图片**, enter a project-relative or absolute path, then **确认添加** to check the local file. Up to eight PNG, JPEG, WebP or GIF images of at most 2 MiB each are allowed. Frost rejects paths outside the selected project, parent components, symlinks and `.git` paths. Review the listed paths and enter a message. For attachments, only clicking **发送含 … 张图** submits the message. **Ctrl+Enter** sends text-only messages from the composer. Frost rechecks each file before submitting. The authorized Codex App Server receives `localImage` paths and reads the images after you click send. These paths refer to live files, so keep them unchanged until the turn starts.

## Existing terminal sessions

Running an interactive Codex CLI keeps the original process in control.
On the main screen the reader opens for tool activity or a local file
reference in a recognized user or assistant message. A path in ordinary
build output leaves the full terminal visible. Very small panes and
full-screen applications also keep the native terminal visible.

Press **Page Up** to enter the original terminal history. The first step
keeps context from the rows below the reader. Further presses move by a
regular page. **Page Down** returns to the live reader and may take a
shorter step near the bottom. Choose **原始终端** to keep viewing the
original output even at the live edge. Choose **Codex 对话** to return.

Scroll up inside the reader to hold the current text in place, even as new lines arrive. Scroll to the bottom or click **回到最新** to follow output again. The button changes to **有新内容 ↓** when the latest projection differs. The reader covers up to 240 terminal rows and 96 KiB of output. Use the original terminal for older scrollback.

Slash commands, file suggestions, model selection, **Ctrl+R** history search and approval prompts temporarily show the full CLI, including while reading older output. Press **Esc** to dismiss a slash or file menu and resume reading with the draft intact. The reader does not answer approvals or send keystrokes.

The terminal fallback is a bounded text projection. App Server conversations use structured items, including turn and thread identifiers. The two modes do not automatically attach to or import each other's running turns.

The Codex IDE entry lives in the left activity rail below Search. Hover the
conversation icon to see the Codex IDE tooltip. The rail remains available
when the navigation sidebar is hidden or the window is narrow. Opening the
workspace keeps the same Codex app-server behavior.
