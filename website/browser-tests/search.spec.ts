import { expect, test } from "./fixtures.ts";

for (const { path, index, results, last, query, match } of [
    {
        path: "/search/",
        index: "**/packages.json",
        results: "#results a",
        last: 'main a[href="/packages/sample/item-20"]',
        query: "zlib",
        match: /^\/packages\/cabin-ports\/zlib/,
    },
    {
        path: "/docs/search/",
        index: "**/docs-search.json",
        results: "#docs-results a",
        last: '#docs-results a[href="/docs/distribution/"]',
        query: "depfile",
        match: /highlight=depfile/,
    },
]) {
    test(`${path} lists everything without its index and retries`, async ({
        page,
    }) => {
        await page.route(index, (route) => route.abort());
        const refused = page.waitForEvent("requestfailed");
        await page.goto(path, { waitUntil: "networkidle" });
        await refused;
        const listed = await page.locator(results).count();
        expect(listed).toBeGreaterThan(5);
        await page.locator("main details").evaluateAll((all) => {
            for (const details of all) details.setAttribute("open", "");
        });
        await expect(page.locator(last)).toBeVisible();

        await page.unroute(index);
        await page.locator("#site-search").fill(query);
        await page.locator("#site-search").press("Enter");
        await expect(page).toHaveURL(new RegExp(`q=${query}`));
        const first = page.locator(results).first();
        await expect(first).toHaveAttribute("href", match);
        expect(await page.locator(results).count()).toBeLessThan(listed);
    });

    test(`${path} keeps what was typed before its script ran`, async ({
        page,
    }) => {
        let release = () => {};
        const typed = new Promise<void>((resolve) => {
            release = resolve;
        });
        await page.route("**/*.js", async (route) => {
            await typed;
            await route.fallback();
        });
        await page.goto(path, { waitUntil: "commit" });
        await page.locator("#site-search").pressSequentially(query);
        release();
        await page.waitForLoadState("networkidle");
        await expect(page.locator("#site-search")).toHaveValue(query);
    });
}

test("package search pages, filters and survives Back", async ({ page }) => {
    await page.goto("/search/");
    const first = page.locator("#results a").first();
    const href = await first.getAttribute("href");
    await page.locator("#pagination a", { hasText: "2" }).first().click();
    await expect(page).toHaveURL(/page=2/);
    await expect(first).not.toHaveAttribute("href", href ?? "");

    const search = page.locator("#site-search");
    await search.fill("nothing matches this");
    await expect(page.locator("#empty-state")).toBeVisible();
    await search.fill("widget");
    await expect(page).toHaveURL(/q=widget/);
    await first.click();
    await expect(page).toHaveURL(/\/packages\/acme\/widget/);
    await page.goBack();
    await expect(search).toHaveValue("widget");
    await expect(page.locator("#results a")).toHaveCount(1);
});

test("the header suggests packages to the keyboard", async ({ page }) => {
    await page.goto("/", { waitUntil: "networkidle" });
    const search = page.locator("#site-search");
    const options = page.locator("#site-search-suggestions li");
    await search.pressSequentially("widg");
    await expect(options.first()).toBeVisible();
    await search.press("Escape");
    await expect(options.first()).toBeHidden();
    await expect(search).toHaveValue("widg");

    await search.pressSequentially("et");
    await expect(options.first()).toBeVisible();
    await search.press("ArrowDown");
    await expect(search).toHaveAttribute("aria-activedescendant", /./);
    await search.press("Enter");
    await expect(page).toHaveURL(/\/packages\/acme\/widget\/$/);
});

test("docs search leads to the highlighted match and back", async ({
    page,
}) => {
    await page.goto("/docs/search/?q=depfile");
    const first = page.locator("#docs-results a").first();
    await expect(first).toHaveAttribute("href", /highlight=depfile/);
    await first.click();
    await expect(page).toHaveURL(/highlight=depfile/);
    // Browsers without the highlight API get <mark> elements.
    await expect
        .poll(() =>
            page.evaluate(
                () =>
                    (CSS.highlights?.get("docs-search")?.size ?? 0) +
                    document.querySelectorAll("mark.search-highlight").length,
            ),
        )
        .toBeGreaterThan(0);
    await page.goBack();
    await expect(page.locator("#docs-search-title")).toContainText("depfile");
});

test("docs search announces each search once and keeps the text and focus", async ({
    page,
}) => {
    // The page waits for a pause in typing; the test moves that clock.
    await page.clock.install();
    await page.goto("/docs/search/", { waitUntil: "networkidle" });
    await page.clock.pauseAt(Date.now() + 60_000);
    const search = page.locator("#site-search");
    const count = page.getByRole("status");
    await count.evaluate((node) => {
        new MutationObserver(() => {
            node.dataset.said = String(Number(node.dataset.said ?? 0) + 1);
        }).observe(node, { childList: true });
    });

    await search.pressSequentially("build");
    await search.press("Enter");
    await page.clock.runFor(1000);
    await expect(count).toHaveAttribute("data-said", "1");
    await search.press("Space");
    await page.clock.runFor(1000);
    await expect(count).toHaveAttribute("data-said", "1");
    await search.pressSequentially("script");
    await expect(search).toHaveValue("build script");

    await search.press("Tab");
    await page.locator("#docs-results a").first().focus();
    await page.clock.runFor(1000);
    await expect(page.locator("#docs-search-title")).toContainText(
        "build script",
    );
    await expect(page.locator("#docs-results a").first()).toBeFocused();
});
