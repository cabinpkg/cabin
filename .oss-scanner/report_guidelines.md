# How we would like reports written

This file covers the form of a report only. What is in scope and how to rate
severity are in `.oss-scanner/threat_model.md`.

## Layout and length

- One root cause per report. When several call sites share a root cause, list
  them in one report; when one input reaches two independent defects, write
  two reports and name each in the other.
- Title: `<component>: <what an attacker can do>`, where the component is the
  crate or area, for example `cabin-artifact`, `cabin-sandbox (macOS)`,
  `api: publish`, or `website: source viewer`.
- Sections, in this order: Summary, Affected, Attacker, Broken guarantee,
  Reproduction, Evidence, Severity, Fix. Keep the prose under about two pages;
  a reproduction may be as long as it must be.

## What every report should state

- Summary: two or three sentences naming the defect, the input that reaches
  it, and the consequence.
- Affected: the commit scanned (`git rev-parse HEAD` in `/src`); the component
  and the source locations, as `path:line`, of the root cause and of the entry
  point the attacker uses; the platforms affected (Linux, macOS, Windows, or
  all), since confinement and path rules differ by platform; and any
  configuration, `-Z` flag, environment, or kernel feature the defect needs.
- Attacker: which actor from the threat model, what they control, and what
  credential or user action they need, with the threat model's label: reachable
  now, or "requires future deployment conditions".
- Broken guarantee: the documented contract, trust boundary, or proved
  property that fails, naming the document section or the `ensures` clause,
  and any documented limitation the finding relates to. If no document states
  the property, say what the code's comments or tests imply.
- Reproduction: where the scanner image allows it, a minimal reproducer that
  runs offline: a Rust test in the owning module, a crafted archive, recipe, or
  project with the exact `cabin` command that consumes it, or a `curl`
  transcript against `wrangler dev`. Show the output that demonstrates the
  effect, and say which user it ran as. Where nothing can run here (another
  platform, the browser, a proof), give the code path and what would confirm
  it.
- Evidence: separate what a run showed from what was read in code or inferred.
  Mark each claim confirmed or unconfirmed, and for an unconfirmed one say what
  would confirm it.
- Severity: the rating the threat model's anchors give, one or two sentences
  of reasoning, and what would raise or lower it.
- Fix: the root cause to change, in a short paragraph. The patch follows
  `.oss-scanner/patch_guidelines.md`.

## Style

- Plain, precise English; facts before interpretation; no alarm words.
- Name files, functions, routes, and documents exactly as the repository does.
  Put code, commands, and output in fenced blocks, trimmed to the lines that
  matter.
- Never include a real credential, token, key, or personal data. Use the smoke
  test's placeholder secrets or fixture values, and write `<redacted>` for
  anything else.
- Keep the Fix specific to the root cause, without general advice or
  boilerplate. An unrelated issue noticed along the way gets its own report.
