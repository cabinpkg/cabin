import { defineCollection } from "astro:content";
import { glob } from "astro/loaders";

// Canonical docs live at the repository root under `docs/`, not inside this
// Astro project.  The glob `base` is resolved relative to the Astro project
// root (`website/`), so `../docs` points at `<repo-root>/docs`.
//
// Only the Markdown files directly in `docs/` are pages.  The pattern does not
// match nested directories, such as the git-ignored `docs/superpowers/`, so
// local files there add no route.  `AGENTS.md` instructs the docs' authors and
// is not a page.
const docs = defineCollection({
    loader: glob({ pattern: ["*.md", "!AGENTS.md"], base: "../docs" }),
});

export const collections = { docs };
