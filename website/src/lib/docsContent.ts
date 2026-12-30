import { DOCS_PAGES, docPath, getDocMeta, slugForId } from "./docsNav";
import type { DocsSearchItem } from "./docsSearch";
import { markdownToPlainText } from "./markdownToPlainText";

// Build-time only: turns docs content-collection entries into the search index.
// Lives outside the endpoint/page so both the static `/docs-search.json` route
// and the server-rendered /docs/search browse list share one source of truth.

// Minimal entry shape we depend on, so this module stays decoupled from the
// `astro:content` types. `body` is the raw Markdown of the page.
export interface DocsEntry {
    id: string;
    body?: string;
}

const EXCERPT_MAX_LENGTH = 200;

export function buildDocsSearchItems(entries: DocsEntry[]): DocsSearchItem[] {
    return [...entries]
        .sort((a, b) => readingOrder(a.id) - readingOrder(b.id))
        .map(toDocsSearchItem);
}

function toDocsSearchItem(entry: DocsEntry): DocsSearchItem {
    const { slug, title } = getDocMeta(entry.id);
    const body = entry.body ?? "";
    const content = markdownToPlainText(body);
    const heading = `${markdownToPlainText(/^# .*$/m.exec(body)?.[0] ?? "")} `;
    return {
        title,
        href: docPath(slug),
        excerpt: buildExcerpt(content),
        // Without the headings, which would repeat the title.
        preview: buildExcerpt(
            markdownToPlainText(body.replace(/^#{1,6}\s.*$/gm, "")),
        ).replace(/ \.\.\.$/, "…"),
        start: content.startsWith(heading) ? heading.length : 0,
        content,
    };
}

// Position of a page in the curated reading order, so the index (and the
// server-rendered browse list built from it) stays deterministic.
function readingOrder(id: string): number {
    const slug = slugForId(id);
    const index = DOCS_PAGES.findIndex((page) => page.slug === slug);
    return index < 0 ? Number.MAX_SAFE_INTEGER : index;
}

export function buildExcerpt(
    text: string,
    maxLength = EXCERPT_MAX_LENGTH,
): string {
    if (text.length <= maxLength) {
        return text;
    }
    const slice = text.slice(0, maxLength);
    const lastSpace = slice.lastIndexOf(" ");
    const trimmed = slice.slice(0, lastSpace > 0 ? lastSpace : maxLength);
    return `${trimmed.trimEnd()} ...`;
}
