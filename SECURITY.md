# Security Policy

## Scope

This policy covers:

- the Cabin client: the Rust crates in this repository and the released `cabin` binaries
- the hosted registry under `api/`: the Cloudflare Worker that serves `registry.cabinpkg.com` and
  `cabinpkg.com/api/*`, with its authentication, its publish, yank and verification APIs, and the
  package data it stores

## Reporting a Vulnerability

Report a vulnerability at <https://github.com/cabinpkg/cabin/security/advisories/new>.
