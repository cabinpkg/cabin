# AGENTS.md

Cabin is a pre-1.0, Cargo-inspired, but not Cargo-compatible, package manager
and build system for C/C++, implemented in Rust. Use Cargo vocabulary only
when the C/C++ semantics match.

Evaluate intended behavior against user-facing contracts, explicit requirements,
security invariants, and applicable external specifications. Code and tests are
evidence of current behavior, not proof that the behavior is correct.

## Scoped instructions and canonical docs

- Read `crates/AGENTS.md` before changing `crates/`. Before changing
  `crates/cabin/`, also read `crates/cabin/AGENTS.md`.
- Read `api/AGENTS.md` before changing `api/`; it routes registry
  work to the owning module and names the registry-specific checks, which
  `cargo ci` does not cover.
- Read `website/AGENTS.md` before changing `website/` or `docs/`; those paths
  share the website verification gate. `docs/` contains the canonical Markdown
  rendered by the website.
- Read `.github/AGENTS.md` before changing GitHub Actions workflows or other
  `.github/` configuration.
- Use `RELEASING.md` for release procedure. Do not infer release policy from
  CI or change binstall, publishing, or release workflows during
  unrelated work.

## Working rules

- Resolve incompatible interpretations before coding. State any assumption
  that materially affects the result.
- Do not modify `AGENTS.md` unless explicitly requested, or unless the current
  change would otherwise make an existing instruction factually incorrect.
- Make the smallest coherent change required. Do not refactor, reformat,
  clean up, or remove unrelated code, including pre-existing dead code.
- Proactively fix concrete, reproducible, low-risk bugs discovered during
  other work. At the next safe point, create a separate worktree and PR
  for unrelated fixes. Complete the normal checks, review, merge queue,
  and cleanup without asking for approval. Do not merely report such
  bugs at session end. Keep the original task moving. If a fix is
  uncertain, invasive, or conflicts with ongoing work, report it instead.
- Prefer existing repository mechanisms and maintained upstream tools,
  libraries, and platform features over repository-owned replacements. Do not
  reimplement or compatibility-port third-party semantics merely to remove a
  dependency, runtime, or implementation language.
- If exact behavioral parity with an external tool is required, use that tool
  as the source of truth rather than cloning its behavior. Owning a replacement
  parser, linter, formatter, protocol implementation, or compatibility layer
  requires explicit maintainer approval.
- Reuse existing code and patterns. Within Cabin-owned Rust code, prefer
  direct implementations over speculative abstraction, configuration, or
  flexibility.
- When documentation, tests, and code disagree, investigate the discrepancy
  against current requirements, public contracts, and security invariants.
  Do not dismiss a substantiated correctness or security finding merely
  because existing behavior was intentional or described as "by design".
  Report material discrepancies in the final reply.
- Before finalizing a change, review the complete diff for code,
  configuration, helpers, files, or dependencies that can be removed or
  simplified without changing the intended behavior.
- Treat review comments as findings to evaluate, not requirements to
  implement. Fix security issues, supported-path correctness bugs, and
  documented contract violations. Do not expand the design solely to handle
  speculative edge cases or make behavior theoretically complete.
- Complexity must be proportional to the failure being prevented. Do not add
  state, reconciliation, lifecycle tracking, or cleanup machinery for rare
  combinations of transient failures unless they can cause a security issue,
  data loss, or a realistic user-visible correctness failure.
- Prefer reducing the state space or simplifying an invariant over adding
  logic to make every possible state behave perfectly. Once supported
  behavior is correct and secure, stop.
- Prefer raw string literals for multi-line embedded text in Rust,
  especially TOML, JSON, and C/C++ source code in tests. Avoid long
  escaped strings with repeated `\n` and `\"` sequences. Keep small
  fixtures inline; use separate files when size or reuse justifies them.
  Preserve exact string contents, including whitespace and trailing
  newlines, when converting existing strings.
