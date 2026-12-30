import { test as base, expect, type Page, type Route } from "@playwright/test";
import { buildArchive, fixtureFile } from "../src/lib/sourceArchiveFixture.ts";

export { expect };

const PIXEL = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
    "base64",
);

const ARCHIVE = Buffer.from(
    buildArchive([
        fixtureFile("cabin.toml", '[package]\nname = "acme/widget"\n', 8),
        fixtureFile("README.md", "# acme/widget\n\nCafé, 日本語\n", 8),
        fixtureFile("empty.txt", "", 0),
        fixtureFile("include/widget.h", "#pragma once\n", 8),
        fixtureFile("src/hidden.cc", "// \u202e reversed\n", 8),
        fixtureFile("src/logo.bin", "\0\u0001\u0002", 0),
    ]),
);

const version = (version: string, yanked = false) => ({
    version,
    revision: "1a1b2c3d4e5f6a7b",
    verification: "verified",
    yanked,
    published_at: "2026-12-01T10:00:00Z",
    downloads: 1234,
    current: true,
});

/** Where the static host and the registry serve ARCHIVE. */
const ARCHIVES = [
    "https://static.cabinpkg.com/archives/acme/widget/acme-widget-2.1.0-1a1b2c3d4e5f6a7b.zip",
    "/api/v1/user/source/acme/widget/2.1.0",
];

/** The registry's answers to a signed-in member (`api/src/user_api.rs`). */
const MEMBER: Record<string, unknown> = {
    "/api/v1/user": {
        login: "a-long-github-login-name-of-39-characters",
        github_id: 1,
        quota_class: "standard",
        notification_email: "someone@example.com",
    },
    "/api/v1/user/usage": {
        quota_class: "standard",
        package_count: 2,
        stored_bytes: 123456789,
        scope_claims: 1,
        uploads_today: { count: 3, bytes: 4567890 },
        versions: { verified: 3, pending: 1, rejected: 1 },
        quotas: {
            max_packages_total: 10,
            max_total_bytes_per_user: 2 ** 30,
            max_scope_claims_total: 3,
            max_uploads_per_day: 20,
            max_upload_bytes_per_day: 2 ** 28,
            max_pending_uploads: 5,
        },
    },
    "/api/v1/user/packages": {
        packages: [
            {
                name: "acme/widget",
                versions: [
                    {
                        ...version("2.1.0"),
                        revision: "3a3b2c3d4e5f6a7b",
                        published_at: "2026-12-02T10:00:00Z",
                        verification: "pending",
                        current: false,
                    },
                    version("2.1.0"),
                    {
                        ...version("2.1.0"),
                        revision: "0a0b2c3d4e5f6a7b",
                        published_at: "2026-11-30T10:00:00Z",
                        current: false,
                    },
                    { ...version("1.0.0", true), downloads: 7 },
                ],
            },
        ],
    },
    "/api/v1/user/search?q=long": {
        results: [
            {
                scope: "acme",
                name: "a-package-with-a-really-long-name-that-has-to-fit",
                version: "10.20.30-rc.1",
                yanked: true,
                downloads: 0,
            },
        ],
    },
    "/api/v1/user/package/acme/widget": {
        scope: "acme",
        name: "widget",
        versions: [
            version("2.1.0"),
            { ...version("1.0.0", true), downloads: 7 },
        ],
        newest_version: "2.1.0",
        dependencies: { "cabin-ports/zlib": "^1.3" },
    },
    "/api/v1/user/package/acme/widget/reverse-dependencies": {
        dependents: [
            {
                scope: "acme",
                name: "gadget",
                matching_versions: 2,
                newest_matching_version: "3.0.0",
            },
        ],
    },
    "/api/v1/user/logout": { ok: true },
};

const STATS: Record<string, unknown> = {
    "/api/v1/stats": { packages: 12345, versions: 67890, downloads: 1234567 },
    "/api/v1/stats/packages/acme/widget": {
        downloads: 98765,
        days: Array.from({ length: 40 }, (_, i) => ({
            day: new Date(Date.UTC(2026, 10, 16 + i))
                .toISOString()
                .slice(0, 10),
            downloads: (i * 37) % 101,
        })),
    },
};

export function archive(route: Route, bytes = ARCHIVE) {
    const [, first, last] =
        /^bytes=(\d*)-(\d+)$/.exec(route.request().headers().range ?? "") ?? [];
    // The registry refuses a range without an end.
    if (!last) return route.fulfill({ status: 416 });
    const size = bytes.length;
    const start = first ? Number(first) : Math.max(0, size - Number(last));
    const end = first ? Math.min(Number(last), size - 1) : size - 1;
    return route.fulfill({
        status: 206,
        body: bytes.subarray(start, end + 1),
        headers: {
            "content-type": "application/zip",
            "content-range": `bytes ${start}-${end}/${size}`,
            "access-control-allow-origin": "*",
            "access-control-expose-headers": "Content-Range",
        },
    });
}

/** How the registry answers: `refused` is its private alpha. */
type Registry = "open" | "member" | "refused" | "broken";

async function answer(route: Route, registry: Registry) {
    const { pathname, search } = new URL(route.request().url());
    if (registry === "broken") {
        return route.fulfill({ status: 503, json: { errors: [] } });
    }
    if (registry === "member" && ARCHIVES.includes(pathname)) {
        return archive(route);
    }
    const body =
        (registry === "member" && MEMBER[pathname + search]) ||
        (registry !== "refused" && STATS[pathname]);
    return body
        ? route.fulfill({ json: body })
        : route.fulfill({ status: 401, json: { errors: [] } });
}

/**
 * The browser's own reports, which Firefox marks so. The other listeners
 * see a script error or a missing file, but not a CSP violation.
 */
const REPORT =
    /^Failed to load resource:|^\[JavaScript (?!Error: "Content-Security-Policy)/;

/**
 * A page whose registry is a fixture, and which fails its test on a
 * script error, a console message, a CSP violation or a missing file.
 */
export const test = base.extend<{ registry: Registry; page: Page }>({
    registry: ["open", { option: true }],
    page: async ({ page, baseURL, registry }, use) => {
        const problems: string[] = [];
        page.on("pageerror", (error) => problems.push(error.message));
        page.on("console", (message) => {
            if (
                ["error", "warning"].includes(message.type()) &&
                !REPORT.test(message.text())
            ) {
                problems.push(message.text());
            }
        });
        page.on("response", (response) => {
            const url = new URL(response.url());
            if (
                response.status() >= 400 &&
                !url.pathname.startsWith("/api/") &&
                url.pathname !== "/nope"
            ) {
                problems.push(`${response.status()} ${url.pathname}`);
            }
        });
        await page.route(
            (url) => url.origin !== baseURL,
            (route) =>
                route.request().resourceType() === "image"
                    ? route.fulfill({ body: PIXEL, contentType: "image/png" })
                    : ARCHIVES.includes(route.request().url())
                      ? archive(route)
                      : route.abort(),
        );
        let current = registry;
        await page.route(
            (url) => url.origin === baseURL && url.pathname.startsWith("/api/"),
            async (route) => {
                await answer(route, current);
                const request = route.request();
                if (
                    request.method() === "POST" &&
                    request.url() === `${baseURL}/api/v1/user/logout`
                ) {
                    current = "refused";
                }
            },
        );
        await use(page);
        expect(problems).toEqual([]);
    },
});
