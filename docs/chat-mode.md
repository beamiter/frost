# Chat presentation

Select **Settings → Terminal → Chat**, or add:

```toml
terminal_mode = "chat"
```

The public presentations are **Shell**, **Block**, **Unified**, and **Chat**.
`terminal_mode = "chat"` selects Chat; Unified is the default when neither
mode key is configured. Legacy `terminal_mode = "normal"` and explicit
`block_mode` configurations remain readable and resolve to Block.
Their original serialized values are preserved until the user explicitly picks
another presentation. Saving Chat preserves `chat`.
The setting applies to all sessions in the window, as the existing presentation
setting does; it does not create simultaneous mixed Chat/Block panes.

Chat is a new presentation of the same running shell and PTY:

- Submitted short prompt/command rows become right-aligned capsules, including
  the command currently running.
- Results use the light canvas with semantic hover, selection and outcome
  decoration. Wide output and long commands keep
  their native column budget; they are never wrapped to a chat-message width.
- At a proven shell prompt, the original terminal cells are docked at the bottom.
  History scrolls independently while the draft and cursor remain in the dock.
- The optional ASCII companion remains local and uses the existing state/motion
  controls. One window-owned body follows the active composer in safe blank space;
  no per-pane companion status rows are inserted and inactive splits draw no copy.
- The up-arrow sends the existing native Enter encoding once, after checking the
  current parser state, pane, projection, and actual foreground shell. Keyboard Enter,
  Tab, multiline editing, IME, paste, Ctrl-C and EOF still use their normal path.
- While a command runs, the composer action changes to **Stop**. Stop sends one
  native Ctrl-C to the same still-running execution. It does not claim success
  or completion; the program can handle or ignore the interrupt. The control is
  disabled without native authority; keyboard Ctrl-C remains available.
- Optional buttons make a single immediate, one-byte native write. They do not
  enter the delayed input FIFO, drain older input, or automatically retry. Busy
  input, an ownership change, or a refused write leaves the draft/control unaccepted.
  If the active keyboard protocol encodes Enter or Ctrl-C as multiple bytes, its
  optional button is disabled and shows a keyboard hint. Use the physical key;
  its native enhanced encoding and normal input FIFO are unchanged. No enhanced
  sequence is truncated or replaced by a legacy byte.
- Stop targets the displayed execution and actual foreground group at admission.
  A press fires at most once; releasing it over a replacement command does nothing.
  Shell-owned builtins such as `read` remain interruptible.

There is no second text editor, command-execution pipeline, or input transcript.
Password input is never copied into a command capsule. Existing command-history
settings retain their existing meaning; Chat adds no separate history or logs.

## Continuous transcript canvas

Completed successful Block history shares the underlying canvas instead of
painting a permanent card fill and border. Hover, selection, failures,
background jobs and live input keep their existing semantic emphasis, but
without floating shadows. These are paint-only changes: text insets, row
heights, pointer regions and Chat's command/composer silhouettes are unchanged.

Block and Chat history retain a session-owned, fractional scroll position.
Short history starts at the top and grows downward; spare space stays below
the transcript and above Chat's fixed composer.
Block reserves its metadata header before the command finishes, so completion
fills the same space without moving already-visible output. Separate OSC `D`,
`A` and `B` reads retain Chat cards throughout the shell's normal prompt gap;
input controls still wait for their real parser authority.
Touchpad pixels are presented directly, including sub-row movement; discrete
mouse wheels and **Go live** move on the display frame clock. Repeated wheel
notches first integrate elapsed motion before changing the destination, so
input arriving between paints does not discard elapsed time or stall scrolling.
Precision input takes over directly without adding pending wheel momentum.
Streaming output
retargets the existing motion while following live. Scrolling or selecting
history pauses that following, so later output preserves the same raw or
synthetic reading anchor and its fractional position.
Resizing a pane retains that within-row reading position and does not silently
resume following when the reader is less than one row above the tail. Layout
changes discard old wheel destinations; panes already following remain live.
Width-only column reflow uses the same reset, even if the visible row count
stays unchanged, so an old-width wheel target cannot move the new reading anchor.

The renderer materializes only the viewport plus one real history margin row.
It changes that materialization only at row boundaries or source updates;
fractional frames reuse the same text and provenance. Text, cards, selection,
links, cursor, IME and pointer mapping use the same vertical transform. Chat's
composer remains docked and separately clipped. Native passthrough/alternate-screen
terminal input and application mouse reporting keep their existing behavior.

Motion stops scheduling frames when settled. The existing desktop preference
observer is shared with the canvas even if the companion is hidden; reduced
motion makes wheel/follow destinations immediate while keeping precise input.

