import assert from "node:assert/strict";
import { test } from "node:test";
import { DEFAULT_SEARCH_PER_PAGE } from "./constants.ts";
import { createPackageSearch } from "./packageSearch.ts";
import { getPaginationItems } from "./pagination.ts";
import {
    browsePackages,
    paginateItems,
    parseSearchParams,
    withSearchQuery,
} from "./search.ts";

const widget = {
    name: "b/widget",
    version: "8.7.6",
    href: "/packages/b/widget",
};
const first = Array.from({ length: DEFAULT_SEARCH_PER_PAGE }, (_, i) => ({
    name: `a/item-${i}`,
    version: "1.0.0",
    href: `/packages/a/item-${i}`,
}));

test("packages after the first page are browsable and searchable", () => {
    const perPage = DEFAULT_SEARCH_PER_PAGE;
    const index = createPackageSearch([...first, widget]);
    const all = index.search(" ");
    const { items, remaining, totalPages } = browsePackages(all);
    assert.deepEqual(items, first);
    assert.deepEqual(remaining, [widget]);
    const next = getPaginationItems({
        query: "",
        currentPage: 1,
        perPage,
        totalPages,
    }).find((item) => item.type === "next");
    assert.ok(next?.href);
    const state = parseSearchParams(
        new URL(next.href, "https://example.org").searchParams,
    );
    assert.deepEqual(paginateItems(all, state.page, state.perPage).items, [
        widget,
    ]);
    assert.deepEqual(index.search("widgt"), [widget]);
    assert.deepEqual(index.suggestions("b/widget", 1), [widget]);
    assert.deepEqual(index.search(widget.version), [widget]);
    assert.deepEqual(index.suggestions(widget.version, 1), [widget]);
});

test("retried and queued queries keep their page until the term changes", () => {
    const state = parseSearchParams(
        new URLSearchParams("q=widget&page=2&perPage=1"),
    );
    assert.equal(withSearchQuery(state, "widget "), state);
    assert.deepEqual(withSearchQuery(state, " zlib"), {
        query: "zlib",
        page: 1,
        perPage: 1,
    });
    assert.deepEqual(withSearchQuery(state, " "), {
        query: "",
        page: 1,
        perPage: 1,
    });
});
