# Release Process

For maintainers cutting a release.  Cabin follows [semantic versioning](https://semver.org).

## Update versions

Every release crate inherits its version from the root workspace, so the version string lives in the
root `Cargo.toml`.  Replace the old version with the new one everywhere it appears there - the
`version` under `[workspace.package]` and the `version` pin on every `cabinpkg`/`cabinpkg-*` entry
under `[workspace.dependencies]`.  Leave the per-crate `crates/*/Cargo.toml` files alone; they use
`version.workspace = true`.

For example, to bump the workspace from `x.y.z` to `a.b.c`, replace every matching workspace version
pin:

```sh
perl -0pi -e 's/version = "x\.y\.z"/version = "a.b.c"/g' Cargo.toml
```

This is only an example bulk edit.  Check the resulting `Cargo.toml` diff before continuing; if it
changed any non-Cabin dependency version, revert that hunk and edit the remaining version pins by
hand.

Confirm nothing was missed, then refresh the lockfile:

```sh
# updates Cargo.lock
cargo check
cargo update --workspace --manifest-path api/Cargo.toml
cargo update --workspace --manifest-path fuzz/Cargo.toml

rg 'x\.y\.z'  # must not show Cabin workspace version pins
```

## Check binary notices

`cargo dist-package` generates each archive's `THIRD-PARTY-NOTICES.txt` from the locked dependencies
of its target and the license files they ship. `cargo dist-check` generates it again to compare, and
stops if the binary names a crate that it lacks. Both also stop at a license outside the accepted list,
a missing license text or a new crate with native code; CI and `cargo ci` check that for all targets
with `cargo dist-notices`. Use the same checkout and Rust toolchain for the build, packaging and archive
check.

Code copied into a crate from another project can need a notice that the crate's license files lack.
`bundled-notices.txt` in `crates/xtask-dist/src/` holds those notices. `cargo dist-notices` stops when
the sources of a linked crate say something new about code from elsewhere. Read the lines it prints in
the crate's sources, add a notice if the copied code's license asks for one, and record the lines as
read:

```sh
cargo dist-notices --accept-origins
```

The command knows copyright lines, common phrases and links to source files in common languages. Phrases
such as "taken from" count only with an address, a code span or a word such as "library" after them on the
same line, or an address on the next one. So it misses a bare name ("taken from zlib"), other wording,
tables generated from someone's data, and copies that no comment mentions. For each crate that is new or
was updated since the last release, look for those in its sources.

## Measure the release builds

The "Release builds" workflow measures these ways to build the release binary, each on the target it
is for, and publishes nothing:

| Label | LTO | Codegen units | Profile-guided |
| --- | --- | --- | --- |
| a | thin | default | no |
| b | thin | 1 | no |
| c | fat | 1 | no |
| d, e, f | as a, b, c | as a, b, c | yes |

Archives ship `a`, the workspace's release profile. Measure again after a new major LLVM in the Rust
toolchain, or after a change to what Cabin spends its time on. The run takes a few hours and does not
hold up a release:

```sh
gh workflow run release-builds.yml --ref main                 # every target
gh workflow run release-builds.yml --ref main -f target=aarch64-apple-darwin
gh run rerun RUN --failed                                     # failed jobs and what follows them
```

A build must take at most 95% of the time of `a` in two separate jobs, and at most 97% of the time of
each simpler build that also qualifies. A profile-guided one must do so against the same build without
a profile too. The rest of the rules are at the top of `crates/xtask-bench/src/evaluate.rs`. The run's
summary names the selected build of each target, why the others lost, and whether the saved profile
gave the same binary again.

`cargo dist-build` makes one of the builds on its own target and leaves it where `cargo dist-package`
takes it from. `target/dist-build/record.json` then names the source, the flags and the digests. Such
a build is for trying one out: it also follows your own Cargo configuration, which the workflow's
runners do not have. The workflow keeps its profiles as artifacts for 30 days; `--profile` builds from
one of them instead of training, which needs the same source and toolchain:

```sh
rustup component add llvm-tools  # for d, e and f
cargo dist-build --target x86_64-unknown-linux-gnu --config e
cargo dist-build --target x86_64-unknown-linux-gnu --config e \
  --profile target/dist-build/merged.profdata
```

## Run all required checks

Run `cargo ci` on the committed version-bump branch before merging. It checks changes relative to
`main`, so running it on `main` after the merge would skip the checks:

```sh
cargo ci

# This is the real pre-flight gate: it packages and verifies every crate without uploading.
cargo publish --workspace --dry-run --allow-dirty
```

Commit the version bump (including `Cargo.lock`) and open a pull request, both titled exactly
`chore: release X.Y.Z`: that title starts the archive check below.  Land it through the merge queue
like any other change.  CI validates the pull request and its
merge-group run; workspace validation does not rerun after the merge, so once the queue merges it
the release commit on `main` is the validated one.  (The main push still runs CodeQL, and the
version bump matches the registry filter, so it also deploys the registry Worker - both are normal.)

## GitHub release

Tags are bare semver with no `v` prefix, matching every prior release, and must equal the
workspace version: the dist workflow refuses any other tag, and the release workflow refuses a tag
on a commit `main` does not carry, such as the release commit from before its squash merge.

Once the release commit is on `main`, the "Release archives" workflow builds and checks every
archive of it. Pull requests skip macOS, so this is the first run that covers all targets. Find its
run by the commit's title and wait until it is green:

```sh
gh run list --workflow release-archives.yml
gh run watch RUN --exit-status
```

If that run was skipped, or if the release needs a later commit, check the current `main` instead.
`RUN` is then the number at the end of the URL that the first command prints:

```sh
gh workflow run dist.yml --ref main
gh run watch RUN --exit-status
```

Then tag the commit that the green run built:

```sh
git fetch origin
git tag X.Y.Z "$(gh run view RUN --json headSha --jq .headSha)"
git push origin X.Y.Z
```

Pushing the tag triggers `.github/workflows/release.yml`, which calls the dist workflow, builds the
supported binary archives, runs each archive's binary on its own platform, attests them with GitHub
artifact attestations, and creates a published GitHub release with auto-generated notes and the
binary archives.  Then check that a published archive's attestation verifies:

```sh
gh release download X.Y.Z --repo cabinpkg/cabin --pattern 'cabin-X.Y.Z-x86_64-unknown-linux-gnu.tar.xz'
gh attestation verify cabin-X.Y.Z-x86_64-unknown-linux-gnu.tar.xz --repo cabinpkg/cabin
```

## crates.io release

Publish the whole workspace:

```sh
cargo publish --workspace
```

This publishes all crates (`cabinpkg` and the `cabinpkg-*` libraries), ordered automatically by
their dependency graph - no per-crate commands needed.