Native Iced frame notifications drive the canvas only while a visible pane is
moving. Updates use current monotonic time, so queued software frames cannot
stretch the motion. The software renderer conservatively joins excessive
damage regions before replaying the same clipped layer stack; small cursor
updates remain partial. Initial grid dimensions use the actual window content
area, keeping the composer at the bottom from the first frame.

## Interactive programs and conservative fallback

A running command owns the real terminal and all its stdin. `sudo`, `read`, `cat`
and REPLs do not expose the Chat send button. Alternate-screen programs such as
`vim` or `top` receive the full native pane, and Chat returns on the next usable
shell prompt. Missing, partial or ambiguous lifecycle boundaries retain the
native terminal. Primary-screen programs enabling mouse reports or displaying
graphics also receive native geometry. A running program moving its cursor above
its output boundary falls back as well. Such a takeover stays native until the
next valid shell prompt, even if the program turns those modes off again.
Extremely tall drafts and shared-row prompt boundaries retain the native surface rather than hiding content.

Chat changes neither PTY row/column counts nor the bytes sent by normal input.
It applies a reversible display projection. Real cells retain stable raw origins
for selection, copy, search, links, images and application mouse reports; host
spacing and the submit footer have no terminal origin. The companion is paint-only. Source
indices for the independently scrolled transcript and fixed dock are stored
separately. Selection stays within the transcript or composer, so dragging
across their separator cannot silently copy intervening off-screen history,
including word/line drags. Initial word selection is row-local. Link wrapping
is broken at host rows and discontinuous history/dock seams. Synthetic horizontal
capsule padding cannot paste, select or become a terminal mouse gesture.
Wide, colored and styled cells are preserved.

## Verification

Native parser/projection tests cover configuration precedence and persistence,
right/left alignment, fixed-dock scroll and copy, synthetic-cell isolation,
multiline/completion extents, full-width output, pending submission, foreground
input, alternate-screen return, primary-screen mouse/graphics/cursor takeover,
same-batch command rewrites, missing integration and oversized-prompt fallback.
An opt-in real Bash PTY test exercises one persistent shell, native dimensions,
cwd/environment, Tab completion, multiline input, hidden `read -s` input and
Ctrl-C exit status. Run it explicitly with `cargo test chat_real_bash -- --ignored`.
That fixture tests shell/parser/projection behavior, not Session admission.
Separate production-helper tests cover zero/failed writes, FIFO/backpressure,
stale action/session/foreground, enhanced-key rejection, press/release ownership
and acceptance only after an actual one-byte write.
Actual desktop appearance, IME and pointer end-to-end testing require a GUI
session; passing these tests alone is not a claim of GUI verification.

## Completed card actions

Right-click a retained completed command or output cell to open its read-only
card menu: **Block details**, **Copy command** (when available), **Copy output**,
**Copy block**, and **Copy as Markdown**. Copies target that one card, regardless
of an older Block selection. Details show retained output and lifecycle metadata;
missing or evicted text is reported instead of borrowing another card's output.

Use Up/Down, Home/End, Enter, and Escape within the menu. Closing it returns to
the terminal without changing the live draft. Ordinary and Shift-drag selection
remain text selection. Composer cells, running output, and decorative spacing
do not open card menus. Chat does not expose collapse, recall, command review,
rerun, deletion, or agent dispatch here. The configurable **block:menu** shortcut
(default Shift+F10) remains Block-only.

## IME composition ownership

An in-progress terminal composition belongs to that terminal session. Switching
panes or tabs, closing its session, losing window focus, or opening an input-owning
panel cancels it. A delayed commit from the cancelled composition is discarded;
it is never replayed into a hidden pane or inserted into the newly focused prompt.
The already committed shell draft is unchanged. Confirming a candidate with Enter
while composition is active or awaiting cancellation consumes that press and its repeats through release;
a separate normal Enter remains terminal input. After cancellation, only the first
candidate-confirm press is claimed. If the platform emits no further IME events,
a fresh Enter after physical release can submit normally while stale-commit
rejection remains armed.

The window input-method API does not provide a pane ID or composition generation.
Frost therefore treats Opened, or Closed followed by a new nonempty Preedit, as a
new lifecycle. Otherwise it discards the cancelled cycle through its next Commit;
subsequent input, including commit-only input methods, works normally. If a platform
omits these boundaries after a focus change, the first attempted composition may
need to be entered again. Commit followed by an unrelated Enter without any active
preedit cannot be identified as candidate confirmation by this API. Native IME
behavior across Linux display backends still requires graphical acceptance tests.

### Continuous output hierarchy

Chat paint passes share one role policy. Neutral finished output remains on the
canvas, while hover, selection and failed/unresolved/background states retain
semantic decoration. The composer has an accent border distinct from history.
Command and composer background fills respect configured window opacity;
outline visibility is retained like normal Block chrome. No terminal geometry,
projection, hit testing or input ownership changes are involved.

