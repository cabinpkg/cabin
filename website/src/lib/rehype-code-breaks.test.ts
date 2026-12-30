import assert from "node:assert/strict";
import { test } from "node:test";
import { splitAtFlags } from "./rehype-code-breaks.ts";

const flags = (text: string) =>
    splitAtFlags(text).filter((_, at) => at % 2 === 1);

test("a flag stays whole, together with the rest of its word", () => {
    assert.deepEqual(flags("cabin run -- --jobs 4"), ["--", "--jobs"]);
    assert.deepEqual(flags("cl /utf-8 a.c"), ["/utf-8"]);
    assert.deepEqual(flags("CXXFLAGS=-stdlib=libc++ make"), [
        "CXXFLAGS=-stdlib=libc++",
    ]);
    assert.deepEqual(flags('cxxflags = ["-stdlib=libc++"]'), [
        '["-stdlib=libc++"]',
    ]);
});

test("a name, a dash and a word too long for a phone may break", () => {
    assert.deepEqual(flags("dev-dependencies - <c-standard>"), []);
    assert.deepEqual(flags("-Wno-pragma-system-header-outside-header"), []);
});