- Do not implement unrequested features solely to satisfy a roadmap or a
  historical plan. Determine supported behavior from code, tests, and current
  public documentation. Unknown future syntax must use generic
  `deny_unknown_fields` or clap unknown-flag diagnostics, not tailored
  rejection arms.
- Keep C first-class alongside C++. Changes to planning, manifests, flags,
  toolchains, Ninja output, packaging, lockfiles, metadata, and related docs
  must cover both languages, including fixtures.
- Keep generated and machine-readable output deterministic, with ordering and
  normalization consistent with relevant public contracts and tests.
- Add focused tests that detect a concrete behavioral regression. Prefer the
  lowest useful layer; add CLI integration coverage when end-to-end behavior
  itself is the contract, not to duplicate unit coverage. Do not test
  implementation text/layout, trivial derived behavior, or library/framework
  guarantees. Follow the portability rules in `crates/AGENTS.md`.
- Tests must not read `.github/` files or depend on a workflow path. Workflow
  moves or renames must not break the test suite.
- Scripted or repeated edits must verify that the expected pattern matched
  and the old form is gone.
- Claim verification only when an executed check could have detected the
  relevant failure. Report checks run and any relevant checks skipped.
- Do not edit `typos.toml` or add allowlist entries unless a reviewer asks;
  fix the spelling.

### Writing

These rules apply to all English written for Cabin: comments, proofs, tests,
messages, help, documentation, website copy, commits, pull requests, reviews,
and reports.

- Use plain English. State the fact, rule, or action first, and name the actor
  when it matters. Use concrete terms and familiar technical names. Leave out
  filler, rhetorical contrasts, vague qualifiers, and repeated explanations.
- Describe what the software does and what the reader needs to know. A comment
  explains a contract, constraint, assumption, failure mode, or reason that
  the code does not show. Do not restate what the code already shows, and
  delete a comment that only does that.
- State the rule and the conditions that determine the result. Separate
  examples from guarantees. Omit incidental details about current callers,
  counts, platforms, versions, and implementation choices. Keep the details a
  reader needs to act correctly or to verify a claim. If a set, order,
  default, or limit is itself the contract, state it exactly in the place
  that owns it.
- Keep implementation and task history in commits and pull requests. Mention
  past behavior only where a reader needs it to use, maintain, migrate, or
  verify the software. Preserve release notes and required records.
- Keep every condition, negation, exception, warning, and proof step that
  accuracy needs, however long the text gets. For a non-obvious correctness
  or safety claim, state the premises, the relevant cases, and why the
  conclusion follows. A proof may be written in prose.
- Check each claim against code, tests, user-facing contracts, or external
  specifications, any of which can be wrong. Do not guess at reasons.
  Distinguish measured results from estimates and unverified claims.
- In the final diff review, check changed English for accuracy, clarity,
  repetition, and unnecessary history. Ask whether a routine extension, such
  as another caller, platform, or key, could make the wording false while the
  contract stays the same.

## Cabin invariants

- `--target` selects the platform triple to build for. Do not use it for
  manifest-target selection. The build-output flag is `--build-dir`;
  `--target-dir` is not an alias.

## Stable contracts

- From 0.19.0 on, 0.x included, each release's documented contracts, and the
  data written under them, keep their meaning. Among them are manifests and
  configuration with their defaults, environment variables, lockfiles,
  package indexes, the stable registry protocol, package archives, vendor
  directories, stored credentials, installation state, the documented layout
  and ownership of build directories, installed CMake and pkg-config files,
  the build-script interface, documented commands and exit status, public
  diagnostic codes, and machine-readable output. Hosted registry storage
  follows the "Data policy" of `api/README.md` instead. Breaking a contract
  needs an explicit maintainer decision.
- For a change to one of them, author and reviewer name the readers and
  writers it affects, released Cabins included. Supported input gets another
  meaning only by opt-in. Compatible are fixing a security problem or a
  contradiction of the contract, and, as long as every other promise holds,
  adding a key, field or value that older Cabins refuse as unknown or ignore
  by contract, adding a field to the JSON a command prints, and accepting
  other input whose refusal no contract promises. When a fix refuses input
  that was accepted, name that input in the PR.
