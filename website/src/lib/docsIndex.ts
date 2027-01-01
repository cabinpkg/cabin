import type { DocsSearchItem } from "./docsSearch";

// Fetch the statically generated docs search index (`/docs-search.json`).
// Throws when that fails; caching and error handling are the caller's.
export async function fetchDocsIndex(): Promise<DocsSearchItem[]> {
    const response = await fetch("/docs-search.json", {
        headers: { accept: "application/json" },
    });
    if (!response.ok) {
        throw new Error(`HTTP ${response.status}`);
    }
    return (await response.json()) as DocsSearchItem[];
}
