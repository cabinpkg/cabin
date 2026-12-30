import {
    DEFAULT_SEARCH_PAGE,
    DEFAULT_SEARCH_PER_PAGE,
    SEARCH_PATH,
    SITE_NAME,
} from "../lib/constants";
import { debounce } from "../lib/debounce";
import { excerptAround, searchTerms } from "../lib/matches";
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
import { markTerms } from "./mark-terms";
import { linkOtherSearch } from "./other-search";
import { showSearchFailure } from "./search-failure";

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
const template = document.getElementById("package-result-template");

if (input instanceof HTMLInputElement) {
    // Preserve edits made before the script arrived, including a cleared field.
    input.defaultValue = state.query;
    linkOtherSearch(input);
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
        showSearchFailure(
            "The search did not load. Try again, or browse all packages below.",
        );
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

    const terms = searchTerms(state.query);
    results?.replaceChildren(
        ...paged.items.map((pack) => createResult(pack, terms)),
    );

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

function createResult(pack: PackageListItem, terms: string[]): Node {
    if (!(template instanceof HTMLTemplateElement)) {
        return document.createTextNode("");
    }

    const row = template.content.firstElementChild?.cloneNode(true);

    if (!(row instanceof HTMLAnchorElement)) {
        return document.createTextNode("");
    }

    row.href = pack.href;
    for (const [field, text] of [
        ["name", pack.name],
        ["version", `v${pack.version}`],
        [
            "description",
            pack.description &&
                (excerptAround(pack.description, state.query, 0, 70) ??
                    pack.description),
        ],
        ["keywords", pack.keywords.join(", ")],
    ]) {
        const element = row.querySelector(`[data-result-${field}]`);
        if (text && element) markTerms(element, text, terms);
        else element?.remove();
    }

    return row;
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
        ellipsis.className = "self-center px-1 text-ink-muted";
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
