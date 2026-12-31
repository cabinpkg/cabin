import type { Page } from "@playwright/test";
import { buildArchive, fixtureFile } from "../src/lib/sourceArchiveFixture.ts";
import { archive, expect, test } from "./fixtures.ts";

/** Opens files of the fixture archive in the source viewer. */
async function browse(page: Page) {
    const content = page.locator("[data-source-content]");
    const notice = page.locator("[data-source-notice]");
    const open = (name: string) =>
        page.locator("[data-source-tree] button", { hasText: name }).click();
    await expect(content).toBeVisible();
    await expect(content).toContainText("[package]");
    await open("README.md");
    await expect(content).toContainText("Café, 日本語");
    await open("widget.h");
    await expect(content).toContainText("#pragma once");
    await open("hidden.cc");
    await expect(notice).toBeVisible();
    await expect(content).toContainText("<U+202E>");
    await expect(notice).toContainText("Invisible");
    await open("logo.bin");
    await expect(notice).toContainText("binary");
    await open("empty.txt");
    // The focus stays in the tree, so a screen reader has to be told.
    await expect(
        page.getByRole("status").filter({ hasText: "This file is empty." }),
    ).toBeVisible();
}

test("a package's source opens from the static host", async ({ page }) => {
    await page.goto("/packages/acme/widget/2.1.0/source/");
    await browse(page);
});

test("the next file starts in view after reading a long one", async ({
    page,
}) => {
    await page.setViewportSize({ width: 844, height: 390 });
    await page.goto("/packages/acme/widget/2.1.0/source/");
    await expect(page.locator("[data-source-content]")).toBeVisible();
    await page.evaluate(() => {
        const content = document.querySelector("[data-source-content]");
        if (content) content.textContent = "line\n".repeat(500);
        window.scrollTo(0, document.body.scrollHeight);
    });
    await page.locator("[data-source-tree] button").last().focus();
    await page
        .locator("[data-source-tree] button", { hasText: "empty.txt" })
        .press("Enter");
    await expect(page.locator("[data-source-file]")).toHaveText("empty.txt");
    await expect(page.locator("[data-source-file]")).toBeInViewport({
        ratio: 1,
    });
    await expect(page.locator("[data-source-notice]")).toBeInViewport();
});

test("choosing a file by keyboard keeps the focus in view", async ({
    page,
}) => {
    // A laptop's window at 200% zoom.
    await page.setViewportSize({ width: 683, height: 384 });
    await page.goto("/packages/acme/widget/2.1.0/source/");
    const file = page
        .locator("[data-source-tree] button")
        .filter({ hasText: "widget.h" });
    await file.press("Enter");
    await expect(page.locator("[data-source-content]")).toContainText(
        "#pragma once",
    );
    await expect(file).toBeFocused();
    await expect(file).toBeInViewport({ ratio: 1 });
});

test("a file that fails to load looks like an error", async ({ page }) => {
    await page.goto("/packages/acme/widget/2.1.0/source/");
    await expect(page.locator("[data-source-content]")).toBeVisible();
    await page.route("https://static.cabinpkg.com/**", (route) =>
        route.abort(),
    );
    await page
        .locator("[data-source-tree] button")
        .filter({ hasText: "widget.h" })
        .click();
    const notice = page.getByText("could not be read");
    const color = (element: Element) => getComputedStyle(element).color;
    await expect(notice).toBeVisible();
    expect(await notice.evaluate(color)).toBe(
        await page.locator("[data-source-failure]").evaluate(color),
    );
});

test("a port's archive is called its recipe", async ({ page }) => {
    await page.goto("/packages/cabin-ports/zlib/");
    await expect(page.getByText("Port recipe", { exact: true })).toBeVisible();
    await page.getByRole("link", { name: "Browse files" }).click();
    await expect(page.locator("main header")).toContainText("recipe of a port");

    await page.goto("/packages/acme/widget/");
    await expect(page.getByText("Port recipe")).toHaveCount(0);
    await page.getByRole("link", { name: "Browse files" }).click();
    await expect(page.locator("main header")).not.toContainText("port");
});

