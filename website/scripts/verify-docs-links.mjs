import { readFile } from "node:fs/promises";
import path from "node:path";
import { SITE_URL } from "../src/lib/constants.ts";
import { findHtmlFiles } from "./lib/find-html-files.mjs";

// Validates the addresses in the built site in three ways:
//  1. Every internal `/docs/...` link (sidebar, nav, rewritten cross-links)
//     resolves to a generated docs page.
//  2. No relative `*.md` link survives in a docs page — that would mean the
//     remark rewriter did not run, and the link would 404 in the browser.
//  3. Every page names the address at which it is served as the canonical
//     one.  Any other spelling, such as `/search` for `/search/` or `/404/`
//     for `/404`, redirects.

const distDirectory = path.resolve(process.env.SITE_DIST ?? "dist");
const docsDirectory = path.join(distDirectory, "docs");

// The address at which the site serves `filePath`.
const addressOf = (filePath) =>
    `/${path.relative(distDirectory, filePath).split(path.sep).join("/")}`
        .replace(/\/index\.html$/, "/")
        .replace(/\.html$/, "");

const generatedPages = new Set();
for (const filePath of await findHtmlFiles(docsDirectory)) {
    if (path.basename(filePath) !== "index.html") {
        continue;
    }
    generatedPages.add(addressOf(filePath));
}

const docsLink = /href="(\/docs\/[^"#]*)(?:#[^"]*)?"/gi;
// A relative Markdown target (not absolute, protocol-relative, root-relative,
// in-page, or mailto) — exactly what the rewriter is responsible for.
const unrewrittenMarkdownLink =
    /href="(?!https?:|\/\/|\/|#|mailto:)([^"]*\.md(?:#[^"]*)?)"/gi;

const problems = [];

for (const filePath of await findHtmlFiles(distDirectory)) {
    const html = await readFile(filePath, "utf8");
    const where = path.relative(process.cwd(), filePath);
    const inDocs = filePath.startsWith(`${docsDirectory}${path.sep}`);

    for (const match of html.matchAll(docsLink)) {
        const target = match[1].endsWith("/") ? match[1] : `${match[1]}/`;
        if (!generatedPages.has(target)) {
            problems.push(`${where}: unresolved docs link -> ${match[1]}`);
        }
    }

    const own = new URL(addressOf(filePath), SITE_URL);
    if (!html.includes(`<link rel="canonical" href="${own}">`)) {
        problems.push(`${where}: canonical address is not ${own}`);
    }

    if (inDocs) {
        for (const match of html.matchAll(unrewrittenMarkdownLink)) {
            problems.push(
                `${where}: un-rewritten relative Markdown link -> ${match[1]}`,
            );
        }
    }
}

if (problems.length > 0) {
    console.error("Address check failed:");
    for (const problem of problems) {
        console.error(`- ${problem}`);
    }
    process.exit(1);
}

console.log(
    `All internal docs links resolve (${generatedPages.size} docs pages), and every page names its own canonical address.`,
);
