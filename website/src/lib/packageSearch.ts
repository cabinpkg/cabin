import Fuse, { type IFuseOptions } from "fuse.js";
import type { PackageListItem } from "./types";

export interface PackageSearch {
    search(query: string): PackageListItem[];
    suggestions(query: string, limit: number): PackageListItem[];
}

const SEARCH_OPTIONS = {
    ignoreLocation: true,
    threshold: 0.35,
    keys: [
        { name: "name", weight: 0.7 },
        { name: "version", weight: 0.06 },
    ],
} satisfies IFuseOptions<PackageListItem>;

export function createPackageSearch(
    packages: PackageListItem[],
): PackageSearch {
    const fuse = new Fuse(packages, SEARCH_OPTIONS);
    const texts = packages.map(({ name, description, keywords }) =>
        [name, description, ...keywords].join(" ").toLowerCase(),
    );

    function search(query: string): PackageListItem[] {
        const normalizedQuery = query.trim();
        if (!normalizedQuery) {
            return packages;
        }

        // Fuzzy name and version hits come first.  Descriptions match only
        // literally: fuzzy matching finds "zlib" in every "library".
        const hits = new Set(
            fuse.search(normalizedQuery).map((result) => result.item),
        );
        const terms = normalizedQuery.toLowerCase().split(/\s+/);
        for (const [index, text] of texts.entries()) {
            if (terms.every((term) => text.includes(term))) {
                hits.add(packages[index]);
            }
        }
        return [...hits];
    }

    function suggestions(query: string, limit: number): PackageListItem[] {
        if (limit <= 0) {
            return [];
        }

        return search(query).slice(0, limit);
    }

    return { search, suggestions };
}