test.describe("on a phone", () => {
    test.use({ hasTouch: true, viewport: { width: 360, height: 640 } });
    test("each source link has its own room for a finger", async ({ page }) => {
        await page.goto("/packages/acme/widget/");
        for (const name of ["Browse files", "Package ZIP"]) {
            const link = page.getByRole("link", { name });
            await link.scrollIntoViewIfNeeded();
            const { height, hit } = await link.evaluate((node) => {
                const { left, top, bottom, height } =
                    node.getBoundingClientRect();
                const at = (y: number) =>
                    node.contains(document.elementFromPoint(left + 24, y));
                return { height, hit: at(top + 1) && at(bottom - 1) };
            });
            expect(height).toBeGreaterThanOrEqual(43.9);
            expect(hit, name).toBe(true);
        }
    });

    test("a tap on a file brings its text into view", async ({ page }) => {
        await page.setViewportSize({ width: 360, height: 560 });
        await page.goto("/packages/acme/widget/2.1.0/source/");
        const files = page.locator("[data-source-tree] button");
        const text = page.locator("[data-source-content]");
        await files.filter({ hasText: "widget.h" }).tap();
        await expect(text).toContainText("#pragma once");
        await expect(text).toBeInViewport({ ratio: 1 });

        const pane = page.locator("[data-source-pre]");
        await pane.evaluate((node) => {
            node.style.width = "5rem";
            node.scrollLeft = 20;
        });
        await files.filter({ hasText: "README.md" }).tap();
        await expect(text).toContainText("Café");
        expect(await pane.evaluate((node) => node.scrollLeft)).toBe(0);
    });
});

test("a missing source archive says so", async ({ page }) => {
    await page.goto("/packages/acme/widget/1.0.0/source/");
    await expect(page.getByRole("alert")).toContainText("cannot be shown");
});

test("a package page shows its downloads", async ({ page }) => {
    await page.goto("/packages/acme/widget/");
    await expect(page.locator("[data-downloads-plot] svg")).toBeVisible();
    await expect(page.locator("[data-downloads-rows] tr")).toHaveCount(40);
});

test("the home page shows the registry's figures", async ({ page }) => {
    await page.goto("/");
    const stats = page.locator("[data-registry-stats]");
    for (const figure of ["12,345", "67,890", "1,234,567"]) {
        await expect(stats.getByText(figure, { exact: true })).toBeVisible();
    }
});

for (const registry of ["refused", "broken"] as const) {
    test.describe(`with the registry ${registry}`, () => {
        test.use({ registry });

        test("the home page shows no figures", async ({ page }) => {
            await page.goto("/", { waitUntil: "networkidle" });
            await expect(page.locator("[data-registry-stats]")).toBeHidden();
        });

        test("the dashboard says why it is empty", async ({ page }) => {
            await page.goto("/dashboard/");
            const reason = registry === "refused" ? "signed-out" : "error";
            await expect(page.locator(`[data-shell-${reason}]`)).toBeVisible();
            await expect(page.locator("[data-shell-loading]")).toBeHidden();
        });
    });
}

test.describe("before the registry opens", () => {
    test.use({ baseURL: process.env.SITE_UNAVAILABLE, registry: "refused" });
    test("the home page works and the search says so", async ({ page }) => {
        await page.goto("/", { waitUntil: "networkidle" });
        await page.goto("/search/");
        await expect(page.locator("#catalog-unavailable")).toBeVisible();
    });
});

