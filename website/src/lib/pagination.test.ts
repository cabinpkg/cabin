import assert from "node:assert/strict";
import { test } from "node:test";
import { DEFAULT_SEARCH_PER_PAGE } from "./constants.ts";
import { getPaginationItems } from "./pagination.ts";

// What the search script renders of each control.
function controls(
    currentPage: number,
    totalPages: number,
    query = "",
    perPage = DEFAULT_SEARCH_PER_PAGE,
) {
    return getPaginationItems({
        query,
        currentPage,
        perPage,
        totalPages,
    }).map(({ type, label, href, current }) => [type, label, href, current]);
}

const gap = ["ellipsis", "...", null, false];

test("the pages beside the current one stand between the ends", () => {
    assert.deepEqual(controls(5, 20, "fmt", 2), [
        ["previous", "Previous", "/search?q=fmt&page=4&perPage=2", false],
        ["page", "1", "/search?q=fmt&perPage=2", false],
        gap,
        ["page", "4", "/search?q=fmt&page=4&perPage=2", false],
        ["page", "5", "/search?q=fmt&page=5&perPage=2", true],
        ["page", "6", "/search?q=fmt&page=6&perPage=2", false],
        gap,
        ["page", "20", "/search?q=fmt&page=20&perPage=2", false],
        ["next", "Next", "/search?q=fmt&page=6&perPage=2", false],
    ]);
});

test("the first page has no previous page", () => {
    assert.deepEqual(controls(1, 20), [
        ["previous", "Previous", null, false],
        ["page", "1", "/search", true],
        ["page", "2", "/search?page=2", false],
        gap,
        ["page", "20", "/search?page=20", false],
        ["next", "Next", "/search?page=2", false],
    ]);
});

test("the last page has no next page, also when asked for beyond it", () => {
    const last = [
        ["previous", "Previous", "/search?page=19", false],
        ["page", "1", "/search", false],
        gap,
        ["page", "19", "/search?page=19", false],
        ["page", "20", "/search?page=20", true],
        ["next", "Next", null, false],
    ];
    assert.deepEqual(controls(20, 20), last);
    assert.deepEqual(controls(99, 20), last);
});

test("a single page leads nowhere else", () => {
    assert.deepEqual(controls(1, 1), [
        ["previous", "Previous", null, false],
        ["page", "1", "/search", true],
        ["next", "Next", null, false],
    ]);
});
