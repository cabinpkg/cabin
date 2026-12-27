// Progressive enhancement, from the visitor's side: the key public
// pages must carry their meaningful content in static HTML, visible
// with JavaScript disabled or broken. The progressive-independence
// check keeps /api/ out of the markup; this one proves the markup that
// remains is worth rendering - a script-less homepage, docs page,
// search page, package page, and 404 each keep their core content, and
// JS-only sections ship `hidden` instead of as empty shells. Check the
// dashboard's scope help when signed in and when signed out.
import { readFile, stat } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parse } from "parse5";

// What a script-less visitor can read: the page's text and markup with
// the never-rendered subtrees removed - <head>, <script>, <style>,
// <template>, and anything under a `hidden` attribute. CSS-hidden
// content (Tailwind's `hidden` class and its responsive variants) is
// deliberately out of the model: `lg:block` and friends make its
// visibility viewport-dependent, which no lexical check can settle.
//
// parse5 keeps <template> children on `node.content`, which the walk
// never visits - the tag-set entry is what keeps templates excluded if
// a `.content` visit is ever added.
const INVISIBLE_TAGS = new Set(["head", "script", "style", "template"]);
const SHELL_PANELS = new Set([
    "data-shell-loading",
    "data-shell-error",
    "data-shell-signed-out",
    "data-shell-content",
]);

function attribute(node, name) {
    return node.attrs?.find((entry) => entry.name === name)?.value;
}

// By default, parse as a script-less browser (scriptingEnabled: false),
// so <noscript> children are real elements: their text and links count
// as visible - they render exactly when scripts do not - and `hidden`
// works inside them. `mainText` is the <main> subtree only: the
// header/footer chrome alone is a few hundred characters on every
// page, so any floor over whole-page text would pass on an empty
// client-rendered shell.
// With revealPanel, report only links within the selected account panel.
// A link in the shared header cannot replace a link within the panel.
export function visibleContent(
    html,
    { revealPanel, scriptingEnabled = Boolean(revealPanel) } = {},
) {
    const mainIds = new Set();
    const headings = [];
    const links = [];
    const textParts = [];
    const mainParts = [];
    let section;
    const walk = (node, intoHeading, intoLink, inMain, inShell, inPanel) => {
        const panel =
            inShell && node.attrs?.find(({ name }) => SHELL_PANELS.has(name));
        if (
            INVISIBLE_TAGS.has(node.tagName) ||
            (scriptingEnabled && node.tagName === "noscript") ||
            (panel
                ? panel.name !== revealPanel
                : attribute(node, "hidden") !== undefined)
        ) {
            return;
        }
        if (node.nodeName === "#text") {
            textParts.push(node.value);
            if (inMain) {
                mainParts.push(node.value);
            }
            intoHeading?.push(node.value);
            intoLink?.push(node.value);
            return;
        }
        // Links carry their visible text and whether they sit in
        // <main>, so callers can require a usable content link - not a
        // bare `<a href>` shell, and not one the shared chrome happens
        // to provide.
        const selected = inPanel || Boolean(panel);
        const href =
            node.tagName === "a" && (!revealPanel || selected)
                ? attribute(node, "href")
                : undefined;
        const linkText = href === undefined ? intoLink : [];
        const heading = node.tagName === "h1" ? [] : intoHeading;
        const within = inMain || node.tagName === "main";
        // The session probe can only reveal descendants of the account shell.
        const shell =
            inShell ||
            (revealPanel &&
                attribute(node, "data-account-shell") !== undefined);
        const id = attribute(node, "id");
        // The registry guide groups its topics under second-level headings.
        if (within && (node.tagName === "h1" || node.tagName === "h2")) {
            section = id;
        }
        if (within && id) {
            mainIds.add(id);
        }
        for (const child of node.childNodes ?? []) {
            walk(child, heading, linkText, within, shell, selected);
        }
        if (node.tagName === "h1") {
            headings.push({ text: heading.join(""), main: within });
        }
        if (href !== undefined) {
            const link = { href, text: linkText.join(""), main: within };
            if (within && section) {
                link.section = section;
            }
            links.push(link);
        }
    };
    walk(parse(html, { scriptingEnabled }), undefined, undefined, false);
    const normalize = (raw) => raw.replace(/\s+/g, " ").trim();
    const normalized = (entry) => ({ ...entry, text: normalize(entry.text) });
    return {
        text: normalize(textParts.join(" ")),
        mainText: normalize(mainParts.join(" ")),
        mainIds,
        headings: headings.map(normalized),
        links: links.map(normalized),
    };
}

