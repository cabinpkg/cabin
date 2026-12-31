import Fuse, { type IFuseOptions } from "fuse.js";
import { DOCS_HIGHLIGHT_PARAM } from "./constants.ts";
import { tellingTerms, termPattern } from "./matches.ts";

// One document-level result per docs page. `content` holds the page's full
// plain text (markdown stripped) for full-text search, and `excerpt` its start,
// which only the ranking uses. `preview` is what readers see under the title,
// and `start` where `content` goes on after the page's heading.
export interface DocsSearchItem {
    title: string;
    href: string;
    excerpt: string;
    preview: string;
    start: number;
    content: string;
}

export interface DocsSearch {
    search(query: string): DocsSearchItem[];
}

const SEARCH_OPTIONS = {
    ignoreLocation: true,
    threshold: 0.4,
    keys: [
        { name: "title", weight: 0.6 },
        { name: "content", weight: 0.35 },
        { name: "excerpt", weight: 0.05 },
    ],
} satisfies IFuseOptions<DocsSearchItem>;

// How much more a word in the title counts than one use of it in the text.
const TITLE_WEIGHT = 8;

// Long pages have every word more often.  With 1, only how dense a word is
// would count, and very short pages would win.
const LENGTH_WEIGHT = 0.75;

/**
 * Pages in the order a reader is likely to want them: the page with that name,
 * those that have every word, and then whatever Fuse finds similar, for typos.
 *
 * Fuse alone puts a page without the word before those with it, since it rates
 * a match in a long text low, and it misses words that are far apart.
 */
export function createDocsSearch(items: DocsSearchItem[]): DocsSearch {
    const fuse = new Fuse(items, SEARCH_OPTIONS);

    function search(query: string): DocsSearchItem[] {
        const name = normalize(query);
        if (!name) {
            return items;
        }

        const similar = fuse.search(name).map((result) => result.item);
        return [
            ...new Set([
                ...items.filter((item) => isNamed(item, name)),
                ...withEveryTerm(name, [...new Set([...similar, ...items])]),
                ...similar,
            ]),
        ];
    }

    return { search };
}

function normalize(text: string): string {
    return text.trim().toLowerCase().replace(/\s+/g, " ");
}

function isNamed({ title, href }: DocsSearchItem, name: string): boolean {
    return (
        normalize(title) === name ||
        href === `/docs/${name.replaceAll(" ", "-")}/`
    );
}

/**
 * The pages that have every term in their title or text, by how often they have
 * the query and each term for their length. Equal pages keep their order.
 */
function withEveryTerm(
    query: string,
    items: DocsSearchItem[],
): DocsSearchItem[] {
    const terms = tellingTerms(query);
    if (terms.length === 0) {
        return [];
    }
    return items
        .filter(({ title, content }) =>
            terms.every((term) => count(title, term) || count(content, term)),
        )
        .map((item) => ({
            item,
            // A product, so that one frequent term does not outweigh the
            // others. A phrase says more than its words.
            score: terms.reduce(
                (score, term) =>
                    (score * frequency(item, term)) /
                    item.content.length ** LENGTH_WEIGHT,
                frequency(item, query) ** 2,
            ),
        }))
        .sort((a, b) => b.score - a.score)
        .map(({ item }) => item);
}

function frequency({ title, content }: DocsSearchItem, part: string): number {
    const inTitle = count(title, part);
    return (1 + inTitle + count(content, part)) * (inTitle ? TITLE_WEIGHT : 1);
}

function count(text: string, part: string): number {
    return [...text.matchAll(termPattern([part]))].length;
}

// A result's link carries the query, so that the docs page scrolls to and
// highlights the match on arrival (consumed by src/scripts/docs.ts).
export function getDocsResultHref(href: string, query: string): string {
    return query
        ? `${href}?${DOCS_HIGHLIGHT_PARAM}=${encodeURIComponent(query)}`
        : href;
}

export function getDocsSearchTitle(query: string): string {
    return query ? `Search results for "${query}"` : "Documentation";
}

export function getDocsSearchCountLabel(
    shown: number,
    total: number,
    query: string,
): string {
    if (total === 0) {
        return "No documentation is published yet.";
    }
    if (query === "") {
        return `${total} ${pages(total)}`;
    }
    if (shown === 0) {
        return `No documentation matches "${query}".`;
    }
    return `${shown} of ${total} ${pages(total)}`;
}

export function getDocsEmptySearchMessage(query: string): string {
    return query
        ? "Try a shorter or different search term."
        : "No documentation is published yet.";
}

function pages(count: number): string {
    return count === 1 ? "page" : "pages";
}
