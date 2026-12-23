import {
    DEFAULT_SEARCH_PAGE,
    DEFAULT_SEARCH_PER_PAGE,
    SEARCH_PATH,
    SITE_NAME,
} from "../lib/constants";
import { debounce } from "../lib/debounce";
import { fetchPackageIndex } from "../lib/packageIndex";
import { createPackageSearch, type PackageSearch } from "../lib/packageSearch";
import { getPaginationItems, type PaginationItem } from "../lib/pagination";
import {
    createSearchUrl,
    getSearchCountLabel,
    getSearchTitle,
    paginateItems,
    parseSearchParams,
    type SearchState,
    withSearchQuery,
} from "../lib/search";
import type { PackageListItem } from "../lib/types";

const INPUT_DEBOUNCE_MS = 200;

let state: SearchState = parseSearchParams(
    new URLSearchParams(window.location.search),
);
let packageSearch: PackageSearch;

const input = document.getElementById("site-search");
const form = input?.closest("form") ?? null;
const title = document.getElementById("search-title");
const count = document.getElementById("result-count");
const results = document.getElementById("results");
const emptyState = document.getElementById("empty-state");
const pagination = document.getElementById("pagination");
const cardTemplate = document.getElementById("package-card-template");

if (input instanceof HTMLInputElement) {
    // Preserve edits made before the script arrived, including a cleared field.
    input.defaultValue = state.query;
}
// The native GET also handles submission while loading and retry after failure.
form?.addEventListener("formdata", ({ formData }) => {
    const next = currentSearch();
    if (next.page > DEFAULT_SEARCH_PAGE)
        formData.set("page", String(next.page));
    if (next.perPage !== DEFAULT_SEARCH_PER_PAGE) {
        formData.set("perPage", String(next.perPage));
    }
});

if (count) {
    count.textContent = "Loading package search…";
}

fetchPackageIndex()
    .then((packages) => {
        packageSearch = createPackageSearch(packages);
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
            applyState(currentSearch());
        });
        pagination?.addEventListener("click", handlePaginationClick);
        // A slow response can arrive while someone is already browsing.
        if (
            results?.contains(document.activeElement) ||
            (results?.querySelector("details[open]") &&
                currentSearch() === state)
        ) {
            if (count)
                count.textContent =
                    "Browse all packages below or submit a search.";
        } else {
            applyState(currentSearch());
        }
    })
    .catch(() => {
        // Keep the static list and the GET form for a retry.
        if (count) {
            count.textContent =
                "Search is unavailable. Browse below or submit your search again.";
        }
    });

function currentSearch() {
    return input instanceof HTMLInputElement
        ? withSearchQuery(state, input.value)
        : state;
}

function handleInput() {
    // A pending edit must not replace an unchanged, focused fallback list.
    const next = currentSearch();
    if (next !== state) applyState(next);
}

function handlePaginationClick(event: MouseEvent) {
    if (
        event.button !== 0 ||
        event.metaKey ||
        event.ctrlKey ||
        event.shiftKey ||
        event.altKey
    ) {
        return;
    }
    const target = event.target;
    if (!(target instanceof Element)) {
        return;
    }
    const anchor = target.closest("a");
    if (!(anchor instanceof HTMLAnchorElement)) {
        return;
    }
    const url = new URL(anchor.href, window.location.origin);
    if (url.origin !== window.location.origin || url.pathname !== SEARCH_PATH) {
        return;
    }
    event.preventDefault();
    applyState(parseSearchParams(url.searchParams));
    title?.focus();
}

function applyState(next: SearchState) {
    if (next !== state) {
        state = next;
        history.replaceState(null, "", createSearchUrl(state));
    }
    updateTitle(state.query);
    renderSearch();
}

function renderSearch() {
    const filtered = packageSearch.search(state.query);
    const paged = paginateItems(filtered, state.page, state.perPage);

    if (count) {
        count.textContent = getSearchCountLabel(paged, state.query);
    }

    results?.replaceChildren(...paged.items.map(createPackageCard));

    if (emptyState) {
        emptyState.hidden = paged.total > 0 || !state.query;
    }

    renderPagination(paged.page, paged.totalPages);
}

function updateTitle(query: string) {
    const nextTitle = getSearchTitle(query);
    if (title) {
        title.textContent = nextTitle;
    }
    document.title = `${nextTitle} | ${SITE_NAME}`;
}

function createPackageCard(pack: PackageListItem): Node {
    if (!(cardTemplate instanceof HTMLTemplateElement)) {
        return document.createTextNode("");
    }

    const card = cardTemplate.content.firstElementChild?.cloneNode(true);

    if (!(card instanceof HTMLAnchorElement)) {
        return document.createTextNode("");
    }

    card.href = pack.href;
    for (const [field, text] of [
        ["name", pack.name],
        ["version", pack.version],
        ["description", pack.description],
        ["keywords", pack.keywords.join(", ")],
    ]) {
        const element = card.querySelector(`[data-result-${field}]`);
        if (text) element?.replaceChildren(text);
        else element?.remove();
    }

    return card;
}

function renderPagination(currentPage: number, totalPages: number) {
    if (!pagination) {
        return;
    }

    pagination.replaceChildren();
    pagination.hidden = totalPages <= 1;

    if (totalPages <= 1) {
        return;
    }

    const paginationItems = getPaginationItems({
        query: state.query,
        currentPage,
        perPage: state.perPage,
        totalPages,
    });

    pagination.append(...paginationItems.map(createPaginationControl));
}

function createPaginationControl(item: PaginationItem) {
    if (item.type === "ellipsis") {
        const ellipsis = document.createElement("span");
        ellipsis.className = "px-2 py-2 text-ink-faint";
        ellipsis.textContent = item.label;
        return ellipsis;
    }

    if (item.disabled) {
        const span = document.createElement("span");
        span.className = "page-link page-link-disabled";
        span.textContent = item.label;
        span.setAttribute("aria-disabled", "true");
        return span;
    }

    const link = document.createElement("a");
    link.className = ["page-link", item.current ? "page-link-current" : ""]
        .filter(Boolean)
        .join(" ");
    link.textContent = item.label;
    link.href = item.href;

    if (item.current) {
        link.setAttribute("aria-current", "page");
    }

    return link;
}
