import { clamp } from "./clamp.ts";
import { createSearchUrl } from "./search.ts";

export interface PaginationItem {
    type: "previous" | "next" | "page" | "ellipsis";
    label: string;
    // Null where there is nothing to follow: an ellipsis, and Previous or
    // Next at an end.
    href: string | null;
    current: boolean;
}

export interface PaginationModelOptions {
    query: string;
    currentPage: number;
    perPage: number;
    totalPages: number;
}

// The first and last page and those beside `currentPage`, which lies in
// 1..totalPages; null stands for each run of pages left out.
function getVisiblePageNumbers(
    currentPage: number,
    totalPages: number,
): Array<number | null> {
    const pages = new Set([1, totalPages]);

    for (
        let pageNumber = Math.max(1, currentPage - 1);
        pageNumber <= Math.min(totalPages, currentPage + 1);
        pageNumber += 1
    ) {
        pages.add(pageNumber);
    }

    const sorted = [...pages].sort((first, second) => first - second);
    const visible: Array<number | null> = [];

    for (const pageNumber of sorted) {
        const previous = visible[visible.length - 1];
        if (typeof previous === "number" && pageNumber - previous > 1) {
            visible.push(null);
        }
        visible.push(pageNumber);
    }

    return visible;
}

export function getPaginationItems({
    query,
    currentPage,
    perPage,
    totalPages,
}: PaginationModelOptions): PaginationItem[] {
    const lastPage = Math.max(1, totalPages);
    const page = clamp(currentPage, 1, lastPage);
    const link = (
        type: "previous" | "next" | "page",
        label: string,
        target: number,
    ): PaginationItem => ({
        type,
        label,
        href:
            target >= 1 && target <= lastPage
                ? createSearchUrl({ query, page: target, perPage })
                : null,
        current: type === "page" && target === page,
    });

    return [
        link("previous", "Previous", page - 1),
        ...getVisiblePageNumbers(page, lastPage).map(
            (target): PaginationItem =>
                target === null
                    ? {
                          type: "ellipsis",
                          label: "...",
                          href: null,
                          current: false,
                      }
                    : link("page", String(target), target),
        ),
        link("next", "Next", page + 1),
    ];
}
