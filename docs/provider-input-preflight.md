# Provider input synchronization and preflight

The provider acceptance fixtures must resolve the same package identities as
production and compile the reviewed provider sources. A matching package name or
compatible version range is insufficient: the identity is the complete
`(name, version, source, checksum)` tuple. The production `Cargo.lock` is the
authority for the fixture graphs; synchronization never upgrades production.

## Evidence and the repair boundary

This review starts at master
[`d88471cd125ec7f3e3680b841d51a4de833fe76e`](https://github.com/beamiter/frost/commit/d88471cd125ec7f3e3680b841d51a4de833fe76e).
Keep the following observations separate when interpreting CI:

- The requested historical provider failure is
  [run 46565419223, job 142362989163](https://github.com/beamiter/frost/actions/runs/46565419223/job/142362989163).
  The run's head SHA is `a9d142a5f05230196a4d26527b5b85484752660e`;
  checkout actually tested the synthetic PR merge
  `27b314ed188643f26e83485be12b0abae0ee53c7` with master
  `3fdc3e3575bb5235817d2595b16ec9a69d68eff3`. At 11:01:51 on
  2026-12-01 (UTC+08:00), `verify-provider-sources.py` failed its exact identity
  assertion. The native build, ignored native tests, and Sway execution were
  skipped.
  Its independent fixture retained `smallvec 1.16.3` and `log 0.4.34` while the
  production lock selected newer identities. Failing before native execution is
  the correct outcome for that input mismatch.
- Commit
  [`f95495fed5a0aa9dfbecc9c04483f9f6ee200967`](https://github.com/beamiter/frost/commit/f95495fed5a0aa9dfbecc9c04483f9f6ee200967)
  already synchronized both checked-in provider locks and moved the identity
  check before native package installation. Do not reapply the old dependency
  bump on top of current master.
- At master `38046b4e5cecfa45b3590275870fc79c1f229bce`,
  [run 46580808218, job 142414582030](https://github.com/beamiter/frost/actions/runs/46580808218/job/142414582030)
  succeeded: the preflight covered 70 source files and two fixture locks,
  three X11 tests and three Wayland tests passed, and the real winit/Sway
  acceptance command succeeded. The job uploaded 108 evidence files. This is
  actual hosted native evidence for that SHA.
- At the reviewed master, production and both provider fixture locks already
  agree on `smallvec 1.16.6` and `log 0.4.35`. The remaining input failure is the
  frozen hash of the production `Cargo.toml`.
  [Run 46588895886, job 142441517666](https://github.com/beamiter/frost/actions/runs/46588895886/job/142441517666)
  failed at 14:18:06 (UTC+08:00) with
  `Cargo.toml: production manifest SHA-256 changed`. Its expensive build and
  native execution steps were skipped; the earlier successful SHA does not
  establish acceptance of this newer master.
- Commit
  [`fba3616d16537167ade7eab10f557c4e319fc579`](https://github.com/beamiter/frost/commit/fba3616d16537167ade7eab10f557c4e319fc579)
  changed the four shared-core revision declarations from `b7154e35...` to
  `12644b1b...`. The frozen manifest hash still describes the previous revision.
  That source-drift failure is independent of Rust formatting and of the
  proposed `tiny-skia`/`sha2` upgrades.

PR #35 was closed without merging on 2026-12-01. Its dependency upgrade branch
is not the latest master. The historical run head, synthetic PR checkout,
successful later master, and current master are distinct inputs.

The checked-in package identities at the reviewed master are:

| Package | Version | crates.io checksum |
| --- | --- | --- |
| `log` | `0.4.35` | `5d15f86d12da44cd8d4ec3c73984537eb7f4cadcb9776a575a0a8a05ca11005c` |
| `smallvec` | `1.16.6` | `3244542535d5de959d90ec55d1b5ff0fd2bb7b1310223907d5f11932847f7b59` |

Both use `registry+https://github.com/rust-lang/crates.io-index`. The relevant
files are `Cargo.lock`, `scripts/provider-acceptance/Cargo.lock`, and
`scripts/provider-acceptance/smithay-tests.lock`.

Before this repair, the frozen production manifest SHA-256 was
`3f798d19e811e25ad8010a577cf71e8b5c8afd44d4d5e39d9d5c9606b454eb8d`.
The reviewed master manifest has SHA-256
`a3945b80f2565e108a9bc53f921540447db76db0873857a738fbad77545d7e52`.
Refreshing this record acknowledges the reviewed shared-core declaration
change; it does not claim that the new core has passed native provider tests.

## Check first; write only after reviewing the inputs

The reusable entry point is `scripts/sync-provider-inputs.py`. Its default
operation is read-only, equivalent to `--check`:

```sh
python3 scripts/sync-provider-inputs.py --check
python3 scripts/test-provider-sources.py
python3 scripts/test-provider-sync.py
```

The check validates both fixture locks against production and validates the
frozen source inventory and hashes, including production/fixture lock digests,
the independent fixture manifest and source, the patched winit host, and the
test preparation helpers. The reviewed repair expands the inventory from 70 to
299 files. The check does not invoke Cargo, download dependencies, or rewrite
the reviewed manifest. It is suitable for every change to production
manifests/locks, provider patches, and test helpers, including dependency bot
changes that touch only the root lockfile.

The main CI has an independent **Provider input preflight** job, so a failure
in an unrelated Rustfmt or test job does not prevent this check from running.
The native provider workflow also runs it immediately after checkout, before
shared-core materialization, package installation, and native builds. Both
workflows retain the candidate SHA and preflight logs as artifacts on failure.

When a production dependency update is intentional, review its manifest, lock,
and provider source diff before synchronizing:

```sh
git diff -- Cargo.toml Cargo.lock vendor scripts/provider-acceptance \
  scripts/native-desktop-smoke.py scripts/native-clipboard-owner.c
python3 scripts/sync-provider-inputs.py --write
git diff -- Cargo.lock scripts/provider-acceptance
python3 scripts/sync-provider-inputs.py --check
```

The explicit write operation uses production-locked packages as resolver input
for the standalone fixtures. Cargo still resolves each fixture's actual
dependency graph; a production lock is not copied into the fixture and
accepted as its final graph. Resolution occurs in temporary workspaces. It
checks that Cargo selected the reviewed local provider paths, verifies a
second metadata invocation with `--locked`, and validates the resulting
identities before installing either fixture lock and refreshing the source
manifest. An unavailable crate, an incompatible manifest requirement, or an
identity outside production is a failure, requiring a deliberate dependency
review.

To prohibit network access during explicit synchronization, use:

```sh
python3 scripts/sync-provider-inputs.py --write --offline
```

This needs the appropriate registry/index/source cache. Without `--offline`,
Cargo may fetch missing inputs; it still must resolve a graph accepted by the
production identity verifier. The default check is always offline.

Cooperating write invocations use a repository lock. The script checks that
reviewed inputs did not change during resolution and that its output files
still match the saved originals before replacement. Each changed output file
is written to a temporary file, flushed, and atomically replaced. If a write
or final validation raises an exception, including `KeyboardInterrupt`, it
attempts to restore the saved bytes for every output it touched. This is
per-file atomic replacement with rollback on caught failures; it is not an
atomic multi-file transaction across a process kill, power loss, or failed
rollback write. Run `--check` after an interrupted operation before using the
fixture.

The narrow hash-refresh entry point remains available after reviewing a source
or production-manifest change:

```sh
python3 scripts/verify-provider-sources.py --refresh-hashes
python3 scripts/verify-provider-sources.py
git diff -- scripts/provider-acceptance/source-manifest.json
```

Hash refresh is permitted only after lock identity checks pass. CI uses the
read-only path; it must never refresh expected hashes to turn drift into a pass.
Reviewing the source change is still required even when a replacement hash can
be calculated automatically.

The fixture package itself is the sole allowed identity outside production in
`scripts/provider-acceptance/Cargo.lock`. The isolated Smithay test workspace
adds no extra identity. Exact checksum/source comparison remains mandatory,
including when version numbers are unchanged. Native builds continue to use
`--locked`; preflight cannot substitute for Cargo's graph resolution.

## Independent manifests and toolchains

`scripts/provider-acceptance/Cargo.toml` declares its own `[workspace]`. Root
`cargo fmt`, `cargo check`, and `cargo test` do not cover it automatically. The
Smithay lib-test workspace is generated outside the checkout by
`scripts/prepare-provider-tests.py` and has its own checked-in lock template.

Use `scripts/isolated_cargo.py` for standalone Cargo commands. Cargo discovers
configuration from its working directory even when `--manifest-path` points
elsewhere; this wrapper prevents root integration patches from leaking into
the isolated fixtures. It preserves normal user Cargo configuration and lock
enforcement.

Frost's `rust-toolchain.toml` specifies `stable` with `rustfmt` and `clippy`.
The root package does not declare a separate `rust-version` baseline. Record
the concrete toolchain used for each acceptance run, rather than interpreting
the moving `stable` name as a fixed version:

```sh
rustc -vV
cargo -V
rustfmt -V
python3 --version
cargo fmt --all -- --check
python3 scripts/isolated_cargo.py \
  --manifest-path scripts/provider-acceptance/Cargo.toml fmt -- --check
python3 scripts/isolated_cargo.py \
  --manifest-path tools/native-feedback-harness/Cargo.toml fmt -- --check
```

The job name is not sufficient evidence of the failed command. On master
`fba3616d16537167ade7eab10f557c4e319fc579`, the job named **Rustfmt** in
[CI run 46583353416, job 142423139936](https://github.com/beamiter/frost/actions/runs/46583353416/job/142423139936)
failed earlier in `scripts/test-files-follow.py`: its Rust stub lacked
`PreviewPanel.notebook`, `PreviewPanel.release_keyboard`, and
`TerminalApp.reference_eva_dock`. The subsequent **Check formatting** step was
skipped. Those logs establish a stale test harness, not a rustfmt diagnostic.

In this repair, a direct `cargo fmt --all -- --check` on the reviewed
`d88471cd...` checkout independently identified formatting drift in ten Rust
source files. The corresponding change applies rustfmt in a separate
format-only commit. This direct result is distinct from the earlier CI job's
skipped formatting step; the pre-existing stale harness, golden replay, and
Clippy failures require their own fixes and are not covered by this repair.

An actual rustfmt failure concerns Rust source layout. Source hashes concern
exact reviewed bytes. Dependency identity failures concern resolved package
provenance. Report each failing command with its own log; neither a format-only
fix nor a harness repair establishes native acceptance.

## Locked build and native acceptance commands

After installing the native packages listed in
`.github/workflows/native-provider-acceptance.yml`, build the real host and both
provider test targets:

```sh
python3 scripts/sync-provider-inputs.py --check
provider_test_parent=$(mktemp -d)
python3 scripts/prepare-provider-tests.py \
  --output "$provider_test_parent/smithay"
python3 scripts/isolated_cargo.py \
  --manifest-path scripts/provider-acceptance/Cargo.toml build --locked
python3 scripts/isolated_cargo.py \
  --manifest-path scripts/provider-acceptance/Cargo.toml \
  test --locked -p clipboard_x11 --lib --no-run
python3 scripts/isolated_cargo.py \
  --manifest-path "$provider_test_parent/smithay/Cargo.toml" \
  test --locked -p smithay-clipboard --lib --no-run
```

The preparation step retains the reviewed example-only dev-dependency omission
and compares resolved provider-specific features with the actual fixture host.
It does not claim full production-application feature unification. A successful
`--no-run` command establishes compilation/linking only.

Run the native workflow on the exact candidate SHA, retaining its existing
execution assertions. It starts a disposable Xvfb instance and requires
**three passing X11 tests**, runs the
isolated Smithay tests and requires **three passing Wayland tests**, then
exercises the mapped winit host on disposable Sway. Build/source identities,
linked binary hashes, native timelines, screenshots, and logs are retained as
artifacts even when a later step fails.

Keep all existing admission, completion, cancellation, byte-cap, reader-close,
idle CPU, latency, and teardown assertions. A missing display/tool, missing
test, expired process deadline, or failed native assertion remains a failure.
Do not infer that these tests ran from a preflight pass, a prior SHA's green
run, or a job that skipped the execution steps.

## Validation of this synchronization repair

The actual production-seeded `--write` operation completed using
`rustc`/`cargo 1.100.1`. Both generated fixture locks were byte-for-byte equal
to their already synchronized checked-in versions, and the production
`Cargo.lock` was unchanged. The write refreshed the source inventory and
hashes; the read-only preflight then passed with 299 source files and two
fixture locks.

This establishes successful resolver-driven reconciliation and offline input
verification. It does not establish native execution for the resulting
candidate, all-target compilation, full golden replay, or a green full CI
matrix. Record those outcomes against the final commit SHA and its actual
job logs separately.

## Why dependency upgrades remain separate

[Dependency PR #36](https://github.com/beamiter/frost/pull/36), reviewed at head
`7c46e7bcaf5aa44c1675a9e04423eb5992e08f7c`, proposes `tiny-skia 0.12.0` and
`sha2 0.11.1` among other updates. Neither upgrade is needed for the provider
identity repair.

### tiny-skia: a real cross-crate type boundary

Production pins `tiny-skia =0.11.4`. The vendored `iced_tiny_skia` still requires
`tiny-skia 0.11`; its public `Renderer::draw` accepts `tiny_skia::PixmapMut` and
`tiny_skia::Mask`. The test
`eva_companion::tests::native_iced_software_raster_all_skins_and_poses` constructs
those objects using Frost's direct dependency and passes them into that
renderer. The PR's lock diff contains both `0.11.4` and `0.12.0`. Those packages
define different Rust types, so changing only the direct dependency breaks
this boundary even when the type names match.

This boundary failure was also observed in actual hosted CI:
[run 46583819574, Tests job 142424679857](https://github.com/beamiter/frost/actions/runs/46583819574/job/142424679857)
checked out PR merge `102ae069dac5e160f1fc3fc12ca869a6b01bcb43` and used
`rustc 1.100.1`. Its `E0308` diagnostic at `src/eva_companion.rs:3547` identifies
the `0.11.4` versus `0.12.0` `PixmapMut`/`Mask` mismatch. This is a recorded PR
compile failure, not a local reproduction or a failure on unchanged master.
A coordinated upgrade needs the renderer consumer graph, compile checks, and
existing raster tests.
The [upstream 0.12.0 changelog](https://github.com/linebender/tiny-skia/blob/v0.12.0/CHANGELOG.md)
also describes drawing changes and an added start-radius argument to
`RadialGradient::new`; upstream release compatibility needs separate review.

### sha2: replay evidence and the toolchain baseline

Frost's direct `sha2 =0.10.9` dependency is a dev-dependency used by the frozen
title/color replay transport. These helpers verify compressed input hashes,
streamed canonical bytes, record counts, and bounded decoding. Neither
provider fixture lock contains `sha2`, so changing it cannot repair provider
`log`/`smallvec` identities.

The [upstream sha2 0.11.1 manifest](https://github.com/RustCrypto/hashes/blob/sha2-v0.11.1/sha2/Cargo.toml)
specifies Rust 1.88, edition 2024, `digest 0.11`, and `cpufeatures 0.3`. The
proposed Frost lock retains the shared core's `sha2 0.10.9` while adding the new
direct version. That is a dependency/API/toolchain review, not evidence that
the SHA-256 algorithm or frozen expected digests should change.

The same [PR Tests job](https://github.com/beamiter/frost/actions/runs/46583819574/job/142424679857)
also reports nine `E0277` diagnostics: the resolved digest output `Array` lacks
the `LowerHex` implementation required by `format!("{:x}", ...)` in the
title/color transport and worker helpers. With the one renderer error, the
Frost test binary failed compilation with ten errors, so its golden replay
tests did not run. A separate migration must adapt the lowercase hex encoding
without changing the expected hash values, then run the existing replay
wrappers and negative tests. A successful release binary build cannot cover
these dev-dependency and test-only paths.

For a separate upgrade candidate, retain the original evidence hashes and run
the actual wrappers and malformed-stream tests:

```sh
cargo check --locked --all-targets
cargo test --locked native_iced_software_raster_all_skins_and_poses
cargo test --locked title_original_production_golden
cargo test --locked frozen_original_color_full_state
cargo test --locked title_replay_transport
cargo test --locked color_replay_transport
```

These are required verification commands for that future candidate. Their
presence here is not a claim that dependency upgrades or those full replay
tests have been executed in this synchronization repair.

## Local validation of this repair (2026-12-01)

On the reviewed `d88471cd...` base plus this patch, Rust/Cargo 1.100.1
completed the following checks:

- `test-provider-sources.py`: 15 offline input-identity regressions passed.
- `test-provider-sync.py`: 19 synchronization, rollback, path-selection and
  Smithay workspace regressions passed. Cargo resolution is mocked in the
  orchestration unit tests; the following independent experiment uses real Cargo.
- `test-cargo-test-artifact.py`: all 8 existing artifact-discovery tests passed.
- Real `sync-provider-inputs.py --write`, followed by `--write --offline` and
  `--check`, passed. All three original lockfiles stayed byte-for-byte unchanged.
- A disposable checkout was seeded with the actual old log 0.4.34 and smallvec
  1.16.3 versions and checksums in both fixture locks. Read-only preflight rejected
  them. Real Cargo `--write --offline` restored both locks to the production
  identities, preserved the production lock, and a second synchronization
  changed no output bytes.
- The independent host passed `check --locked` and `build --locked`.
- `prepare-provider-tests.py` copied 17 unchanged Smithay source files and
  matched the four required provider feature sets. Both X11 and Smithay
  `test --locked --lib --no-run` completed successfully.
- Root `cargo fmt --all -- --check` and the independent provider fixture
  `fmt -- --check` passed after the separate formatting correction.

These are local source, resolver and build results. They do not establish
execution of the six ignored native tests or a real Sway host on the final
commit. Those results must be taken from that commit's hosted workflow logs.

Before publication, master advanced to
`d2f8edeef914eec0995666ffe4a0020daa093cb8` through a family-core pin update
and its existing manifest-hash refresh. This repair was rebased onto that
commit, preserving the new `5e8ccc642516810c90622a7f793af10a5d0a3537` core
revision and its production lock. Both fixture locks still matched production
without byte changes. The 42 Python tests, real offline synchronization and
root formatting check were repeated after the rebase. The expanded manifest
records the new production inputs, rather than restoring the earlier core pin.
