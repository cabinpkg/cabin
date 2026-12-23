import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { pathToFileURL } from "node:url";
import { addAssetNotices, noticesFile } from "./assetNotices.ts";

test("the build rejects a bundled package without license text", async (t) => {
    const dir = await mkdtemp(join(tmpdir(), "cabin-notices-"));
    t.after(() => rm(dir, { recursive: true }));
    const out = pathToFileURL(`${dir}/`);
    const file = new URL(noticesFile, out);
    const report =
        "# Licenses\n\n## a - 1.0.0 (MIT)\n\nText\n\n## b - 1.0.0 (MIT)\n";

    await writeFile(file, report);
    await assert.rejects(addAssetNotices(out), /No license text: b - 1\.0\.0/);

    await writeFile(file, `${report}\nText\n`);
    await addAssetNotices(out);
    assert.match(await readFile(file, "utf8"), /^## tailwindcss$/m);
});