test.describe("signed in", () => {
    test.use({ registry: "member" });

    test("the dashboard lists packages, searches and signs out", async ({
        page,
    }) => {
        await page.goto("/dashboard/");
        await expect(page.locator("[data-usage-packages]")).toHaveText("2");
        await expect(
            page.getByRole("link", { name: "acme/widget" }),
        ).toHaveAttribute("href", /name=acme%2Fwidget$/);
        // A warning must not look like the badge for the registry's stage.
        const color = (badge: string) =>
            page
                .locator(badge)
                .first()
                .evaluate((node) => getComputedStyle(node).color);
        expect(await color('[data-slot="yanked"]:visible')).not.toBe(
            await color("[data-account-shell] > header > span"),
        );

        await page.locator("[data-search-input]").fill("long");
        await expect(page.locator("[data-search-results] a")).toContainText(
            "a-package-with-a-really-long-name",
        );

        const button = page.locator("[data-account-menu-button]");
        const menu = page.locator("#account-menu");
        await button.press("Enter");
        await expect(menu).toBeVisible();
        await page.keyboard.press("Tab");
        await expect(button).not.toBeFocused();
        await page.keyboard.press("Escape");
        await expect(menu).toBeHidden();
        await expect(button).toBeFocused();
        await button.click();
        await page.locator("[data-account-signout]").click();
        await expect(page).toHaveURL("/");
        await page.waitForLoadState("networkidle");
        await expect(page.locator("[data-account-signed-out]")).toBeVisible();
        await expect(button).toBeHidden();
    });

    test("each usage meter shows its figure against its quota", async ({
        page,
    }) => {
        await page.goto("/dashboard/");
        for (const [key, shown, quota, percent] of [
            ["packages", "2", "of 10 on the standard quota class", "20"],
            ["storage", "117.7 MiB", "of 1.0 GiB", "11"],
            ["claims", "1", "of 3 lifetime claims", "33"],
            ["uploads", "3", "of 20", "15"],
            ["upload-bytes", "4.4 MiB", "of 256.0 MiB", "2"],
        ] as const) {
            await expect(page.locator(`[data-usage-${key}]`)).toHaveText(shown);
            await expect(page.locator(`[data-usage-${key}-quota]`)).toHaveText(
                quota,
            );
            await expect(
                page.locator(`[data-usage-${key}-bar]`),
            ).toHaveAttribute("aria-valuenow", percent);
        }
    });

    test("a package that serves nothing yet has no page to open", async ({
        page,
    }) => {
        await page.route("**/api/v1/user/packages", (route) =>
            route.fulfill({
                json: {
                    packages: [
                        {
                            name: "acme/new",
                            versions: [
                                {
                                    version: "1.0.0",
                                    revision: "1a1b2c3d4e5f6a7b",
                                    verification: "pending",
                                    yanked: false,
                                    published_at: "2026-12-01T10:00:00Z",
                                    downloads: 0,
                                    current: false,
                                },
                            ],
                        },
                    ],
                },
            }),
        );
        await page.goto("/dashboard/");
        await expect(page.getByText("acme/new", { exact: true })).toBeVisible();
        await expect(page.getByRole("link", { name: "acme/new" })).toHaveCount(
            0,
        );
    });

    test("a new search takes the old results away", async ({ page }) => {
        await page.goto("/dashboard/");
        const results = page.locator("[data-search-results] a");
        await page.locator("[data-search-input]").fill("long");
        await expect(results).toHaveCount(1);
        await page.route("**/api/v1/user/search?*", () => {});
        await page.locator("[data-search-input]").fill("widget");
        await expect(results).toHaveCount(0);
        await expect(page.getByText("Searching…")).toBeVisible();
    });

    test("a search that is cut short or fails says so", async ({ page }) => {
        await page.goto("/dashboard/");
        const input = page.locator("[data-search-input]");
        const results = page.locator("[data-search-results] a");
        const hit = { scope: "acme", version: "1.0.0", yanked: false };
        const search = "**/api/v1/user/search?*";
        await page.route(search, (route) =>
            route.fulfill({
                json: {
                    results: Array.from({ length: 20 }, (_, i) => ({
                        ...hit,
                        name: `widget-${i}`,
                        downloads: i,
                    })),
                },
            }),
        );
        await input.fill("widget");
        await expect(results).toHaveCount(20);
        await expect(page.getByText("The first 20 matches")).toBeVisible();

        const retry = page.getByRole("button", { name: "Try again" });
        await expect(retry).toBeHidden();
        await page.route(search, (route) => route.abort());
        await input.fill("long");
        await retry.click({ trial: true });
        await page.unroute(search);
        await retry.click();
        await expect(results).toHaveCount(1);
        await expect(retry).toBeHidden();
        await expect(input).toBeFocused();
    });

    test("the dashboard returns to where the reader was", async ({ page }) => {
        await page.setViewportSize({ width: 375, height: 667 });
        await page.goto("/dashboard/#usage-heading");
        await expect(page.locator("#usage-heading")).toBeInViewport();

        const input = page.locator("[data-search-input]");
        const result = page.locator("[data-search-results] a");
        await input.fill("long");
        await result.click();
        await expect(page).toHaveURL(/\/dashboard\/package\//);
        await page.goBack();
        await expect(result).toBeInViewport();
        await page.keyboard.press("Tab");
        await expect(input).toBeFocused();

        await page.getByRole("link", { name: "Usage", exact: true }).click();
        await page.reload();
        await expect(result).toHaveCount(1);
        await expect(page.locator("#usage-heading")).toBeInViewport();

        await input.fill("");
        await expect(result).toHaveCount(0);
        await page.goBack();
        await expect(result).toHaveCount(1);
        await expect(input).toHaveValue("long");
    });

    test("a session that ends during a search ends everywhere", async ({
        page,
    }) => {
        await page.goto("/dashboard/");
        await expect(page.locator("[data-packages-list] li")).not.toHaveCount(
            0,
        );
        const input = page.locator("[data-search-input]");
        await page.route("**/api/**", async (route) => {
            // The answer counts even if the reader has given the search up.
            if (route.request().url().includes("/search")) {
                await expect(input).toHaveValue("");
            }
            await route.fulfill({ status: 401, json: { errors: [] } });
        });
        const asked = page.waitForRequest(/\/user\/search/);
        await input.fill("long");
        await asked;
        await input.fill("");
        await expect(page.locator("[data-shell-signed-out]")).toBeVisible();
        await expect(page.locator("[data-account-signed-out]")).toBeVisible();
    });

    test("an address without a package offers no retry", async ({ page }) => {
        await page.goto("/dashboard/package/");
        await expect(page.getByRole("alert")).toBeVisible();
        await expect(page.getByText("Try again")).toBeHidden();
        await expect(
            page.locator("main").getByRole("link", { name: "Dashboard" }),
        ).toBeVisible();
    });

    for (const width of [768, 1024, 1280]) {
        test(`the links of a version can be pressed, ${width}px`, async ({
            page,
        }) => {
            await page.setViewportSize({ width, height: 800 });
            for (const path of [
                "/dashboard/",
                "/dashboard/package/?name=acme%2Fwidget",
            ]) {
                await page.goto(path);
                const link = page.locator('a[data-slot="source"]:visible');
                // A trial click checks that nothing else takes it.
                await link.first().click({ trial: true });
                await expect(link.first()).toBeInViewport({ ratio: 1 });
                const beyond = await link.first().evaluate((node) => {
                    const row = node.closest("li");
                    return (
                        node.getBoundingClientRect().right -
                        (row?.getBoundingClientRect().right ?? 0)
                    );
                });
                expect(beyond).toBeLessThanOrEqual(0.5);
            }
        });
    }

    test("only the served revision shows source and downloads", async ({
        page,
    }) => {
        await page.goto("/dashboard/");
        const rows = page.locator('[data-slot="versions"] li').filter({
            has: page.getByText("2.1.0", { exact: true }),
        });
        const served = rows.filter({ hasText: "1a1b2c3d4e5f6a7b" });
        await expect(served.getByText("serving")).toBeVisible();
        await expect(
            served.getByText("1,234 downloads", { exact: true }),
        ).toBeVisible();
        for (const [revision, status] of [
            ["3a3b2c3d4e5f6a7b", "pending"],
            ["0a0b2c3d4e5f6a7b", "verified"],
        ] as const) {
            const row = rows.filter({ hasText: revision });
            await expect(row.getByText(status)).toBeVisible();
            await expect(row.getByText("serving")).toBeHidden();
            await expect(row.getByText(/downloads|1,?234/)).toBeHidden();
            await expect(row.getByRole("link")).toHaveCount(0);
        }
        await expect(
            page.locator('[data-slot="package-downloads"]'),
        ).toHaveText("1,241 downloads");
        await expect(page.locator("[data-usage-downloads]")).toHaveText(
            "1,241",
        );
        await served.getByRole("link").click();
        await expect(page).toHaveURL(
            ({ pathname, searchParams }) =>
                /^\/dashboard\/source\/?$/.test(pathname) &&
                searchParams.get("name") === "acme/widget" &&
                searchParams.get("version") === "2.1.0",
        );
    });

    test("a package's dashboard leads to its source", async ({ page }) => {
        await page.goto("/dashboard/package/?name=acme%2Fwidget");
        await expect(
            page.locator("[data-package-dependents] a").first(),
        ).toHaveText("acme/gadget");
        await page
            .locator('[data-package-versions] a[data-slot="source"]')
            .first()
            .click();
        await expect(page).toHaveURL(/\/dashboard\/source/);
        await browse(page);
    });

    for (const status of [401, 404]) {
        test(`a ${status} while loading a large source directory reaches the dashboard`, async ({
            page,
        }) => {
            // The directory alone exceeds the initial 64 KiB suffix.
            const bytes = Buffer.from(
                buildArchive([
                    fixtureFile(
                        "cabin.toml",
                        '[package]\nname = "acme/widget"\n',
                        8,
                    ),
                    ...Array.from({ length: 1200 }, (_, i) =>
                        fixtureFile(`src/file-${i}.c`, "", 0),
                    ),
                ]),
            );
            let reads = 0;
            await page.route(
                "**/api/v1/user/source/acme/widget/2.1.0",
                (route) => {
                    reads += 1;
                    return reads === 1
                        ? archive(route, bytes)
                        : route.fulfill({ status });
                },
            );
            await page.goto(
                "/dashboard/source/?name=acme%2Fwidget&version=2.1.0",
            );
            if (status === 401) {
                await expect(
                    page.locator("[data-shell-signed-out]"),
                ).toBeVisible();
            } else {
                await expect(page.locator("[data-shell-error]")).toContainText(
                    "only verified versions",
                );
            }
            expect(reads).toBe(2);
        });
    }

    test("a file is read by its own span, and a refusal says why", async ({
        page,
    }) => {
        // big.txt is over the 1 MiB display cap, and so are the
        // compressed bytes of loose.txt, but not its text.
        const bytes = Buffer.from(
            buildArchive([
                fixtureFile("big.txt", "a".repeat(1_048_676), 0),
                fixtureFile("small.txt", "small\n", 8),
                fixtureFile("loose.txt", "b".repeat(1_048_576), 8, 0),
                fixtureFile("cabin.toml", "[package]\n", 8),
            ]),
        );
        const ranges: string[] = [];
        let refusal: number | null = null;
        await page.route("**/api/v1/user/source/acme/widget/2.1.0", (route) => {
            ranges.push(route.request().headers().range);
            return refusal === null
                ? archive(route, bytes)
                : route.fulfill({ status: refusal });
        });
        await page.goto("/dashboard/source/?name=acme%2Fwidget&version=2.1.0");
        const content = page.locator("[data-source-content]");
        const notice = page.locator("[data-source-notice]");
        const open = (name: string) =>
            page
                .locator("[data-source-tree] button", { hasText: name })
                .click();
        await expect(content).toContainText("[package]");

        ranges.length = 0;
        await open("big.txt");
        await expect(notice).toContainText("Truncated");
        await open("small.txt");
        await expect(content).toHaveText("small\n");
        await open("loose.txt");
        await expect(content).toContainText("bbbb");
        // A stored file only as far as it is shown, a deflated one whole.
        expect(ranges).toEqual([
            "bytes=37-1048613",
            "bytes=1048752-1048759",
            "bytes=1048799-2097529",
        ]);

        refusal = 401;
        await open("big.txt");
        await expect(notice).toHaveText(
            "Your session expired; sign in again to keep browsing.",
        );
        refusal = 404;
        await open("small.txt");
        await expect(notice).toHaveText(
            "This file could not be read from the registry.",
        );
    });

    test("a malformed package name is refused", async ({ page }) => {
        await page.goto("/dashboard/source/?name=../x&version=2.1.0");
        await expect(page.locator("[data-shell-error]")).toBeVisible();
    });
});
