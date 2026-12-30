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

/** The reader's own font size in the settings of the browser. */
async function largeText(page: Page, standard: number) {
    test.skip(
        page.context().browser()?.browserType().name() !== "chromium",
        "a test can change this setting only in Chromium",
    );
    const session = await page.context().newCDPSession(page);
    await session.send("Page.setFontSizes", {
        fontSizes: { standard, fixed: standard },
    });
}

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
        await page.setViewportSize({ width: 320, height: 640 });
        expect(await cutOff(page)).toEqual([]);
    });
}

test("an unknown address shows the 404 page", async ({ page }) => {
    const response = await page.goto("/nope");
    expect(response?.status()).toBe(404);
    await expect(page.locator("h1")).toBeVisible();
});

test("the policies lead to each section at any width", async ({ page }) => {
    const links = page.locator("[data-toc-link]:visible");
    await page.setViewportSize(PHONE);
    await page.goto("/policies/");
    await page.locator("main summary").click();
    await links.nth(2).click();
    const { hash } = new URL(page.url());
    await expect(page.locator(hash)).toBeInViewport();
    await page.setViewportSize(WIDE);
    await links.nth(1).click();
    await expect(links.nth(1)).toHaveAttribute("aria-current", "location");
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
                for (const colorScheme of ["light", "dark"] as const) {
                    await page.emulateMedia({ colorScheme });
                    // Some colors fade from one theme to the other.
                    const fading = () =>
                        page.evaluate(
                            () =>
                                document.getAnimations().filter(
                                    ({ effect, playState }) =>
                                        playState === "running" &&
                                        // Firefox never ends one that it does
                                        // not render.
                                        (
                                            effect as KeyframeEffect
                                        ).target?.checkVisibility(),
                                ).length,
                        );
                    await expect.poll(fading).toBe(0);
                    const { violations } = await new AccessibilityScan({ page })
                        .withTags([
                            "wcag2a",
                            "wcag2aa",
                            "wcag21a",
                            "wcag21aa",
                            "wcag22aa",
                        ])
                        .analyze();
                    expect(
                        violations.map(({ id, nodes }) => [id, nodes[0].html]),
                    ).toEqual([]);
                }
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

for (const [name, viewport] of Object.entries({ WIDE, PHONE })) {
    test(`a docs link shows its heading, ${name}`, async ({ page }) => {
        await page.setViewportSize(viewport);
        await page.goto("/docs/manifest/");
        const id = await page
            .locator(".docs-prose h2")
            .nth(3)
            .getAttribute("id");
        await page.goto(`/docs/manifest/#${id}`);
        const heading = page.locator(`[id="${id}"]`);
        await expect(heading).toBeInViewport();
        // Nothing, such as the sticky header, lies on top of it.
        const covered = await heading.evaluate((node) => {
            const { left, top } = node.getBoundingClientRect();
            return !node.contains(document.elementFromPoint(left + 1, top + 1));
        });
        expect(covered).toBe(false);
    });
}

test.describe("the header on a phone", () => {
    for (const [name, use] of Object.entries({
        "signed out": {},
        "signed in": { registry: "member" as const },
        "without a catalog": {
            baseURL: process.env.SITE_UNAVAILABLE,
            registry: "refused" as const,
        },
    })) {
        test.describe(name, () => {
            test.use(use);
            test("keeps the ways on in one row", async ({ page }) => {
                await page.goto("/", { waitUntil: "networkidle" });
                // Until the web font arrives the text is wider.  A second row
                // would then make the page jump.
                await page.evaluate(() =>
                    document.documentElement.style.setProperty(
                        "--font-sans",
                        "var(--local-sans)",
                    ),
                );
                const nav = page.locator("header nav");
                const docs = nav.getByRole("link", { name: "Docs" });
                await expect(docs).toBeVisible();
                const middle = async (item: typeof docs) => {
                    const box = await item.boundingBox();
                    return box ? Math.round(box.y + box.height / 2) : -1;
                };
                const menus = nav.locator("summary:visible");
                await expect(menus).toHaveCount(2);
                for (const width of [320, 360, 383, 384, 430]) {
                    await page.setViewportSize({ width, height: 640 });
                    for (const menu of await menus.all()) {
                        expect(await middle(menu), `${width}px`).toBe(
                            await middle(docs),
                        );
                    }
                }
                // From here on it sticks, and the page keeps 4rem free for it.
                await page.setViewportSize({ width: 768, height: 640 });
                const header = await page.locator("header").boundingBox();
                expect(header?.height).toBeLessThanOrEqual(65);
            });
        });
    }
});

test.describe("sign-in", () => {
    test.use({ hasTouch: true, registry: "refused" });
    test("says who can sign in first", async ({ page }) => {
        await page.setViewportSize(PHONE);
        await page.goto("/");
        const github = page.locator('header a[href^="/api/auth/"]');
        await expect(github).toBeHidden();
        await page.locator("[data-account-nav] summary:visible").tap();
        await expect(github).toBeVisible();
        await expect(
            page.locator("header").getByText(/cannot sign in/),
        ).toBeInViewport();
    });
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

    test("no sign-in is offered to pages that need scripts", async ({
        page,
    }) => {
        await page.goto("/");
        const menus = page.locator("header summary");
        await expect(menus).toHaveCount(3);
        await expect(menus.filter({ visible: true })).toHaveCount(0);
    });

    test("the header search still submits", async ({ page }) => {
        await page.goto("/");
        await page.locator("#site-search").fill("zlib");
        await page.locator("#site-search").press("Enter");
        await expect(page).toHaveURL("/search/?q=zlib");
    });
});

test.describe("without a catalog", () => {
    test.use({ baseURL: process.env.SITE_UNAVAILABLE, registry: "refused" });

    test("the header leads to the docs only", async ({ page }) => {
        await page.setViewportSize({ width: 320, height: 640 });
        // Longer than a phone is wide, without a place to break, and without a
        // match, so that the page repeats it.
        const query = "zzqqxx_".repeat(12);
        for (const path of ["/", "/search/"]) {
            await page.goto(path, { waitUntil: "networkidle" });
            await expect(
                page.locator("header").getByRole("link", { name: "Packages" }),
            ).toHaveCount(0);
            await page.locator("#site-search").fill(query);
            await page.keyboard.press("Enter");
            await expect(page).toHaveURL(/\/docs\/search\/?\?q=zzqqxx/);
            await expect(page.getByRole("status")).toHaveText(
                `No documentation matches "${query}".`,
            );
            expect(
                await page.evaluate(() => document.documentElement.scrollWidth),
            ).toBe(320);
        }
    });
});

test("the sign-in link can be reached in a low window", async ({ page }) => {
    await page.setViewportSize({ width: 768, height: 200 });
    await page.goto("/");
    await page.locator("[data-account-nav] summary:visible").click();
    const link = page.getByRole("link", { name: "Sign in with GitHub" });
    await link.focus();
    // Engines round the end of the page differently.
    await expect(link).toBeInViewport({ ratio: 0.99 });
});

for (const width of [320, 768])
    test(`large text leaves the header usable, ${width}px`, async ({
        page,
    }) => {
        await page.setViewportSize({ width, height: 900 });
        await largeText(page, 32);
        await page.goto("/packages/acme/widget/", { waitUntil: "networkidle" });
        await expect(page.locator("html")).toHaveCSS("font-size", "32px");
        const fits = (selector: string) =>
            page.locator(selector).evaluateAll((all) =>
                all.every((one) => {
                    const { left, right } = one.getBoundingClientRect();
                    return left >= 0 && right <= innerWidth;
                }),
            );
        for (const menu of ["[data-theme-menu]", "[data-account-signed-out]"]) {
            await page.locator(`${menu} > summary`).click();
            expect(await fits(`${menu} > :last-child`), menu).toBe(true);
            await page.keyboard.press("Escape");
        }
        expect(await fits("body *:visible:not(svg *, .sr-only)")).toBe(true);
        const field = await page.locator("#site-search").boundingBox();
        expect(field?.width).toBeGreaterThan(150);
    });

test("large text leaves wide tables inside the page", async ({ page }) => {
    await page.setViewportSize({ width: 1024, height: 768 });
    await largeText(page, 28);
    await page.goto("/docs/profiles/");
    expect(await cutOff(page)).toEqual([]);
    const { width, view } = await page.evaluate(() => ({
        width: document.documentElement.scrollWidth,
        view: innerWidth,
    }));
    expect(width).toBe(view);
});

test("the page stays where it is while the header is used", async ({
    page,
}) => {
    await page.goto("/docs/manifest/", { waitUntil: "networkidle" });
    const search = page.locator("#site-search");
    const panel = page.locator("[data-account-nav] summary:visible");
    const moved = async (use: () => Promise<void>) => {
        await page.evaluate(() => scrollTo(0, 3000));
        await use();
        // The browser scrolls with the next frame.
        return page.evaluate(
            () =>
                new Promise((resolve) =>
                    requestAnimationFrame(() =>
                        requestAnimationFrame(() => resolve(scrollY - 3000)),
                    ),
                ),
        );
    };
    expect(await moved(() => search.focus())).toBe(0);
    expect(await moved(() => search.pressSequentially("wi"))).toBe(0);
    expect(await moved(() => panel.focus())).toBe(0);
    expect(await moved(() => panel.press("Enter"))).toBe(0);
    expect(await moved(() => page.keyboard.press("Escape"))).toBe(0);
});
