import {
    DOCS_HIGHLIGHT_PARAM,
    DOCS_SEARCH_PATH,
    SITE_NAME,
} from "../lib/constants";
import { debounce } from "../lib/debounce";
import { fetchDocsIndex } from "../lib/docsIndex";
import {
    createDocsSearch,
    type DocsSearch,
    getDocsEmptySearchMessage,
    getDocsSearchCountLabel,
    getDocsSearchTitle,
} from "../lib/docsSearch";
import { excerptAround, searchTerms, titleAnswers } from "../lib/matches";
import { markTerms } from "./mark-terms";
import { linkOtherSearch } from "./other-search";
import { showResultsFromStart } from "./results-start";
import { showSearchFailure } from "./search-failure";

const INPUT_DEBOUNCE_MS = 200;

const input = document.getElementById("site-search");
const form = input?.closest("form") ?? null;
const count = document.getElementById("docs-result-count");
const results = document.getElementById("docs-results");
const emptyState = document.getElementById("docs-empty-state");
const emptyMessage = document.getElementById("docs-empty-message");

// The page server-renders one <li> per docs page.  We keep a reference to each,
// keyed by href, then reorder/filter them from search results rather than
// rebuilding markup in JS.
const nodesByHref = new Map<string, HTMLLIElement>();
if (results) {
    for (const node of Array.from(results.children)) {
        if (node instanceof HTMLLIElement && node.dataset.docHref) {
            nodesByHref.set(node.dataset.docHref, node);
        }
    }
}
const total = nodesByHref.size;

let query = new URLSearchParams(window.location.search).get("q")?.trim() ?? "";
let docsSearch: DocsSearch;

if (input instanceof HTMLInputElement) {
    // Preserve edits made before the script arrived, including a cleared field.
    input.defaultValue = query;
    linkOtherSearch(input);
}
if (count) {
    count.textContent = "Loading docs…";
}

// Until the index arrives the header search stays a plain GET form, which
// also serves as the retry after a failure.
fetchDocsIndex()
    .then((items) => {
        docsSearch = createDocsSearch(items);
        input?.addEventListener(
            "input",
            debounce(handleInput, INPUT_DEBOUNCE_MS),
        );
        input?.addEventListener("keydown", (event) => {
            // Finish replacing results before focus moves to a link.
            if (event.key === "Tab") handleInput();
        });
        form?.addEventListener("submit", (event) => {
            event.preventDefault();
            applyQuery(currentQuery());
        });
        // A slow response can arrive while someone is already browsing.
        if (results?.contains(document.activeElement)) {
            if (count) {
                count.textContent = "Submit to filter.";
            }
        } else {
            applyQuery(currentQuery());
        }
    })
    .catch(() => {
        // Keep the static list for browsing.
        showSearchFailure(
            "The search did not load. Try again, or browse all pages below.",
        );
    });

function currentQuery() {
    return input instanceof HTMLInputElement ? input.value.trim() : query;
}

function handleInput() {
    // An edit that leaves the query unchanged, or one that a submit already
    // applied, must not replace the results and announce them again.
    const next = currentQuery();
    if (next !== query) applyQuery(next);
}

function applyQuery(next: string) {
    const isNew = next !== query;
    if (isNew) {
        query = next;
        history.replaceState(null, "", searchUrl(query));
    }
    updateTitle(query);
    render();
    showResultsFromStart(results, isNew);
}

function render() {
    if (!results) {
        return;
    }

    const terms = searchTerms(query);
    const orderedNodes = docsSearch.search(query).flatMap((item) => {
        const node = nodesByHref.get(item.href);
        if (!node) return [];
        for (const [field, text] of [
            ["title", item.title],
            [
                "excerpt",
                (titleAnswers(item.title, query)
                    ? null
                    : excerptAround(item.content, query, item.start)) ??
                    item.preview,
            ],
        ]) {
            const element = node.querySelector(`[data-doc-${field}]`);
            if (element) markTerms(element, text, terms);
        }
        return [node];
    });

    // Carry the query to each result so the docs page scrolls to and highlights
    // the match on arrival (consumed by src/scripts/docs.ts).
    for (const node of orderedNodes) {
        const base = node.dataset.docHref;
        const anchor = node.querySelector("a");
        if (base && anchor) {
            anchor.href = query
                ? `${base}?${DOCS_HIGHLIGHT_PARAM}=${encodeURIComponent(query)}`
                : base;
        }
    }

    results.replaceChildren(...orderedNodes);

    if (count) {
        const label = getDocsSearchCountLabel(
            orderedNodes.length,
            total,
            query,
        );
        // Two searches often find as many pages.  Only different texts are sure
        // to be read out, and on the screen the field says it already.  Without
        // a match, the label has the query.
        const forQuery = document.createElement("span");
        forQuery.className = "sr-only";
        forQuery.textContent =
            query && orderedNodes.length > 0 ? ` for "${query}"` : "";
        count.replaceChildren(label, forQuery);
    }

    if (emptyState && emptyMessage) {
        emptyState.classList.toggle("hidden", orderedNodes.length > 0);
        emptyMessage.textContent = getDocsEmptySearchMessage(query);
    }
}

function updateTitle(value: string) {
    document.title = `${getDocsSearchTitle(value)} | ${SITE_NAME}`;
}

function searchUrl(value: string): string {
    if (value === "") {
        return DOCS_SEARCH_PATH;
    }
    const params = new URLSearchParams({ q: value });
    return `${DOCS_SEARCH_PATH}?${params.toString()}`;
}
