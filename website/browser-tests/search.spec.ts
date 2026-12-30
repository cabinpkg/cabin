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
        await expect(page.getByRole("alert")).toContainText("Try again");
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
        // All but the theme, which loads before the page shows.
        await page.route(/(?<!\/theme\.[^/]*)\.js$/, async (route) => {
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

for (const [from, to] of [
    ["/search/", "/docs/search"],
    ["/docs/search/", "/search"],
]) {
    test(`${from} sends a query to ${to} only on a click`, async ({ page }) => {
        const sent: string[] = [];
        page.on("request", (request) => {
            const { pathname, search } = new URL(request.url());
            if (pathname.replace(/\/$/, "") === to) sent.push(search);
        });
        await page.goto(`${from}?q=zlib`);
        const other = page.locator("a[data-other-search]");
        await expect(other).toHaveAttribute("href", /q=zlib/);
        // At once, before the results follow.
        await page.locator("#site-search").fill("fmt");
        expect(await other.getAttribute("href")).toMatch(/q=fmt/);
        await page.locator("#site-search").fill("zlib");
        await other.focus();
        // Longer than a link has to be focused for a prefetch.
        await page.waitForTimeout(300);
        expect(sent).toEqual([]);
        await other.click();
        await expect(page).toHaveURL(new RegExp(`${to}/?\\?q=zlib`));
    });
}

test("a docs result shows its match on a small phone", async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 640 });
    for (const query of ["windows", "registry", "C C++", "compile_commands"]) {
        await page.goto(`/docs/search/?q=${encodeURIComponent(query)}`);
        await expect(page.locator("#docs-results mark").first()).toBeVisible();
        const cut = await page
            .locator(
                "li:not(:has([data-doc-title] mark)) [data-doc-excerpt]:has(mark)",
            )
            .evaluateAll((all) =>
                all
                    .filter((excerpt) => {
                        const mark = excerpt.querySelector("mark");
                        return (
                            mark &&
                            mark.getBoundingClientRect().bottom >
                                excerpt.getBoundingClientRect().bottom + 1
                        );
                    })
                    .map((excerpt) => excerpt.textContent),
            );
        expect(cut, query).toEqual([]);
    }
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

test("the header suggests the first docs results in their order", async ({
    page,
}) => {
    const links = (selector: string) =>
        page
            .locator(selector)
            .evaluateAll((all) => all.map((link) => link.getAttribute("href")));
    for (const [query, first] of [
        ["lockfile", "/docs/lockfile/"],
        ["cabin.toml", "/docs/manifest/"],
        ["installasion", "/docs/installation/"],
    ]) {
        await page.goto("/docs/", { waitUntil: "networkidle" });
        await page.locator("#site-search").fill(query);
        const suggestions = page.locator("#site-search-suggestions a");
        await expect(suggestions.first()).toBeVisible();
        const suggested = await links("#site-search-suggestions a");
        expect(suggested[0]).toBe(`${first}?highlight=${query}`);
        expect(suggested.length).toBeLessThanOrEqual(8);

        await page.locator("#site-search").press("Enter");
        await expect(page).toHaveURL(`/docs/search/?q=${query}`);
        await expect(page).toHaveTitle(`Search results for "${query}" | Cabin`);
        const results = await links("#docs-results a");
        expect(results.slice(0, suggested.length)).toEqual(suggested);
    }
});

test("a docs result quotes the page and not its Markdown", async ({ page }) => {
    await page.goto("/docs/search/?q=profile");
    const results = page.locator("#docs-results");
    await expect(results.locator("mark").first()).toBeVisible();
    await expect(results).not.toContainText("](");
});

test("a docs result leads to the passage it quotes", async ({ page }) => {
    await page.setViewportSize({ width: 375, height: 667 });
    await page.goto("/docs/remote-registry/");
    const last = page.locator(".docs-prose p").last();
    const quote = (await last.innerText()).slice(0, 60);
    await page.goto(
        `/docs/remote-registry/?${new URLSearchParams({ highlight: quote })}`,
    );
    await expect(last).toBeInViewport();

    // In code wider than the phone, where each color is an element.
    await page.route("**/docs/check/?*", async (route) => {
        const response = await route.fetch();
        const code = `<pre>${"wide ".repeat(20)}<b>quoted</b> <b>in colors</b></pre>`;
        await route.fulfill({
            response,
            body: (await response.text()).replace("</h1>", `</h1>${code}`),
        });
    });
    await page.goto("/docs/check/?highlight=quoted%20in%20colors");
    const hidden = await page
        .getByText("in colors", { exact: true })
        .evaluate(
            (end) => end.getBoundingClientRect().right - window.innerWidth,
        );
    expect(hidden).toBeLessThan(0);

    // A page whose title in the results is the answer opens at its top.
    await page.goto("/docs/new-and-init/?highlight=new%20package");
    await expect
        .poll(() => page.evaluate(() => CSS.highlights.has("docs-search")))
        .toBe(true);
    expect(await page.evaluate(() => window.scrollY)).toBe(0);
});

test("docs search leads to the highlighted match and back", async ({
    page,
}) => {
    await page.goto("/docs/search/?q=cabin");
    // A page can be found by its address or loosely, without the word.
    await page
        .locator("#docs-results > li", { has: page.locator("mark") })
        .first()
        .getByRole("link")
        .click();
    await expect(page).toHaveURL(/highlight=cabin/);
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
    await expect(page.locator("#docs-search-title")).toContainText("cabin");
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
