import assert from "node:assert/strict";
import { test } from "node:test";
import { setImmediate } from "node:timers/promises";
import { enableDependencyCopy } from "./dependencyCopy.ts";

const line = '"acme/widget" = "=3.0.0-rc.1"';

test("copy writes only the requirement and reports the result of each attempt", async () => {
    const button = Object.assign(new EventTarget(), { hidden: true });
    const status = { textContent: "" };
    const writes: string[] = [];
    enableDependencyCopy(button, line, status, {
        async writeText(text) {
            writes.push(text);
            if (writes.length > 1) throw new Error("Access denied");
        },
    });
    assert.equal(button.hidden, false);
    button.dispatchEvent(new Event("click"));
    await setImmediate();
    assert.deepEqual(writes, [line]);
    assert.match(status.textContent, /copied/i);

    button.dispatchEvent(new Event("click"));
    await setImmediate();
    assert.deepEqual(writes, [line, line]);
    assert.match(status.textContent, /copy failed/i);
    assert.match(status.textContent, /manually/i);
});

test("without clipboard access the copy button stays hidden", () => {
    const button = Object.assign(new EventTarget(), { hidden: true });
    enableDependencyCopy(button, line, { textContent: "" }, undefined);
    assert.equal(button.hidden, true);
});
