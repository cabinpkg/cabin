import { clamp } from "./clamp.ts";
import {
    DEFAULT_SEARCH_PAGE,
    DEFAULT_SEARCH_PER_PAGE,
    SEARCH_PATH,
} from "./constants.ts";

export interface SearchState {
    query: string;
    page: number;
    perPage: number;
}

// Retrying the same search keeps its page. A new term starts on page one.
export function withSearchQuery(
    state: SearchState,
    value: string,
): SearchState {
    const query = value.trim();
    return query === state.query
        ? state
        : { ...state, query, page: DEFAULT_SEARCH_PAGE };
}

export interface PaginationResult<T> {
    items: T[];
    total: number;
    page: number;
    perPage: number;
    totalPages: number;
    first: number;
    last: number;
}

// Static hosts serve the same HTML for every page query. Keep the rest
// of the catalog reachable while the browser loads the search index.
export function browsePackages<T>(packages: T[]) {
    const first = paginateItems(
        packages,
        DEFAULT_SEARCH_PAGE,
        DEFAULT_SEARCH_PER_PAGE,
    );
    return { ...first, remaining: packages.slice(first.last) };
}

export function parseSearchParams(params: URLSearchParams): SearchState {
    return {
        query: (params.get("q") || "").trim(),
        page: parsePositiveInteger(params.get("page"), DEFAULT_SEARCH_PAGE),
        perPage: parsePositiveInteger(
            params.get("perPage"),
            DEFAULT_SEARCH_PER_PAGE,
        ),
    };
}

function parsePositiveInteger(value: string | null, fallback: number): number {
    const parsed = Number(value);
    return Number.isInteger(parsed) && parsed > 0 ? parsed : fallback;
}

export function createSearchUrl(state: SearchState): string {
    const query = state.query.trim();
    const params = new URLSearchParams();

    if (query !== "") {
        params.set("q", query);
    }
    if (state.page > DEFAULT_SEARCH_PAGE) {
        params.set("page", String(state.page));
    }
    if (state.perPage !== DEFAULT_SEARCH_PER_PAGE) {
        params.set("perPage", String(state.perPage));
    }

    const queryString = params.toString();
    return queryString ? `${SEARCH_PATH}?${queryString}` : SEARCH_PATH;
}

export function paginateItems<T>(
    items: T[],
    page: number,
    perPage: number,
): PaginationResult<T> {
    const total = items.length;
    const totalPages = Math.max(1, Math.ceil(total / perPage));
    const safePage = clamp(page, 1, totalPages);
    const start = (safePage - 1) * perPage;
    const pagedItems = items.slice(start, start + perPage);

    return {
        items: pagedItems,
        total,
        page: safePage,
        perPage,
        totalPages,
        first: total === 0 ? 0 : start + 1,
        last: Math.min(start + perPage, total),
    };
}

export function getSearchTitle(query: string): string {
    return query ? `Search results for "${query}"` : "All packages";
}

export function getSearchCountLabel(
    pagination: Pick<PaginationResult<unknown>, "first" | "last" | "total">,
    query: string,
): string {
    if (pagination.total === 0) {
        return query
            ? `No packages match "${query}".`
            : "No packages are currently listed.";
    }

    if (pagination.first === 1 && pagination.last === pagination.total) {
        return pagination.total === 1
            ? "1 package"
            : `${pagination.total} packages`;
    }

    return `Showing ${pagination.first}–${pagination.last} of ${pagination.total} packages`;
}