- An addition leaves existing pins, and packages that do not use it, usable
  in every release from 0.19.0 on that could use them. A release that would
  misread the addition must refuse it, by strict parsing or the format's
  version, before it acts on it. If that release then replaces what it
  refused and a user loses something by it, as with stored credentials on
  `cabin login`, the addition is a break. A focused test shows that supported
  old input keeps its meaning. If a released Cabin can meet the changed
  output, run the latest such release on it and report in the PR what it
  does. The document that owns the contract describes the new behavior, and
  the migration if users must act.
- Experimental interfaces, message wording that no document promises, the
  crates' Rust APIs, the contents of generated Ninja files, and caches and
  other internal state that Cabin rebuilds are not stable contracts. A Cabin
  must still not misread a cache that another version wrote.

## Repository automation

- Cabin-specific repository automation and orchestration belongs in private
  Rust `crates/xtask-*` crates run through cargo aliases; see
  `crates/AGENTS.md` "Repository automation (xtasks)".
- Do not reintroduce shell or Perl repository tooling. This restriction does
  not cover product or website source, npm scripts, `Dockerfile`, `demo.tape`,
  `demo.zsh`, devcontainer provisioning, or normal invocation/configuration of
  external tools.

## Checks

- Run `cargo ci` from the repository root. It scopes expensive checks to
  changes relative to `origin/main`.
- Changes under `docs/` or `website/` require the website gate defined in
  `website/AGENTS.md`. `cargo ci` runs it for those
  paths; run it manually if site output changes through another path.
- Changes under `api/` require the registry checks listed in
  `api/AGENTS.md`; `cargo ci` does not run them.
- Commit-message policy follows `@commitlint/config-conventional`; treat
  upstream commitlint behavior as authoritative. The generated squash-merge
  header must remain within its 100-character limit.

## Documentation sync

- Update public documentation when user-visible behavior, interfaces, or
  compatibility contracts change. Keep implementation-only reasoning close
  to the code, with focused tests or proofs for non-obvious invariants.
- Update `website/` in the same change, or identify the required follow-up,
  when changing product positioning, supported languages or platforms,
  installation, top-level commands, or package-page snippets.
- Migrations and removals can stale descriptions outside the code path.
  Check `docs/`, `CONTRIBUTING.md`, each affected example README and
  `examples/README.md`, and website copy. Update claims
  about the repository's current shape; leave durable upstream facts and
  policy alone.
- Keep public documentation focused on current user-visible behavior and
  contracts. Do not publish internal design plans, task ledgers, implementation
  diaries, or one-time validation transcripts as product documentation, and
  do not move obsolete design history into new public archive pages.
- When a change resolves a gap, remove stale TODOs, blockers, and claims
  where they occur. Preserve accurate distinctions between implemented,
  published, and verified behavior.
- Preserve user-facing compatibility boundaries, reproducible measurements,
  and migration guidance.
- Keep each fact in the one page that owns it: link there instead of
  restating it, though a short warning may repeat where the reader acts. The
  owning page keeps the contract, its rationale, and any recovery steps. Do
  not copy setting inventories, workflow job summaries, test lists, or source
  code into prose; a reader must not need the Rust or Terraform source to use
  Cabin.

## Git and pull requests

- All implementation work, including documentation changes, uses a dedicated
  temporary worktree, a branch, and a PR; never implement directly on the
  default branch. At task start, inspect existing worktrees and their status.
  Reuse a worktree only if it is already dedicated to the current task;
  otherwise fetch origin and create a new worktree with a fresh branch from
  origin/main. Do not switch, reset, or update a branch checked out in
  another worktree. Preserve unrelated changes: do not discard, overwrite,
  or commit them. Read-only investigation does not require a new worktree.
