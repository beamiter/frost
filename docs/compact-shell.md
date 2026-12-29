# Compact native workspace

Frost's native workspace uses a compact local glass profile. The terminal font,
user padding, native PTY, clipboard, selection and IME ownership remain under
the existing terminal controls. The shell returns pixels to that native surface
by reducing chrome rather than scaling the terminal.

At the default 14px UI font, the top bar is 42px tall and the rail is 48px wide.
The navigation panel starts at 280px and the inspector at 288px on wide windows.
The session header uses 49px. The terminal has a 10px left inset. Its right
inset shrinks from 10px to 2px when the inspector is docked. The 36px tools
row keeps its 10px side insets.

Drag the inspector's left edge to resize it, including in drawer mode.
The divider is 2px wide with an 8px drag target. The preferred width
(`inspector_width`) has a 96px minimum and can grow to the available window
width. A docked inspector leaves at least 128px for the terminal area.
Narrowing the window temporarily preserves the requested width.

| Logical window | Native viewport with default panels |
| --- | --- |
| 1612 × 976 | 982 × 821 |
| 1356 × 704 | 726 × 549 |
| 800 × 640 | 452 × 485 |

These are native viewport rectangles before the terminal's own scrollbar,
cell gutter and configured padding. The same rectangle feeds the PTY grid and
native pane. Chat reserves the actual input height above the tools row,
with an 8px gap between the history and input.
Before reserving input height, the shared Block/Chat dock checks that the
resulting PTY still has enough rows for the prompt projection. Oversized prompts
stay in the native terminal until they fit, so resize feedback cannot repeatedly
create and remove the input strip.
The dock measures at least the projection's two-row composer minimum. The grid
end can cut that padding short: a one-row prompt (bash over SSH) on the last PTY
row would otherwise measure one row, and the same prompt one row higher two rows.
Docking moves the prompt between those positions, so the input would keep
switching heights.
When a command takes the prompt, the input strip keeps its height, empty, for
up to 300ms (`INPUT_DOCK_HOLD`). A quick command's next prompt docks into the
same strip, so one Enter neither flashes the input away nor resizes the PTY
twice. A longer command gets the full pane when the hold expires; fullscreen,
mouse and image applications get it at once. The terminal keeps every key,
pointer and IME event during the hold.

Larger configured UI text grows the top bar, header and tools row through
`Layout::with_chrome_font_size`. The default compact geometry remains unchanged;
terminal content zoom never changes these chrome rows. The layout and PTY use
the same enlarged geometry. Inspector tabs use named icon tooltips when enlarged
UI text no longer fits their labels. Narrow top bars retain a mode toggle in
place of the two mode buttons.

Navigation section labels use their measured text height. Tab, destination and
Space labels stay on their allocated lines, with complete text in tooltips.
The duplicate informational session footer is omitted above a 24px UI font so
large status text cannot cover navigation or the terminal; session actions stay
available in their existing controls.

Iced may relayout a retained view at new window constraints before delivering the
window resize to the application. The native input Surface partitions its actual
allocated bounds with the same clips used for paint, pointer mapping and IME.
It lays out the retained terminal and dock from that partition, then the next
model view recomputes the shared PTY budget. The allocation assertion checks
that history, gap and input account for the full available height, including
short windows whose previous draft is larger than the new allocation.

The layout unit tests cover shared PTY/input budgets, panel collapse and width
restoration, short windows, bounded multiline input, and enlarged UI text.
After a release build, `python3 scripts/test-input-geometry.py` checks resize
convergence using the real terminal parser, projection and input budget,
including a one-row bash prompt pushed to the last PTY row by command output,
and a quick command held from Enter to its next prompt. It also verifies that
removing either guard brings back its oscillation and removing the hold brings
back the per-command collapse, without using SSH.
Native window, PTY and physical input checks remain separate acceptance gates;
the headless geometry tests do not substitute for those checks.
