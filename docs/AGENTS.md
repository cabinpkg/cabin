# Cabin docs instructions

The repository-root `AGENTS.md` and `../website/AGENTS.md` also apply; the
website instructions own rendering and verification.

Every other top-level Markdown file here is published at
`https://cabinpkg.com/docs/`. Its readers use Cabin: C and C++ developers,
package authors, downstream packagers, and integrators of a documented Cabin
interface.

- For each section you add or change, name the outside reader's task: what
  they can do, decide, understand, or troubleshoot because the section is
  there. A section with no such reader does not belong here.
- Check that every command runs in the context the page states: a user's
  project, a user's CI job, or an installed `cabin`. Tracing a user's build
  with `CABIN_TRACE_DIR` belongs here; benchmarking a Cabin checkout with
  `cargo perf` does not.
- Developing, testing, benchmarking, releasing, or operating Cabin, its hosted
  registry, or the ports catalog is maintainer knowledge. Keep it next to its
  owner, such as crate docs, command help, or workflow comments, and do not
  link it from a page here.
- Reviewers apply the same checks to every changed section.
