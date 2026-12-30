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
    await expect(notice).toContainText("empty");
}

test("a package's source opens from the static host", async ({ page }) => {
    await page.goto("/packages/acme/widget/2.1.0/source/");
    await browse(page);
});

test("a missing source archive says so", async ({ page }) => {
    await page.goto("/packages/acme/widget/1.0.0/source/");
    const status = page.locator("[data-source-status]");
    await expect(status).toBeVisible();
    await expect(status).toContainText("cannot be shown");
});

test("a package page shows downloads and copies the dependency", async ({
    page,
}) => {
    // Not every engine lets a test read the clipboard.
    await page.addInitScript(() => {
        navigator.clipboard.writeText = async (text) => {
            document.documentElement.dataset.copied = text;
        };
    });
    await page.goto("/packages/acme/widget/");
    await expect(page.locator("[data-downloads-plot] svg")).toBeVisible();
    await expect(page.locator("[data-downloads-rows] tr")).toHaveCount(40);
    await page.locator("[data-copy-dependency]").click();
    await expect(page.locator("html")).toHaveAttribute(
        "data-copied",
        '"acme/widget" = "=2.1.0"',
    );
    await expect(page.locator("[data-copy-status]")).toHaveText(
        "Dependency copied.",
    );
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
        await expect(page.locator("[data-packages-list]")).toContainText(
            "acme/widget",
        );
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
        await button.click();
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

    test("a malformed package name is refused", async ({ page }) => {
        await page.goto("/dashboard/source/?name=../x&version=2.1.0");
        await expect(page.locator("[data-shell-error]")).toBeVisible();
    });
});