// Registry statistics are registry data end to end, so each element
// carrying `marker` (the homepage's band, a package page's downloads)
// must ship `hidden` (a script reveals it after a successful fetch):
// without JS - or with the registry down - the visitor gets the page
// without it, never an empty strip. Every match must be hidden, so a
// second, unhidden one cannot mask the first.
export function shipsHidden(html, marker) {
    let found = null;
    const walk = (node) => {
        if (attribute(node, marker) !== undefined) {
            const hidden = attribute(node, "hidden") !== undefined;
            found = found === null ? hidden : found && hidden;
        }
        for (const child of node.childNodes ?? []) {
            walk(child);
        }
    };
    walk(parse(html, { scriptingEnabled: false }));
    return found;
}

// The visible text of each outermost element carrying `marker`,
// collapsing whitespace for prose but preserving it for copied code.
export function markedText(html, marker, { preserveWhitespace = false } = {}) {
    const found = [];
    // `into` collects the text of the marked element the walk is inside.
    const walk = (node, into) => {
        if (
            INVISIBLE_TAGS.has(node.tagName) ||
            attribute(node, "hidden") !== undefined
        ) {
            return;
        }
        if (node.nodeName === "#text") {
            into?.push(node.value);
            return;
        }
        const marked =
            into === undefined && attribute(node, marker) !== undefined;
        const parts = marked ? [] : into;
        for (const child of node.childNodes ?? []) {
            walk(child, parts);
        }
        if (marked) {
            const text = parts.join("").trim();
            found.push(preserveWhitespace ? text : text.replace(/\s+/g, " "));
        }
    };
    walk(parse(html, { scriptingEnabled: false }), undefined);
    return found;
}

// An available catalog can legitimately list no packages. Both states
// still need a readable index for search and the header typeahead.
export async function packageIndexMatches(directory, expected) {
    const file = path.join(directory, "packages.json");
    const listed = await readFile(file, "utf8");
    if (expected === null) {
        // An unavailable catalog requires the exact empty response.
        return listed === "[]";
    }
    const items = JSON.parse(listed).map((item) => [
        item.name,
        item.version,
        item.description,
        item.keywords,
    ]);
    return JSON.stringify(items) === JSON.stringify(expected);
}

// The <main> content floor: enough visible prose to be worth
// rendering. Deliberately far below what the pages actually carry -
// the check catches a page collapsing to an empty client-rendered
// shell, not copy edits - and chrome never counts toward it.
const MIN_VISIBLE_TEXT = 200;

