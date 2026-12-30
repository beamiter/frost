# Shared core source snapshot

The application pins `jterm_core` to an exact Git revision in `Cargo.toml` and
`Cargo.lock`. `scripts/materialize-shared-core.sh` fetches that locked dependency
for current builds without creating a sibling checkout.

## Updating the production Git revision

Keep the regular and dev dependency pins, `Cargo.lock`, the Git allowlist in
`deny.toml`, and the revision in the root README in sync. Record the verified
commit, tree and Nix hash in `packaging/jterm-core-production.json` and update
`frontend_core_revision` in `vendor/host-adapter-bundle.json`. Preserve the
adapter's original base revisions. From the repository root, run

```sh
python3 tools/check-host-bundle.py
python3 scripts/sync-provider-inputs.py --check
```

The provider manifest freezes both root Cargo files, even when no provider
dependency changes. If only their SHA-256 values changed, review the diff,
then run

```sh
python3 scripts/verify-provider-sources.py --refresh-hashes
git diff -- scripts/provider-acceptance/source-manifest.json
python3 scripts/sync-provider-inputs.py --check
```

Commit the two updated hashes with the pin. If fixture package identities
changed, follow the [provider lock synchronization procedure](../docs/provider-input-preflight.md)
before committing.

## Updating the historical archive

The SHA-256-verified archive is a historical snapshot for path-based consumers
and test fixtures. Its revision can differ from the current Git dependency.
Check `jterm-core-revision` and `jterm-core-origin.json` for the archive's
published Git provenance. For path-based builds, the helper extracts the
snapshot next to the application and preserves existing sibling checkouts.

When updating the historical archive, regenerate the deterministic snapshot with
`scripts/package-shared-core.sh /path/to/exact-published-core`. The source
directory must contain the exact published commit without local edits. Commit
the archive, its `.sha256` file, the revision, and the updated origin metadata
together. The archive contains Cargo files, README, source, runtime, scripts,
tests and assets. It excludes Git history, build output, user sessions and
credentials.
