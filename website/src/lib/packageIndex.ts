import type { PackageListItem } from "./types";

// Fetch the statically generated search index (`/packages.json`).  Throws when
// that fails; caching and error handling are the caller's.
export async function fetchPackageIndex(): Promise<PackageListItem[]> {
    const response = await fetch("/packages.json", {
        headers: { accept: "application/json" },
    });
    if (!response.ok) {
        throw new Error(`HTTP ${response.status}`);
    }
    return (await response.json()) as PackageListItem[];
}
