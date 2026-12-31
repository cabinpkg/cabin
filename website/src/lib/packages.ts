import { type Catalog, type CatalogPackage, loadCatalog } from "./catalog.ts";
import { ARCHIVES_ORIGIN } from "./constants.ts";
import type { PackageListItem, PackageRecord } from "./types.ts";

export interface PackageVersionListItem {
    version: string;
    href: string;
    isLatest: boolean;
}

let catalogCache: Catalog | undefined;

// Loaded once per build; every page renders the same catalog.
export function getCatalog(): Catalog {
    catalogCache ??= loadCatalog();
    return catalogCache;
}

// False while the registry does not serve the catalog anonymously.
export function hasCatalog(): boolean {
    return getCatalog().provenance.state === "available";
}

// The navigation between a package's versions, in the registry's order
// (descending SemVer precedence), marking the version it names latest.
export function buildVersionList(
    pack: CatalogPackage,
): PackageVersionListItem[] {
    return pack.versions.map((record) => ({
        version: record.version,
        href: getPackageVersionHref(pack.name, record.version),
        isLatest: record === pack.latest,
    }));
}

export function getPackageSearchIndex(): PackageListItem[] {
    return getCatalog().packages.map((pack) => ({
        name: pack.name,
        version: pack.latest.version,
        href: getPackageHref(pack.name),
        description: pack.latest.description,
        keywords: pack.latest.keywords,
    }));
}

export function getPackageStaticPaths() {
    return getCatalog().packages.map((pack) => ({
        params: getPackageRouteParts(pack.name),
        props: { pack: pack.latest, versions: buildVersionList(pack) },
    }));
}

export function getPackageVersionStaticPaths() {
    return getCatalog().packages.flatMap((pack) => {
        const parts = getPackageRouteParts(pack.name);
        const versions = buildVersionList(pack);
        return pack.versions.map((record) => ({
            params: { ...parts, version: record.version },
            props: { pack: record, versions },
        }));
    });
}

export function getPackageHref(packageName: string): string {
    const { group, name } = getPackageRouteParts(packageName);
    return `/packages/${encodeURIComponent(group)}/${encodeURIComponent(name)}`;
}

export function getPackageVersionHref(
    packageName: string,
    version: string,
): string {
    return `${getPackageHref(packageName)}/${encodeURIComponent(version)}`;
}

// A version's public source viewer page.
export function getPackageSourceHref(
    packageName: string,
    version: string,
): string {
    return `${getPackageVersionHref(packageName, version)}/source`;
}

// Where the registry serves a version's published archive: its key
// layout (api/src/publication.rs archive_key) under the archive host.
// Names, versions, and revision ids are URL-path-safe as they are, and
// the key holds them unescaped.
export function getPackageArchiveUrl(pack: PackageRecord): string {
    const [scope, name] = pack.name.split("/");
    return `${ARCHIVES_ORIGIN}/archives/${scope}/${name}/${scope}-${name}-${pack.version}-${pack.revision}.zip`;
}

function getPackageRouteParts(packageName: string) {
    const parts = packageName.split("/");

    if (parts.length !== 2 || parts.some((part) => part.length === 0)) {
        throw new Error(
            `Package name "${packageName}" cannot be represented by /packages/<group>/<name>.`,
        );
    }

    return { group: parts[0], name: parts[1] };
}
