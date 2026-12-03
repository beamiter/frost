# Native input event transport

A task-private synthetic input check proved that a 170-byte command arrived in
Bash as 164 bytes. Read-only PTY size sampling did not show a resize during a
separate successful run. A later bounded in-memory observer localized a new
170-to-169-byte failure: Winit received all 170 bytes, the Iced subscription
missed one space at offset 43, and encoded input, enqueue, actual PTY writes
and Bash history all contained the same 169 bytes. Native Enter ownership did
not consume a key. The append operation still succeeded because the missing
space did not invalidate the shell syntax, so an execution-effect assertion
alone is insufficient evidence of byte integrity.

The same run logged one `iced_futures::subscription::tracker` inbox-full
warning. The original six-byte failure also logged inbox-full warnings. Iced
0.14's subscription tracker used a 100-event channel and synchronous
`try_send`; full queues discarded events after logging a warning. A consumer
briefly delayed by renderer/application work could therefore lose keyboard
bytes before Frost's own input admission or PTY queue saw them.

Frost vendors the locked `iced_futures` 0.14.0 package. Its subscription
inbox preserves admitted keyboard, modifier, focus, IME and mouse events in
one FIFO. Admission reserves the entire broadcast before cloning it to the
listeners. The tracker allows at most 8,192 retained event copies and 16 MiB
of accounted event storage across its listeners. Dequeue, cancellation and a
closed output consumer release the reservations. The downstream sink retains
its existing backpressure. Cancellation is polled during both the input wait
and a backpressured output send. [Tracker admission](../vendor/iced_futures/src/subscription/tracker.rs)

Exhausting either subscription budget synchronously latches a process-wide
input fault before cancelling native listeners. Subscription replacement and
context changes keep that fault latched. Frost rejects pending application
input, including a Return already delivered downstream, and fences admission,
queue draining and the final nonblocking PTY write. Bytes accepted by the
kernel before the fault may already be executing. The persistent fault page
requires an explicit close action that warns about running jobs and unsaved
editor changes. Recovery requires a new process. Independent timer wakes and
reserved fault-page pointer, button and paint capacity keep that close action
reachable. [Input gate](../vendor/iced_futures/src/subscription.rs) ·
[Host reducer and fault view](../src/main.rs) · [PTY boundary](../src/pty.rs)

The Winit adapter separately admits at most 4,096 retained native events and
8 MiB of accounted storage. Its action proxy shares 256 in-flight action
slots and 256 cancellable waiter registrations across clones. Leases remain
held while actions move into deferred batches. These source-enforced limits
cover the indicated retained event scopes. Total process RSS, OS event queues
and the heap size of generic `Action<T>` payloads require separate accounting
and measurements. [Native event budget](../vendor/iced_winit/src/event_budget.rs) ·
[Action proxy](../vendor/iced_winit/src/proxy.rs)

The earlier ordered-inbox candidate used an unbounded channel. In its
controlled 65,536-event non-input experiment, process RSS grew from
approximately 2.8 MiB to 10.8 MiB. Cancellation released that stream and kept
its events out of the next generation, while the allocator retained the RSS
pages. Those historical observations describe the earlier implementation.
Current budget tests exercise the finite inbox boundary, oversized IME
admission, atomic multi-listener broadcast, reservation release and permanent
fault state. The real PTY regression also checks an already-delivered Return
and a write blocked behind kernel backpressure. Whole-process memory bounds
and immediate RSS return after release remain unmeasured by those tests.
[Subscription regressions](../vendor/iced_futures/src/subscription/tracker_tests.rs) ·
[Real PTY overload regression](../src/native_overload_tests.rs)

The input-preservation tests leave the consumer unpolled during each burst. The
unmodified upstream tracker delivers only 101 of 170 keyboard events and 101
of 4,096 mixed events. Current tests require the admitted bursts to retain
their exact order and content, and require cancelled or disconnected
subscriptions to release their inboxes. Test CI runs these dependency tests
explicitly before the application's test suite.

The temporary native memory observer is kept only in task evidence, not in
production source or logs. Original failed input/history artifacts remain
available. The earlier input-preservation candidate passed the unchanged
2ms 170-byte command with an exact post-outcome Bash history comparison. It also passed
the original non-DEBUG Chat native matrix: real Stop and same-shell recovery,
four-line heredoc, long wrapped input, foreground stdin/TUI, mode switch,
focus, reading anchor, resize and split checks. The same candidate preserved
the unique companion's dense-output avoidance and safe clear/return behavior.

That candidate passed strict application all-targets/all-features Clippy,
dependency all-targets Clippy and the 1,959-pass/0-fail/3-ignored debug bin
suite. Its five transport tests and two dependency doctests passed separately.
The provider source/lock subset and font-stack checks passed in that record.
Native clipboard/provider acceptance has its own gates.

The four-case real Wayland IME protocol run recorded with that candidate
remains unverified. Both the initial attempt and the single retry after additional human approval were
refused by automatic review before any test process started. No further
attempt, route change or test on a replacement binary was made. The unit
transport test includes IME preedit and commit events, but does not stand in
for that desktop gate or physical keyboard/IME testing. No 1:1 visual or
unbounded-input guarantee is inferred from these bounded checks.
