import assert from "node:assert/strict";
import { test } from "node:test";
import { formatBytes } from "./format.ts";

test("a size is shown in the largest unit that it fills once rounded", () => {
    const mib = 1024 * 1024;
    for (const [bytes, shown] of [
        [0, "0 B"],
        [1023, "1023 B"],
        [1024, "1.0 KiB"],
        [mib - 52, "1023.9 KiB"],
        [mib - 51, "1.0 MiB"],
        [mib, "1.0 MiB"],
        [1024 * mib - 1, "1.0 GiB"],
        [2048 * 1024 * mib, "2048.0 GiB"],
        [-1, ""],
        [Number.NaN, ""],
    ] as const) {
        assert.equal(formatBytes(bytes), shown, String(bytes));
    }
});
