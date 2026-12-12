import { defineCollection } from "astro:content";
import { glob } from "astro/loaders";

// Canonical docs live at the repository root under `docs/`, not inside this
// Astro project.  The glob `base` is resolved relative to the Astro project
// root (`website/`), so `../docs` points at `<repo-root>/docs`.
//
// The pattern matches only the flat, top-level Markdown pages - exactly the
// published documentation.  It structurally skips nested directories such as
// the git-ignored `docs/superpowers/` agent workspace, so the route set stays
// deterministic on a clean CI checkout.  `AGENTS.md` instructs the docs'
// authors and is never a page.
const docs = defineCollection({
    loader: glob({ pattern: ["*.md", "!AGENTS.md"], base: "../docs" }),
});

export const collections = { docs };
