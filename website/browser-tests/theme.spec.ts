import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures.ts";

const LIGHT = "rgb(247, 249, 251)";
const DARK = "rgb(16, 21, 27)";
const canvas = (page: Page) =>
    page.evaluate(() => getComputedStyle(document.body).backgroundColor);

/** Choose a theme with the keyboard, as the header offers it. */
async function choose(page: Page, theme: "System" | "Light" | "Dark") {
    const button = page.locator("[data-theme-menu] summary");
    await button.press("Enter");
    await page.keyboard.press("Tab");
    const option = page.getByRole("radio", { name: theme });
    while (!(await option.isChecked())) {
        await page.keyboard.press(theme === "System" ? "ArrowUp" : "ArrowDown");
    }
    await expect(option).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(option).toBeHidden();
    await expect(button).toBeFocused();
}

for (const [system, choice, color] of [
    ["dark", "Light", LIGHT],
    ["light", "Dark", DARK],
] as const) {
    test.describe(`on a ${system} system`, () => {
        test.use({ colorScheme: system });

        test(`${choice} holds from the first frame of every page`, async ({
            page,
        }) => {
            await page.goto("/");
            await choose(page, choice);
            expect(await canvas(page)).toBe(color);

            await page.addInitScript(() => {
                const seen = new Set<string>();
                Object.assign(window, { seen });
                const look = () => {
                    if (document.body) {
                        const { backgroundColor } = getComputedStyle(
                            document.body,
                        );
                        seen.add(backgroundColor);
                    }
                    requestAnimationFrame(look);
                };
                look();
            });
            // Late enough for a script that does not block to be seen.
            await page.route("**/theme.*.js", async (route) => {
                await new Promise((resolve) => setTimeout(resolve, 300));
                await route.fallback();
            });
            for (const path of [
                "/",
                "/docs/manifest/",
                "/packages/acme/widget/",
            ]) {
                await page.goto(path, { waitUntil: "networkidle" });
                const seen = await page.evaluate(() => [
                    ...(window as unknown as { seen: Set<string> }).seen,
                ]);
                expect(seen).toEqual([color]);
                // The bars of the browser take the first color that applies.
                const bars = await page
                    .locator('meta[name="theme-color"]')
                    .evaluateAll((all) =>
                        (all as HTMLMetaElement[])
                            .filter((meta) => matchMedia(meta.media).matches)
                            .map((meta) => meta.content),
                    );
                expect(bars).toEqual([
                    choice === "Light" ? "#f7f9fb" : "#10151b",
                ]);
            }

            await choose(page, "System");
            expect(await canvas(page)).toBe(system === "light" ? LIGHT : DARK);
        });
    });
}

test("only System follows the system while a page is open", async ({
    page,
}) => {
    await page.emulateMedia({ colorScheme: "light" });
    await page.goto("/");
    await expect(page.locator("input[value=system]")).toBeChecked();
    expect(await canvas(page)).toBe(LIGHT);
    await page.emulateMedia({ colorScheme: "dark" });
    expect(await canvas(page)).toBe(DARK);

    await choose(page, "Dark");
    await page.emulateMedia({ colorScheme: "light" });
    expect(await canvas(page)).toBe(DARK);
});

test("an unknown stored theme means System", async ({ page }) => {
    await page.addInitScript(() => localStorage.setItem("theme", "sepia"));
    await page.goto("/");
    await expect(page.locator("input[value=system]")).toBeChecked();
});

test("with storage blocked a choice still changes the page", async ({
    page,
}) => {
    const errors: Error[] = [];
    page.on("pageerror", (error) => errors.push(error));
    await page.addInitScript(() => {
        Object.defineProperty(window, "localStorage", {
            get() {
                throw new DOMException("blocked", "SecurityError");
            },
        });
    });
    await page.goto("/");
    expect(await canvas(page)).toBe(LIGHT);
    await choose(page, "Dark");
    expect(await canvas(page)).toBe(DARK);
    expect(errors).toEqual([]);
});

test("paper gets the light theme", async ({ page }) => {
    await page.goto("/docs/manifest/");
    await choose(page, "Dark");
    await page.locator("[data-theme-menu] summary").click();
    await page.emulateMedia({ media: "print" });
    expect(await canvas(page)).toBe(LIGHT);
    await expect(page.locator("[data-theme-menu]")).toBeHidden();

    // On a small sheet long lines of code wrap, and a table stays a table.
    await page.setViewportSize({ width: 480, height: 700 });
    const cut = await page
        .locator("pre")
        .evaluateAll((all) =>
            all
                .filter((one) => one.scrollWidth > one.clientWidth)
                .map((one) => one.textContent.slice(0, 80)),
        );
    expect(cut).toEqual([]);
    const table = page.locator("table").first();
    await expect(table).toHaveCSS("display", "table");
});

test.describe("with the colors of the system", () => {
    test.use({ registry: "member" });
    test("selection, the current page and quotas still show", async ({
        page,
    }) => {
        await page.emulateMedia({ forcedColors: "active" });
        const outline = (selector: string) =>
            page
                .locator(selector)
                .first()
                .evaluate((node) => getComputedStyle(node).outlineStyle);

        await page.goto("/", { waitUntil: "networkidle" });
        await page.locator("#site-search").pressSequentially("item");
        const options = "#site-search-suggestions li";
        await expect(page.locator(options).first()).toBeVisible();
        await page.locator("#site-search").press("ArrowDown");
        expect(await outline(`${options}[aria-selected=true]`)).toBe("solid");
        expect(await outline(`${options}:not([aria-selected=true])`)).toBe(
            "none",
        );

        await page.goto("/search/");
        await expect(page.locator("#pagination a").first()).toBeVisible();
        expect(await outline("#pagination [aria-current]")).toBe("solid");

        await page.goto("/packages/acme/widget/2.1.0/source/");
        const edge = (current: boolean) =>
            page
                .locator(
                    `[data-slot=file]:${current ? "is" : "not"}([aria-current=true])`,
                )
                .first()
                .evaluate((node) => getComputedStyle(node).borderLeftColor);
        await expect(page.locator("[data-slot=file]").first()).toBeVisible();
        expect(await edge(true)).not.toBe(await edge(false));

        await page.goto("/dashboard/");
        const meter = page.locator("[role=meter]").first();
        await expect(meter).toBeVisible();
        const [track, fill] = await meter.evaluate((node) =>
            [node, node.querySelector("[data-fill]") ?? node].map(
                (one) => getComputedStyle(one).backgroundColor,
            ),
        );
        expect(fill).not.toBe(track);
    });
});

test.describe("without JavaScript", () => {
    test.use({ javaScriptEnabled: false });
    test("the system decides and no dead control shows", async ({ page }) => {
        const styles = async () =>
            page
                .locator("body")
                .evaluate((body) => getComputedStyle(body).backgroundColor);
        await page.emulateMedia({ colorScheme: "light" });
        await page.goto("/");
        expect(await styles()).toBe(LIGHT);
        await page.emulateMedia({ colorScheme: "dark" });
        expect(await styles()).toBe(DARK);
        await expect(page.locator("[data-theme-menu]")).toBeHidden();
    });
});
