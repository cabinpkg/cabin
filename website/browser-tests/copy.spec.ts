import type { Locator, Page } from "@playwright/test";
import { expect, test } from "./fixtures.ts";

declare global {
    interface Window {
        /** Answers the oldest copy that still waits. */
        answerCopy(works: boolean): void;
    }
}

/**
 * Not every engine lets a test read the clipboard, so record the writes.  Each
 * waits for `answer`.
 */
async function clipboard(page: Page) {
    await page.addInitScript(() => {
        const waiting: ((works: boolean) => void)[] = [];
        window.answerCopy = (works) => waiting.shift()?.(works);
        navigator.clipboard.writeText = (text) =>
            new Promise((resolve, reject) => {
                document.documentElement.dataset.copied = text;
                waiting.push((works) => (works ? resolve() : reject()));
            });
    });
    return (works: boolean) =>
        page.evaluate((works) => window.answerCopy(works), works);
}

/** What the style sheet shows a reader on a control. */
const shown = (control: Locator) =>
    control.evaluate((one) => getComputedStyle(one, "::after").content);

const COPIES = [
    {
        what: "Dependency",
        path: "/packages/acme/widget/",
        text: '"acme/widget" = "=2.1.0"',
    },
    {
        what: "Code",
        path: "/docs/installation/",
        text: "cargo binstall cabinpkg",
    },
];

for (const { what, path, text } of COPIES) {
    test(`${what}: the button copies the exact text and says how it went`, async ({
        page,
    }) => {
        const answer = await clipboard(page);
        await page.setViewportSize({ width: 320, height: 640 });
        await page.goto(path);
        const button = page
            .getByRole("button", { name: `Copy ${what.toLowerCase()}` })
            .first();
        const notice = page.locator("[data-copy-status]");
        await button.scrollIntoViewIfNeeded();
        const before = await button.boundingBox();

        await button.click();
        await expect(page.locator("html")).toHaveAttribute("data-copied", text);
        expect(await button.textContent()).toBe("Copy");
        expect(await notice.textContent()).toBe("");
        await answer(true);
        await expect(button).toHaveText("Copied");
        await expect(notice).toHaveText(`${what} copied.`);
        await expect(button).toBeFocused();
        expect(await button.boundingBox()).toEqual(before);
        await expect(button).toHaveText("Copy");
        await expect(notice).toBeEmpty();

        await button.click();
        await answer(false);
        await expect(button).toHaveText("Failed");
        await expect(notice).toContainText("Copy failed.");
        expect(await shown(button)).toContain("copy it yourself");
        await expect(button).toBeFocused();
        expect(await button.boundingBox()).toEqual(before);
        expect(await page.evaluate(() => String(getSelection()).trim())).toBe(
            text,
        );

        await button.click();
        await expect(button).toHaveText("Copy");
        expect(await shown(button)).toBe("none");
    });
}

test("only the last copy shows its result", async ({ page }) => {
    const answer = await clipboard(page);
    await page.goto("/docs/installation/");
    const [first, second] = await page
        .getByRole("button", { name: "Copy code" })
        .all();
    await first.click();
    await answer(false);
    await expect(first).toHaveText("Failed");
    await second.click();
    await answer(false);
    await expect(second).toHaveText("Failed");
    await expect(first).toHaveText("Copy");
    await expect(page.locator("[data-copy-status]")).toContainText("failed");

    // An answer that comes after the reader has gone on is nobody's.
    const selected = () => page.evaluate(() => getSelection()?.toString());
    const before = await selected();
    for (const next of [second, first]) {
        await first.click();
        await next.click();
        await answer(false);
        await expect(first).toHaveText("Copy");
        expect(await selected()).toBe(before);
        await answer(true);
        await expect(next).toHaveText("Copied");
    }
});

