import type { PackageManifestInfo } from "./manifestInfo.ts";

export interface PackageRecord {
    name: string;
    version: string;
    // The id of the packaging revision the registry serves for this
    // version; with the name and version it names the published archive.
    revision: string;
    // Dependency and feature declarations (src/lib/manifestInfo.ts).
    manifest: PackageManifestInfo;
    links: PackageLink[];
    upstream: PackageUpstream | null;
    // The SPDX license expression, when the version declares one.
    license: string | null;
    // One line of plain text, when the version declares one.
    description: string | null;
    keywords: string[];
}

export interface PackageLink {
    // The catalog field that declares it.
    kind: "repository" | "homepage" | "documentation";
    url: string;
}

// Declared provenance for a package built from an upstream release: the
// pinned source archive.
export interface PackageUpstream {
    archiveUrl: string;
    // Algorithm-prefixed checksum of the pinned archive
    // ("sha256:<64 lowercase hex>"), as the manifest spells it.
    checksum: string;
}

export interface PackageListItem {
    name: string;
    version: string;
    href: string;
    description: string | null;
    keywords: string[];
}

export type PackageSearchIndexItem = PackageListItem;
