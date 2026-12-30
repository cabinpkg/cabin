import assert from "node:assert/strict";
import { test } from "node:test";
import { createDocsSearch, type DocsSearchItem } from "./docsSearch.ts";

function page(slug: string, title: string, content: string): DocsSearchItem {
    return {
        title,
        href: slug ? `/docs/${slug}/` : "/docs/",
        excerpt: content.slice(0, 200),
        preview: content.slice(0, 200),
        start: 0,
        content,
    };
}

const filler = "The build reads each source file once and then links it. ";
const long = (text: string) => filler.repeat(80) + text + filler.repeat(80);

const pages = [
    page("", "Documentation", `Start here. ${filler}`),
    page("installation", "Installation", long("Get the installer.")),
    page("manifest", "cabin.toml reference", long("Keys of cabin.toml.")),
    page("config", "Configuration files", "The lockfile and cabin.lock."),
    page("standards", "Language standards", long("C++20 or C++17, not C#.")),
    page("targets", "Targets", long("A C library, with --std=c17 (or later).")),
    page("scripts", "Build scripts", "Runs before the build."),
    page("lockfile", "cabin.lock reference", long("A lockfile pins it.")),
    page("vendoring", "Vendoring", `${long("sources")} offline.`),
];
const search = createDocsSearch(pages);
const slugs = (query: string) =>
    search.search(query).map(({ href }) => href.slice(6, -1));

test("the page with that name comes first", () => {
    for (const [query, slug] of [
        ["lockfile", "lockfile"],
        ["cabin.lock", "lockfile"],
        ["Manifest", "manifest"],
        ["cabin.toml", "manifest"],
        ["  build \t SCRIPTS ", "scripts"],
        ["build script", "scripts"],
        ["installation", "installation"],
    ]) {
        assert.equal(slugs(query)[0], slug, query);
    }
    const renamed = [...pages, page("new-and-init", "A package", "Text.")];
    const found = createDocsSearch(renamed).search("New  and init");
    assert.equal(found[0], renamed.at(-1));
});

test("the page with that title comes first, however often others use it", () => {
    const named = page("a", "Port", "Text.");
    const other = page("b", "Port of ports", "port ".repeat(50));
    assert.equal(createDocsSearch([other, named]).search("port")[0], named);
});

test("pages with every word precede those that are only similar", () => {
    const similar = page("a", "Capture", "Captured.");
    const literal = page("b", "Other", long("a rapture"));
    assert.deepEqual(createDocsSearch([similar, literal]).search("rapture"), [
        literal,
        similar,
    ]);
    // Too far apart for Fuse to find anything.
    const apart = page("c", "Other", `zebra ${long("")} quokka`);
    assert.deepEqual(
        createDocsSearch([similar, apart]).search("quokka zebra"),
        [apart],
    );
});

test("a word counts wherever it is, and one of them is not enough", () => {
    const apart = page("a", "Creating a package", "Makes a binary.");
    const partial = page("b", "Binary", "A binary.");
    assert.equal(
        createDocsSearch([partial, apart]).search("creating binary")[0],
        apart,
    );
});

function order(query: string, ...pages: [title: string, content: string][]) {
    const items = pages.map(([title, content], i) =>
        page(`p${i}`, title, content),
    );
    return createDocsSearch(items)
        .search(query)
        .map((item) => items.indexOf(item));
}

test("titles, whole phrases and frequent words come first", () => {
    assert.deepEqual(
        order("port", ["A", "port"], ["B", "port port"], ["C", "port"]),
        [1, 0, 2],
    );
    assert.deepEqual(
        order("port", ["A", "port ".repeat(5)], ["Port list", "port"]),
        [1, 0],
    );
    assert.deepEqual(
        order("new port", ["A", "port, new, port"], ["B", "a new port"]),
        [1, 0],
    );
    // Not the page that has one of the words a lot.
    assert.deepEqual(
        order(
            "new port",
            ["A", `new, ${"port ".repeat(9)}`],
            ["B", "new, port, ".repeat(5)],
        ),
        [1, 0],
    );
});

test("a page about something precedes a long one that also uses the word", () => {
    assert.deepEqual(
        order(
            "new project",
            ["A", long("new project, new, project")],
            ["B", "Start a new project."],
        ),
        [1, 0],
    );
});

test("a question finds the page without the words around it", () => {
    assert.deepEqual(
        order(
            "how do I install Cabin",
            ["A", "How do you install it? Cabin does."],
            ["Installing", "Get Cabin."],
        ),
        [1, 0],
    );
});

test("equal pages keep the order of similarity", () => {
    // As long, but more words around it.
    assert.deepEqual(
        order("port", ["A", "port a b c d"], ["B", "port abcdefg"]),
        [1, 0],
    );
});

test("signs in a query are text, and C is not C++", () => {
    assert.equal(slugs("C++20")[0], "standards");
    assert.equal(slugs("--std=c17 (or")[0], "targets");
    assert.equal(slugs("C library")[0], "targets");
    assert.doesNotThrow(() => slugs("(.*[+?"));
    assert.ok(!slugs(".*").includes("installation"));
});

test("a typo still finds its page", () => {
    assert.equal(slugs("installasion")[0], "installation");
    assert.equal(slugs("vendering")[0], "vendoring");
    assert.deepEqual(slugs("zzzzqqqq"), []);
});

test("without a word to look for, nothing is ranked as a literal match", () => {
    const before = [...pages];
    assert.deepEqual(search.search(" \n "), before);
    // One letter: whatever Fuse makes of it, and no page twice.
    const found = search.search("x");
    assert.equal(new Set(found).size, found.length);
    search.search("lockfile");
    assert.deepEqual(pages, before);
});