if (process.argv[1] === fileURLToPath(import.meta.url)) {
    const distDirectory = path.resolve(process.env.SITE_DIST ?? "dist");
    const failures = [];
    const page = async (relativePath, options) => {
        const html = await readFile(
            path.join(distDirectory, relativePath),
            "utf8",
        );
        const content = visibleContent(html, options);
        const expect = (condition, requirement) => {
            if (!condition) {
                failures.push(`${relativePath}: ${requirement}`);
            }
        };
        return { html, content, expect };
    };

    {
        const home = await page("index.html");
        home.expect(
            home.content.headings.some((h) => h.main && h.text.length > 0),
            "carries its own non-empty visible <h1> in <main>",
        );
        home.expect(
            home.content.mainText.length >= MIN_VISIBLE_TEXT,
            "carries meaningful visible text without JavaScript",
        );
        home.expect(
            shipsHidden(home.html, "data-registry-stats") === true,
            "ships the registry stats band hidden (JS reveals it)",
        );
    }
    {
        const dashboard = await page("dashboard/index.html");
        // Check the public destination independently of the link builder.
        const scopeHelp = "/docs/remote-registry/#scopes";
        for (const state of ["signed-out", "content"]) {
            const revealPanel = `data-shell-${state}`;
            dashboard.expect(
                shipsHidden(dashboard.html, revealPanel) === true,
                `hides the ${state} panel until the session check`,
            );
            const { links } = visibleContent(dashboard.html, { revealPanel });
            dashboard.expect(
                links.some(
                    (link) => link.main && link.href === scopeHelp && link.text,
                ),
                `offers a readable scope help link in the ${state} state`,
            );
        }
        const ownership =
            "https://cabinpkg.com/policies#scopes-and-package-ownership";
        for (const href of [scopeHelp, ownership]) {
            const { pathname, hash } = new URL(href, "https://cabinpkg.com");
            const relativePath = path.join(pathname, "index.html");
            let target;
            try {
                target = await page(relativePath, { scriptingEnabled: true });
            } catch {
                failures.push(`${relativePath}: page missing from the build`);
                continue;
            }
            target.expect(
                target.content.mainIds.has(hash.slice(1)),
                `unresolved section link -> ${href}`,
            );
            if (href === scopeHelp) {
                const { links, mainIds } = target.content;
                const onward = links.filter(
                    (link) => link.section === hash.slice(1),
                );
                target.expect(
                    onward.some((link) => link.href === ownership && link.text),
                    "links to the scope ownership policy",
                );
                for (const { href: next } of onward) {
                    if (next.startsWith("#")) {
                        target.expect(
                            mainIds.has(decodeURIComponent(next.slice(1))),
                            `unresolved section link -> ${next}`,
                        );
                    }
                }
            }
        }
    }
    {
        const docs = await page("docs/index.html");
        docs.expect(
            docs.content.headings.some((h) => h.main && h.text.length > 0),
            "carries its own non-empty visible <h1> in <main>",
        );
        docs.expect(
            docs.content.mainText.length >= MIN_VISIBLE_TEXT,
            "carries meaningful visible text without JavaScript",
        );
    }
    {
        // Expectations come from the catalog the build read (.catalog/,
        // src/lib/catalog.ts), never from what the build happened to
        // emit, so losing route generation (the latest pages or the
        // per-version ones) is a failure instead of a shrunken
        // expectation.
        const catalogInput = (file) =>
            readFile(path.resolve(".catalog", file), "utf8");
        const provenance = JSON.parse(await catalogInput("provenance.json"));
        const emitted = await readFile(
            path.join(distDirectory, "catalog-provenance.json"),
            "utf8",
        ).catch(() => "");
        if (emitted !== JSON.stringify(provenance)) {
            failures.push(
                "catalog-provenance.json: does not record the catalog the build read",
            );
        }
        const search = await page("search/index.html");
        const packageLinks = search.content.links.filter(
            (link) =>
                link.main &&
                link.href.startsWith("/packages/") &&
                link.text.length > 0,
        );
        if (provenance.state === "available") {
            const { packages } = JSON.parse(await catalogInput("catalog.json"));
            // Script-less visitors can reach every package, in <main> and
            // with link text, so neither a chrome link nor a bare
            // `<a href>` shell counts.
            search.expect(
                packageLinks.length === packages.length &&
                    packages.every(
                        ({ name, latest }, i) =>
                            packageLinks[i].href === `/packages/${name}` &&
                            packageLinks[i].text.includes(name) &&
                            packageLinks[i].text.includes(`v${latest}`),
                    ),
                "links every package in catalog order with its name and latest version",
            );
            // scripts/search.ts re-paginates into this element, even
            // when the static render has a single page.
            search.expect(
                packages.length === 0 ||
                    search.html.includes('id="pagination"'),
                "ships the #pagination element the search script fills",
            );
            const { DEFAULT_SEARCH_PER_PAGE } = await import(
                "../src/lib/constants.ts"
            );
            // The description and keywords each page must show, in order.
            // Both sides are trimmed: a description may be all characters
            // that JavaScript counts as blank.
            const shows = (html, markers, records) =>
                JSON.stringify(
                    markers.flatMap((marker) =>
                        markedText(html, marker, { preserveWhitespace: true }),
                    ),
                ) ===
                JSON.stringify(
                    [
                        ...records.map((record) => record.description),
                        ...records.map((record) => record.keywords?.join(", ")),
                    ]
                        .filter(Boolean)
                        .map((text) => text.trim()),
                );
            const latestRecords = packages.map(({ latest, versions }) =>
                versions.find(({ version }) => version === latest),
            );
            search.expect(
                shows(
                    search.html,
                    ["data-result-description", "data-result-keywords"],
                    latestRecords.slice(0, DEFAULT_SEARCH_PER_PAGE),
                ),
                "shows the latest version's description and keywords on each card",
            );
            // The search index lists each package's latest version, in
            // the catalog's order.
            const expectedIndex = packages.map(({ name, latest }, i) => {
                const { description = null, keywords = [] } = latestRecords[i];
                return [name, latest, description, keywords];
            });
            if (!(await packageIndexMatches(distDirectory, expectedIndex))) {
                failures.push(
                    "packages.json: does not list the catalog's packages with their latest versions' details",
                );
            }
            // Each page must carry its own package's install snippet,
            // not just any snippet, and link its own version's files.
            const { getPackageArchiveUrl } = await import(
                "../src/lib/packages.ts"
            );
            const expectations = packages.flatMap(
                ({ name, latest, versions }) => [
                    {
                        name,
                        record: versions.find(
                            ({ version }) => version === latest,
                        ),
                        isIndex: true,
                    },
                    ...versions.map((record) => ({
                        name,
                        record,
                        isIndex: false,
                    })),
                ],
            );
            for (const { name, record, isIndex } of expectations) {
                const { version, revision, license } = record;
                const snippet = `"${name}" = "=${version}"`;
                const versionHref = `/packages/${name}/${version}`;
                const relativePath = path.join(
                    "packages",
                    name,
                    isIndex ? "" : version,
                    "index.html",
                );
                let detail;
                try {
                    detail = await page(relativePath);
                } catch {
                    failures.push(
                        `${relativePath}: page missing from the build`,
                    );
                    continue;
                }
                const lines = markedText(detail.html, "data-dependency-line", {
                    preserveWhitespace: true,
                });
                detail.expect(
                    detail.content.mainText.includes("[dependencies]") &&
                        lines.length === 1 &&
                        lines[0] === snippet,
                    "offers just this version's dependency line for copying",
                );
                detail.expect(
                    shipsHidden(detail.html, "data-copy-dependency") === true,
                    "keeps the copy button hidden until the clipboard is available",
                );
                detail.expect(
                    markedText(detail.html, "data-copy-status").length === 1,
                    "has a status region for copy feedback",
                );
                // One row holding exactly this version's license (page text
                // collapses whitespace, which an SPDX expression may carry),
                // or no row for a version without one.
                const shown = markedText(detail.html, "data-license");
                detail.expect(
                    license === undefined
                        ? shown.length === 0
                        : shown.length === 1 &&
                              shown[0] === license.replace(/\s+/g, " ").trim(),
                    "shows exactly this version's license in static text",
                );
                detail.expect(
                    shows(
                        detail.html,
                        ["data-description", "data-keywords"],
                        [record],
                    ),
                    "shows exactly this version's description and keywords",
                );
                detail.expect(
                    shipsHidden(detail.html, "data-downloads-total") === true &&
                        shipsHidden(detail.html, "data-package-downloads") ===
                            true,
                    "ships the package's downloads hidden (JS reveals them)",
                );
                const revisions = markedText(detail.html, "data-revision");
                detail.expect(
                    revisions.length === 1 && revisions[0] === revision,
                    "shows this version's packaging revision separately",
                );
                const linksTo = (text, href) =>
                    detail.content.links.some(
                        (link) =>
                            link.main &&
                            link.text === text &&
                            link.href === href,
                    );
                if (isIndex) {
                    detail.expect(
                        linksTo(`v${version}`, versionHref),
                        "links the latest version number to its permalink",
                    );
                }
                detail.expect(
                    linksTo("Browse files", `${versionHref}/source`),
                    "Browse files opens this version's source viewer",
                );
                const archive = getPackageArchiveUrl({
                    name,
                    version,
                    revision,
                });
                detail.expect(
                    linksTo("Package ZIP", archive),
                    "Package ZIP downloads this version's archive",
                );
                for (const field of [
                    "repository",
                    "homepage",
                    "documentation",
                ]) {
                    const url = record[field];
                    detail.expect(
                        url === undefined || linksTo(url, url),
                        `links this version's ${field}`,
                    );
                }
            }
            // Each version's viewer is JS-only by design: it ships its
            // frame hidden, and a script-less visitor keeps the way
            // back to the version's page.
            for (const { name, versions } of packages) {
                for (const { version } of versions) {
                    const versionHref = `/packages/${name}/${version}`;
                    const relativePath = path.join(
                        ...versionHref.split("/").slice(1),
                        "source",
                        "index.html",
                    );
                    let viewer;
                    try {
                        viewer = await page(relativePath);
                    } catch {
                        failures.push(
                            `${relativePath}: page missing from the build`,
                        );
                        continue;
                    }
                    viewer.expect(
                        shipsHidden(viewer.html, "data-source-archive") ===
                            true,
                        "ships the viewer hidden (JS reveals it)",
                    );
                    viewer.expect(
                        viewer.content.links.some(
                            (link) =>
                                link.main &&
                                link.href === versionHref &&
                                link.text.length > 0,
                        ),
                        "keeps a script-less link back to the version's page",
                    );
                }
            }
        } else {
            // While the registry refuses anonymous catalog reads, the
            // site says so and lists nothing.
            search.expect(
                search.html.includes('id="catalog-unavailable"') &&
                    search.content.mainText.includes("private alpha") &&
                    packageLinks.length === 0,
                "says the catalog is unavailable and links no package",
            );
            if (!(await packageIndexMatches(distDirectory, null))) {
                failures.push("packages.json: lists packages");
            }
            if (
                await stat(path.join(distDirectory, "packages")).then(
                    () => true,
                    () => false,
                )
            ) {
                failures.push("packages/: package pages were rendered");
            }
        }
    }
    {
        // The source viewer is JS-only by design; the check pins its
        // noscript fallback staying reachable (deleting it, or moving
        // it inside the shell's hidden content slot, loses the link).
        // `main` keeps a chrome /search link from masking a deletion.
        const source = await page("dashboard/source/index.html");
        for (const href of [
            "/search",
            "https://github.com/cabin-ports/ports",
        ]) {
            source.expect(
                source.content.links.some(
                    (link) =>
                        link.main && link.href === href && link.text.length > 0,
                ),
                `keeps a script-less fallback link to ${href}`,
            );
        }
    }
    {
        const notFound = await page("404.html");
        notFound.expect(
            notFound.content.mainText.includes("404"),
            "names the 404 in visible text",
        );
        notFound.expect(
            notFound.content.headings.some((h) => h.main && h.text.length > 0),
            "carries its own non-empty visible <h1> in <main>",
        );
    }

    if (failures.length > 0) {
        console.error("Static content check failed:");
        for (const failure of failures) {
            console.error(`- ${failure}`);
        }
        process.exit(1);
    }

    console.log(
        "Public pages keep script-less content and the dashboard offers scope help.",
    );
}
