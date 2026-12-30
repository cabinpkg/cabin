import assert from "node:assert/strict";
import { test } from "node:test";
import { markdownToPlainText } from "./markdownToPlainText.ts";

test("code keeps the signs that Markdown would take", () => {
    assert.equal(
        markdownToPlainText("*Both* `*` and `1.*` are **wildcards**."),
        "Both * and 1.* are wildcards.",
    );
    assert.equal(
        markdownToPlainText("Run:\n\n```sh\n# all\ncat *.c | wc *.h\n```\n"),
        "Run: # all cat *.c | wc *.h",
    );
    assert.equal(markdownToPlainText("``a ` b`` and *c*"), "a ` b and c");
});

test("a link leaves its text, also one in brackets", () => {
    assert.equal(
        markdownToPlainText("See [`[patch]`](a.md#b), [c](d.md) and `[e]`."),
        "See [patch], c and [e].",
    );
    assert.equal(
        markdownToPlainText(
            "[`shlex`] or [f]\n\n[`shlex`]: https://g.example\n",
        ),
        "shlex or [f]",
    );
});
