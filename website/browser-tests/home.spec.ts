import { expect, test } from "./fixtures.ts";

const COMMANDS = "cabin new hello\ncd hello\ncabin run";

for (const viewport of [
    { width: 1280, height: 720 },
    { width: 360, height: 640 },
]) {
    test(`the first screen has the way in, ${viewport.width}px`, async ({
        page,
    }) => {
        await page.setViewportSize(viewport);
        await page.goto("/");
        const main = page.locator("main");
        for (const item of [
            page.locator("h1"),
            main.getByRole("link", { name: "Install Cabin" }),
            main.getByRole("link", { name: "Read the docs" }),
            page.locator("#quickstart code"),
        ]) {
            await expect(item).toBeInViewport({ ratio: 1 });
        }
    });
}

test("large text fits a phone and leaves nothing to scroll sideways", async ({
    page,
}) => {
    await page.setViewportSize({ width: 320, height: 640 });
    await page.goto("/");
    await page.addStyleTag({ content: "html { font-size: 200% !important }" });
    const wide = await page.evaluate(() =>
        [document.documentElement, ...document.querySelectorAll("main pre")]
            .filter((box) => box.scrollWidth > box.clientWidth)
            .map((box) => box.tagName),
    );
    expect(wide).toEqual([]);
});

test("the example copies its commands and nothing else", async ({ page }) => {
    await page.addInitScript(() => {
        navigator.clipboard.writeText = async (text) => {
            document.documentElement.dataset.copied = text;
        };
    });
    await page.goto("/");
    await page.getByRole("button", { name: "Copy commands" }).click();
    await expect(page.locator("html")).toHaveAttribute("data-copied", COMMANDS);
});

test("the recording loads only when a reader opens it", async ({ page }) => {
    const requests: string[] = [];
    page.on("request", (request) => requests.push(request.url()));
    await page.goto("/", { waitUntil: "networkidle" });
    const recording = page.getByText("Play the recording");
    await recording.scrollIntoViewIfNeeded();
    await page.waitForLoadState("networkidle");
    const played = () => requests.some((url) => url.endsWith("/demo.gif"));
    expect(played()).toBe(false);
    await recording.click();
    await expect.poll(played).toBe(true);
    await expect(page.getByRole("img", { name: /recording/ })).toBeVisible();
});

test.describe("while the registry is closed", () => {
    test.use({ baseURL: process.env.SITE_UNAVAILABLE, registry: "refused" });

    test("nothing leads to an empty package list", async ({ page }) => {
        await page.goto("/");
        await expect(page.locator('a[href^="/search"]')).toHaveCount(0);
        await expect(page.locator("main")).toContainText("private alpha");
        await page.locator("#site-search").fill("profiles");
        await page.locator("#site-search").press("Enter");
        await expect(page).toHaveURL(/\/docs\/search\/\?q=profiles$/);
    });
});