## Unified workspace shell

See [the native shell contract](reference-shell.md) for measured region geometry,
compact inspector behavior, input ownership, and the current acceptance limits.
The initial compact Chat composer has two real editable rows; occupied multiline
input grows from the actual cells and cursor extent. The same kernel PTY keeps
its terminal dimensions and enhanced-keyboard/IME ownership throughout.

## Selection beyond the visible history

In the continuous canvas, a captured text selection scrolls while its pointer is
above or below the visible history. Keeping the pointer stationary continues
the scroll on display frames. Distance controls speed, with a bounded maximum
and a 50 ms elapsed-time cap after a stalled frame. Releasing the pointer stops
this motion. Chat uses the history boundary above its fixed composer. This
uses the existing projected scrolling path and preserves terminal row origins.

Focused synthetic-input tests cover stationary-pointer continuation and release.
Physical desktop input and long-history performance remain separate checks.

While reading completed output, the existing workspace-header pill displays
an abbreviated command for the card covering the first visible history rows.
Its tooltip retains the bounded command text. Clicking the pill reveals that
command's start without reserving a terminal row or changing the selection.
The callback is bound to its session and projection revision, so a delayed
click after source switching or output invalidation cannot jump elsewhere.
Go live remains available beside the command pill, or in the narrow header's Actions menu. Live and full-screen
application behavior retain their existing controls.

Chat reading exposes the current retained command and a Go live control in
the existing workspace header. The controls appear only for a safely mapped
command while reading history. They do not enable the Block action toolbar
or allocate another transcript/composer row. Command navigation rechecks the
owning session and retained command before changing the reading position.

Block history uses the actual retained history clip's row capacity plus the
projection's already reserved composer rows. A smaller display budget changes
projected materialization, scroll bounds and reading-anchor reconciliation
without resizing the PTY or changing raw cells. Chat, Unified, Shell and native
application views keep their existing budgets. A 100-line regression checks
that the final output line fits and that changing the display budget preserves
both native dimensions and a paused reader's source anchor.

### First wheel frame

An idle discrete wheel gesture presents the first 8.333 ms of the scroll
trajectory during the input update. Its next frame accounts for that time
already spent. The extra step applies once at gesture start. It leaves direct
touchpad events, scrollbar seeks and reduced motion unchanged.

The native session requests a canvas snapshot with its predecessor margin in
one materialization pass. The legacy projection API still returns its original
unmargined view. Canvas cache keys distinguish those representations, and a
warm canvas request reuses the published snapshot. Equivalence coverage checks
cells, raw-source mapping, row roles, wrap margins and scrolling bounds in both
Block and Chat across multiple history offsets. This removes the former second
viewport decode, provenance-index build and native-cluster freeze per changed
frame without changing rendering quality or motion settings.

Precision wheel deltas are converted from Winit physical pixels to Iced logical
pixels using the window's current viewport scale. Discrete wheel lines and
application-level logical scrolling retain their original units. This prevents
precision gestures from multiplying their travel on scaled displays.

### Partial redraws on scaled displays

Each vector icon keeps its own geometry while its paths, color and size are
unchanged. Moving an icon still invalidates both positions. This lets a
scrolling transcript leave stationary controls out of the damage region.

In the TinySkia fallback a draw call borrows one clip mask. Only paint
crossing a clip edge requires a mask. The next clipped operation checks
the physical rectangle and restores its own clip after nested groups.
The renderer drops this state before returning the borrowed surface.

For cached text, the damage calculation accounts for horizontal and
vertical alignment around the provided anchor. The renderer also checks
the final glyph bitmap against both the text clip and the current layer,
including the fixed composer. Pixel tests compare partial updates and
deletions with full redraws at 1×, 1.5× and 2×.

For a solid opaque background, a damaged rectangle strictly inside its
interior can be filled directly. The renderer keeps a margin for borders,
rounded corners and antialiasing. Subpixel edges use the existing clip
mask. Gradients, translucent fills, small-radius borders that require an
intermediate pixmap and damage near an edge still replay the whole shape.
The renderer tests compare output bytes on both paths. Run the optional
`opaque_quad_narrow_damage_cpu_diagnostic` test with `--ignored --nocapture`
to inspect background fill cost separately from total frame time.

### Precision input while output continues

A full-screen line feed can arrive between a touchpad event and its delivery
to the transcript. The reader keeps the queued displacement if the increases
in retained rows, history pushes, history revision, full-screen scrolls and
physical row revision agree. The check uses fixed-size counters, independent
of the amount of retained history.

A partial region scroll, a trim combined with an append or an ownership
change still invalidates the old request. Session, pane, command, mouse mode
and projection checks remain in force. Clicks, selections and PTY input never
use this exception for relative motion.
