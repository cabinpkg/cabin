import { expect, test } from "./fixtures.ts";

for (const width of [375, 1100, 1280]) {
    test(`the contents of the page follow the reader, ${width}px`, async ({
        page,
    }) => {
        await page.setViewportSize({ width, height: 800 });
        await page.goto("/docs/installation/", { waitUntil: "networkidle" });
        const opener = page.locator("summary", { hasText: "On this page" });
        if (await opener.isVisible()) await opener.click();
        const current = page.locator('[aria-current="location"]:visible');

        await page
            .getByRole("link", { name: "Release archive", exact: true })
            .and(page.locator(":visible"))
            .first()
            .click();
        await expect(current).toHaveText("Release archive");

        await page
            .locator("article .docs-prose")
            .getByRole("link", { name: "Runtime Requirements" })
            .first()
            .click();
        await expect(current).toHaveText("Runtime Requirements");
    });
}

test("a section that starts with a subsection is marked itself", async ({
    page,
}) => {
    await page.setViewportSize({ width: 1280, height: 450 });
    await page.goto("/docs/config/");
    const link = page
        .locator("aside")
        .getByRole("link", { name: "Examples", exact: true });
    await link.click();
    await expect(link).toHaveAttribute("aria-current", "location");

    // The header changes how far a link scrolls while it has the focus.
    await page.setViewportSize({ width: 1440, height: 800 });
    await page.goto("/docs/manifest/#version-requirement-syntax");
    const current = page.locator('aside [aria-current="location"]');
    await expect(current).toHaveText("Version requirement syntax");
    await page
        .getByRole("searchbox")
        .or(page.getByRole("combobox"))
        .first()
        .focus();
    await page.evaluate(() => scrollBy({ top: 18, behavior: "instant" }));
    await page.evaluate(() => new Promise(requestAnimationFrame));
    await expect(current).toHaveText("Version requirement syntax");
});

test("the end of a page marks the linked section until the reader leaves", async ({
    page,
}) => {
    // High enough for the page to end before that section reaches the top.
    await page.setViewportSize({ width: 1440, height: 1080 });
    await page.goto("/docs/config/#build-profile-default");
    const current = page.locator('aside [aria-current="location"]');
    await expect(current).toHaveText("Build profile default");

    // Follow it again, then drag the scrollbar, which sends no other event.
    await current.click();
    await page.evaluate(() => scrollTo({ top: 0, behavior: "instant" }));
    await expect(current).toHaveCount(0);

    // Here the end of the page leaves that section behind the header.
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/docs/performance/#sharing-a-trace");
    await expect(current).toHaveText("Sharing a trace");
    await page.keyboard.press("End");
    await expect(current).not.toHaveText("Sharing a trace");
});

test("the contents list shows a heading with a flag as it is", async ({
    page,
}) => {
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.goto("/docs/lockfile/");
    const changed = await page
        .locator("aside [data-toc-link]")
        .evaluateAll((links) =>
            links
                .map((link) => [
                    (link as HTMLElement).innerText,
                    (link.textContent ?? "").replace(/\s+/g, " ").trim(),
                ])
                .filter(([shown, text]) => shown !== text),
        );
    expect(changed).toEqual([]);
});

test("the sidebar shows the current page in a low window", async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 450 });
    await page.goto("/docs/distribution/", { waitUntil: "networkidle" });
    await expect(
        page.locator('[data-rail] [aria-current="page"]'),
    ).toBeInViewport({ ratio: 0.9 });
});

test("a search finds a flag with its value on the page", async ({ page }) => {
    await page.goto(
        `/docs/language-standards/?highlight=${encodeURIComponent("-std=c++20")}`,
    );
    await expect
        .poll(() =>
            page.evaluate(
                () =>
                    // Browsers without the highlight API get <mark> elements.
                    (CSS.highlights?.get("docs-search")?.size ?? 0) +
                    document.querySelectorAll("mark.search-highlight").length,
            ),
        )
        .toBeGreaterThan(0);
});

test("the wheel moves the page over the contents list", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/docs/installation/", { waitUntil: "networkidle" });
    await page.locator("aside [data-toc-link]").nth(1).hover();
    await page.mouse.wheel(0, 600);
    await expect.poll(() => page.evaluate(() => scrollY)).toBeGreaterThan(300);
});

test("the contents list stays where it is under the pointer", async ({
    page,
}) => {
    await page.setViewportSize({ width: 1280, height: 600 });
    await page.goto("/docs/toolchains/", { waitUntil: "networkidle" });
    const list = page.locator("aside [data-rail]");
    await list.evaluate((rail) => rail.scrollTo(0, rail.scrollHeight));
    const before = await list.evaluate((rail) => rail.scrollTop);
    expect(before).toBeGreaterThan(100);
    await list.locator("[data-toc-link]").last().hover();
    const current = list.locator('[aria-current="location"]');
    await expect(current).toHaveCount(0);
    await page.evaluate(() =>
        scrollTo({
            top: document.documentElement.scrollHeight / 4,
            behavior: "instant",
        }),
    );
    await expect(current).toHaveCount(1);
    expect(await list.evaluate((rail) => rail.scrollTop)).toBe(before);
});

test("a table on a phone scrolls instead of squeezing its text", async ({
    page,
}) => {
    await page.goto("/docs/manifest/");
    await page.setViewportSize({ width: 375, height: 800 });
    const table = page.locator(".docs-prose table:has(th:nth-child(5))");
    await expect(table).toHaveAttribute("tabindex", "0");
    const text = await table
        .locator("td:last-child")
        .first()
        .evaluate((cell) => cell.clientWidth);
    expect(text).toBeGreaterThan(180);
});

test("short code stays on one line where it fits", async ({ page }) => {
    // A flag stays whole in longer code too.
    await page.setViewportSize({ width: 375, height: 800 });
    await page.goto("/docs/package-index/");
    const flag = page
        .locator(".docs-prose td code")
        .getByText("--package", { exact: true })
        .first();
    expect(await flag.evaluate((one) => one.getClientRects().length)).toBe(1);

    for (const [path, width] of [
        ["/docs/manifest/", 375],
        ["/docs/manifest/", 1440],
        ["/docs/dependency-kinds/", 1440],
    ] as const) {
        await page.setViewportSize({ width, height: 800 });
        await page.goto(path);
        const broken = await page
            .locator(".docs-prose :is(p, li, td) > code")
            .evaluateAll((all) =>
                all
                    .filter(
                        (one) =>
                            /^(\w+|--[\w-]+)$/.test(one.textContent) &&
                            one.textContent.length <= 16 &&
                            one.getClientRects().length > 1,
                    )
                    .map((one) => one.textContent),
            );
        expect(broken, `${path} ${width}px`).toEqual([]);
    }
});