test("the message of a failed copy gets out of the way", async ({ page }) => {
    const answer = await clipboard(page);
    await page.goto("/docs/installation/");
    const button = page.getByRole("button", { name: "Copy code" }).first();
    // Right below the header, so that the message lies on it.
    const header = await page.locator("header").boundingBox();
    await button.evaluate((one, height) => {
        scrollBy(0, one.getBoundingClientRect().top - height - 8);
    }, header?.height ?? 0);
    // A click by the test runner could scroll the page first.
    await button.dispatchEvent("click");
    await answer(false);
    await expect(button).toHaveText("Failed");
    // It takes no taps from the header, and the button itself scrolls away
    // under it.
    const onTop = await button.evaluate((one) => {
        const above = () => {
            const { x, y } = one.getBoundingClientRect();
            return document.elementFromPoint(x + 8, y - 40)?.closest("header");
        };
        const under = () => {
            scrollBy(0, 40);
            const { x, y } = one.getBoundingClientRect();
            return document.elementFromPoint(x + 8, y + 8)?.closest("header");
        };
        return [Boolean(above()), Boolean(under())];
    });
    expect(onTop).toEqual([true, true]);
    await page.locator("#site-search").click();
    await expect(page.locator("#site-search")).toBeFocused();
    expect(await shown(button)).toBe("none");
});

test("a heading copies its link, and still leads there without a clipboard", async ({
    page,
}) => {
    const answer = await clipboard(page);
    await page.goto("/docs/installation/");
    const url = new URL("/docs/installation/#install-methods", page.url()).href;
    const anchor = page.locator('a.heading-anchor[href="#install-methods"]');
    const notice = page.locator("[data-copy-status]");
    await anchor.focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("html")).toHaveAttribute("data-copied", url);
    expect(await shown(anchor)).toBe('"#"');
    await answer(true);
    await expect(notice).toHaveText("Link copied.");
    await page.keyboard.press("Tab");
    expect(await shown(anchor)).toBe('"✓"');
    await page.keyboard.press("Shift+Tab");
    await expect(page).toHaveURL(url);

    await page.keyboard.press("Enter");
    await answer(false);
    await expect(notice).toContainText("The address bar has the link");
    expect(await shown(anchor)).toBe('"✗"');

    await page.addInitScript(() => {
        Object.defineProperty(navigator, "clipboard", { value: undefined });
    });
    await page.goto("/docs/installation/");
    await expect(page.getByRole("button", { name: /^Copy/ })).toHaveCount(0);
    await anchor.click();
    await expect(page).toHaveURL(url);
});

test("the copy controls take no room that was not reserved", async ({
    page,
}) => {
    const positions = () =>
        page
            .locator(".prose :is(h2, h3, pre)")
            .evaluateAll((all) =>
                all.map((one) =>
                    Math.round(one.getBoundingClientRect().top + scrollY),
                ),
            );
    const script = /DocsLayout[^/]*\.js$/;
    await page.route(script, (route) => route.abort());
    await page.goto("/docs/check/", { waitUntil: "networkidle" });
    await expect(page.locator(".code-block")).toHaveCount(0);
    const before = await positions();
    await page.unroute(script);
    await page.reload({ waitUntil: "networkidle" });
    await expect(page.locator(".code-block")).not.toHaveCount(0);
    expect(await positions()).toEqual(before);
});

test("the link of a heading is large enough to hit", async ({ page }) => {
    await page.goto("/docs/targets/");
    // Whatever font the reader's system has.
    for (const font of ["sans-serif", "Liberation Sans", "monospace"]) {
        const small = await page
            .locator("a.heading-anchor")
            .evaluateAll((links, font) => {
                document.documentElement.style.setProperty(
                    "--local-sans",
                    font,
                );
                return links.filter((link) => {
                    const { width, height } = link.getBoundingClientRect();
                    return width < 24 || height < 24;
                }).length;
            }, font);
        expect(small, font).toBe(0);
    }
});

test("a copy button never lies on the code", async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 640 });
    await page.goto("/docs/profiles/");
    const overlaps = await page.locator(".prose pre").evaluateAll(
        (blocks) =>
            blocks.filter((block) => {
                const button = block.parentElement?.querySelector("button");
                const code = block.querySelector("code");
                if (!button || !code) return true;
                const range = document.createRange();
                range.selectNodeContents(code);
                return (
                    button.getBoundingClientRect().bottom >
                    range.getBoundingClientRect().top
                );
            }).length,
    );
    expect(overlaps).toBe(0);
});