- Use one branch per PR. Each PR must be the smallest cohesive change that is
  independently buildable, testable, and reviewable. Split independent
  changes by default; keep changes together when a split would leave a
  broken, untestable, unsafe, misleading, or meaningless intermediate state.
- Define what each PR must deliver. It must be correct, safe, useful,
  and independently verifiable even if no follow-up ever lands. Keep
  fixes, tests, and documentation needed for that outcome in the PR.
  Put further improvements in separate PRs, even in the same files.
  Do not expand a PR just to reduce the number of PRs.
- Prioritize finishing the required checks and reviews for open PRs.
  When authorized, enqueue each PR as soon as it meets all requirements
  for queue entry. Do not wait for the rest of the task to finish.
- If work needs multiple PRs, state their order and responsibility. Handle
  dependent PRs sequentially: do not start or open a later dependent branch
  or PR until the current PR has no blocking review findings, is green,
  squash-merged, and origin/main is refreshed by fetching.
- Independent PRs may proceed concurrently in separate worktrees and
  branches, even in the same file. A shared path alone requires no owner
  release or user confirmation. Respect assigned responsibilities, explicit
  reservations, and holds.
- Before starting implementation and before opening or enqueueing a PR,
  fetch origin/main and inspect visible worktrees and local changes,
  handoffs, and all open PRs, including the merge queue and its order.
  Recheck affected work after relevant merges. Changes are independent
  only if either can land first and both remain correct together. Check
  behavior, interfaces, dependencies, and proof obligations across files.
- For actual or uncertain conflicts, preserve others' work and coordinate
  or sequence the affected changes. Continue independent work and resume
  blocked changes once you verify their prerequisites. Ask only for
  decisions or authorization still needed.
- Before enqueueing or merging any PR, independently check the current
  `main` Registry deployment and migration status. Do not rely on another
  session's checks or treat a skipped or superseded deploy as successful.
- If migrations are pending, a registry wipe is in progress, or the latest
  non-superseded Registry deployment failed, stop all merges and merge-queue
  submissions, including unrelated PRs. Coordinate with the recovery owner
  and resume only after recovery and a verified production deployment.
  Never bypass the deployment gate or edit `migrations-applied` by hand.
- Resolve routine conflicts on your own branch within existing permissions.
  After resolving any conflict on a PR you manage, rerun affected checks
  and obtain a fresh review before re-enqueueing. Do not modify PRs
  owned by other sessions or contributors without coordination.
- Track the merge-queue outcome of PRs you manage. If a PR is removed
  because of conflicts or failed checks, investigate and fix the cause
  before retrying. Do not update queued branches solely because the
  default branch advanced; the merge queue validates the combined result.
  Never treat an enqueued PR as merged.
- Before opening or updating a PR, run the relevant checks and report their
  results. Fix failures caused by the change.
- Open a PR as one cohesive commit; its subject becomes the PR title. Once a
  PR is open, land review feedback, CI failures, test corrections, and small
  omissions as ordinary commits on top, within the PR's scope. Do not rewrite
  pushed commit history to prepare a PR for squash merge.
- When rebasing a PR to resolve conflicts, force-push with
  `--force-with-lease` without requesting approval, provided the branch
  is owned by the current session and no other changes are overwritten.
- After any content change, obtain a fresh review of the updated PR before
  merge.
- If you have permission, squash merge once the latest review reports no
  blocking findings, required checks pass, and all review comments and
  requested changes are resolved. Resolving a review comment does not imply
  implementing it: reject findings that are incorrect, speculative, out of
  scope, or disproportionately complex, with a concise rationale. Remove its
  temporary worktree before deleting the merged branch.
- Clean up temporary worktrees you created when their work is complete.
  Opening or enqueueing a PR, or ending a session, is not completion.
  Before removal, check for uncommitted and untracked files and unpushed
  commits; preserve anything needed and confirm the task's changes are
  merged or otherwise recoverable. Never remove another session's worktree
  or force removal over unpreserved work. If a worktree must remain, report
  its path and why.
