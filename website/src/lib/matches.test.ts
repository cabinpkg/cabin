import assert from "node:assert/strict";
import { test } from "node:test";
import { excerptAround, searchTerms, splitAtTerms } from "./matches.ts";

test("a result marks each word of the query, whatever it contains", () => {
    const marked = (text: string, query: string) =>
        splitAtTerms(text, searchTerms(query)).filter((_, i) => i % 2 === 1);
    assert.deepEqual(marked("Zlib, a C library", "zlib a"), ["Zlib"]);
    assert.deepEqual(marked("gtk+ and c++ (or c)", "C++ gtk+"), [
        "gtk+",
        "c++",
    ]);
    assert.deepEqual(marked("cabin builds C and C++ code", "C C++"), [
        "C",
        "C++",
    ]);
    assert.deepEqual(marked("cabin.toml", "cabin cabin.toml"), ["cabin.toml"]);
    assert.deepEqual(marked("anything", " "), []);
});

test("an excerpt shows the query in its surroundings", () => {
    const text = `${"before ".repeat(100)}the depfile reader ${"after ".repeat(100)}`;
    const excerpt = excerptAround(text, "Depfile Reader") ?? "";
    assert.match(excerpt, /^… before .*the depfile reader after .*…$/);
    assert.ok(excerpt.length <= 210);
    assert.equal(excerptAround("short text", "short"), "short text");
    assert.equal(excerptAround(text, "nowhere"), null);
    const path = `${"before ".repeat(9)}${"dir/".repeat(30)}file`;
    assert.equal(excerptAround(path, "file"), "… file");
});

test("the name of the language does not decide the place of an excerpt", () => {
    const text = `C flags ${"before ".repeat(50)}the sanitizer`;
    assert.match(excerptAround(text, "C sanitizer") ?? "", /sanitizer$/);
    assert.equal(excerptAround("A C library", "c"), "A C library");
    const libraries = `a static library ${"before ".repeat(50)}a C library`;
    assert.match(excerptAround(libraries, "C library") ?? "", /a C library$/);
    const plain = `Plain cabin tree ${"before ".repeat(50)}in plain C`;
    assert.match(excerptAround(plain, "plain C") ?? "", /in plain C$/);
});

test("a question's other words do not decide the place of an excerpt", () => {
    const text = `What it is ${"before ".repeat(50)}a depfile`;
    assert.match(excerptAround(text, "what is a depfile") ?? "", /a depfile$/);
    assert.equal(excerptAround("whatever it is", "what is testing"), null);
});

test("an excerpt comes from the text after the heading", () => {
    const heading = "Build profiles ";
    const text = `${heading}${"before ".repeat(50)}profiles in full`;
    assert.match(
        excerptAround(text, "build profiles", heading.length) ?? "",
        /^… .*profiles in full$/,
    );
    assert.equal(excerptAround(text, "build", heading.length), null);
    assert.equal(
        excerptAround(`${heading}Pick one`, "one", heading.length),
        "Pick one",
    );
});

test("an excerpt keeps its match in a text without spaces after it", () => {
    const text = `lib zlib${"x".repeat(300)}`;
    assert.match(excerptAround(text, "zlib") ?? "", /^lib zlibx+…$/);
});
