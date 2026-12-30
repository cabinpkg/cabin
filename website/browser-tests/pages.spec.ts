import { readdirSync } from "node:fs";
import AccessibilityScan from "@axe-core/playwright";
import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures.ts";

const WIDE = { width: 1280, height: 832 };
const PHONE = { width: 375, height: 812 };

// The generated packages differ only in their number: one is enough.
const PAGES = readdirSync("dist-fixtures/available", { recursive: true })
    .map((file) => `/${String(file).replaceAll("\\", "/")}`)
    .filter((file) => /\/index\.html$/.test(file))
    .map((file) => file.slice(0, -"index.html".length))
    .filter((path) => !/\/item-(?!10\/)/.test(path));

/** Elements with content wider than themselves that nobody can scroll to. */
const cutOff = (page: Page) =>
    page.evaluate(() => {
        const scrolls = (element: Element | null): boolean => {
            if (!element) return false;
            const { overflowX } = getComputedStyle(element);
            return (
                /auto|scroll/.test(overflowX) ||
                (overflowX === "visible" && scrolls(element.parentElement))
            );
        };
        return [...document.querySelectorAll("*")]
            .filter(
                (element) =>
                    element.clientWidth > 0 &&
                    element.scrollWidth > element.clientWidth + 1 &&
                    !element.closest("svg, .sr-only, .truncate") &&
                    !scrolls(element),
            )
            .map((element) => element.outerHTML.slice(0, 120));
    });

for (const path of PAGES) {
    test(`${path} loads and fits`, async ({ page }) => {
        await page.setViewportSize(WIDE);
        const response = await page.goto(path, {
            waitUntil: "networkidle",
        });
        expect(response?.status()).toBe(200);
        expect(response?.headers()).toHaveProperty("content-security-policy");
        await expect(page.locator("h1")).toHaveCount(1);
        expect(await cutOff(page)).toEqual([]);
        await page.setViewportSize(PHONE);
        expect(await cutOff(page)).toEqual([]);
    });
}

test("an unknown address shows the 404 page", async ({ page }) => {
    const response = await page.goto("/nope");
    expect(response?.status()).toBe(404);
    await expect(page.locator("h1")).toBeVisible();
});

test.describe("accessibility rules", () => {
    test.use({ registry: "member" });
    for (const path of [
        "/",
        "/search/?q=widget",
        "/docs/manifest/",
        "/docs/search/?q=ninja",
        "/packages/acme/widget/",
        "/packages/acme/widget/2.1.0/source/",
        "/policies/",
        "/login/denied/",
        "/dashboard/",
        "/dashboard/package/?name=acme/widget",
        "/settings/profile/",
    ]) {
        test(path, async ({ page }) => {
            const response = await page.goto(path, {
                waitUntil: "networkidle",
            });
            expect(response?.status()).toBe(200);
            const content = page.locator("[data-shell-content]");
            if (/^.(dashboard|settings)/.test(path)) {
                await expect(content).toBeVisible();
            }
            for (const viewport of [WIDE, PHONE]) {
                await page.setViewportSize(viewport);
                expect(await cutOff(page)).toEqual([]);
                const { violations } = await new AccessibilityScan({ page })
                    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"])
                    .analyze();
                expect(
                    violations.map(({ id, nodes }) => [id, nodes[0].html]),
                ).toEqual([]);
            }
        });
    }
});

// The accessibility scan checks the contrast of text only.
test("a search field has a visible edge", async ({ page }) => {
    await page.goto("/");
    const contrast = await page.locator("#site-search").evaluate((input) => {
        const field = input.closest("form div div") as Element;
        const luminance = (color: string) => {
            const [r, g, b] = (color.match(/[\d.]+/g) ?? [])
                .slice(0, 3)
                .map((value) => Number(value) / 255)
                .map((c) =>
                    c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4,
                );
            return 0.2126 * r + 0.7152 * g + 0.0722 * b;
        };
        const [light, dark] = [
            luminance(getComputedStyle(field).borderTopColor),
            luminance(getComputedStyle(document.body).backgroundColor),
        ].sort((a, b) => b - a);
        return Number.parseFloat(getComputedStyle(field).borderTopWidth) > 0
            ? (light + 0.05) / (dark + 0.05)
            : 0;
    });
    expect(contrast).toBeGreaterThanOrEqual(3);
});

test("a docs link leaves its heading below the sticky header", async ({
    page,
}) => {
    await page.setViewportSize(PHONE);
    await page.goto("/docs/manifest/");
    const id = await page.locator(".docs-prose h2").nth(3).getAttribute("id");
    await page.goto(`/docs/manifest/#${id}`);
    const heading = page.locator(`[id="${id}"]`);
    await expect(heading).toBeInViewport();
    const header = await page.locator("header").first().boundingBox();
    const top = (await heading.boundingBox())?.y ?? 0;
    expect(top).toBeGreaterThanOrEqual((header?.height ?? 0) - 1);
});

test("a wide docs table scrolls from the keyboard and stays a table", async ({
    page,
}) => {
    await page.setViewportSize(PHONE);
    await page.goto("/docs/manifest/");
    const tables = page.locator(".prose").getByRole("table");
    await expect(tables).toHaveCount(
        await page.locator(".prose table").count(),
    );
    const wide = await tables.evaluateAll((all) =>
        all.flatMap((table, i) =>
            table.scrollWidth > table.clientWidth ? [i] : [],
        ),
    );
    expect(wide).not.toEqual([]);
    for (const i of wide) {
        const table = tables.nth(i);
        await expect(table).toHaveAttribute("tabindex", "0");
        await table.focus();
        await page.keyboard.press("ArrowRight");
        await expect
            .poll(() => table.evaluate((node) => node.scrollLeft))
            .toBeGreaterThan(0);
    }
});

test.describe("without JavaScript", () => {
    test.use({ javaScriptEnabled: false });
    for (const [path, content] of [
        ["/search/", "#results a"],
        ["/docs/search/", "#docs-results a"],
        ["/docs/manifest/", ".docs-prose h2"],
        ["/packages/acme/widget/", "[data-dependency-line]"],
        ["/packages/acme/widget/2.1.0/source/", "main a"],
    ]) {
        test(`${path} has its content`, async ({ page }) => {
            await page.goto(path);
            await expect(page.locator(content).first()).toBeVisible();
        });
    }

    test("the header search still submits", async ({ page }) => {
        await page.goto("/");
        await page.locator("#site-search").fill("zlib");
        await page.locator("#site-search").press("Enter");
        await expect(page).toHaveURL("/search/?q=zlib");
    });
});
