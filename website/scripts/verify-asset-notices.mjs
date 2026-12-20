import assert from "node:assert/strict";
import { glob, readFile } from "node:fs/promises";
import path from "node:path";
import { noticesFile } from "../src/lib/assetNotices.ts";

const dist = process.env.SITE_DIST ?? "dist";
for (const ext of ["js", "css"]) {
    const files = await Array.fromAsync(
        glob(`_astro/**/*.${ext}`, { cwd: dist }),
    );
    assert.ok(files.length, `No bundled .${ext} assets`);
    for (const file of files) {
        const asset = await readFile(path.join(dist, file), "utf8");
        // The bundler adds the link to scripts only. A stylesheet needs the
        // comment in its source, as in src/styles/global.css.
        assert.ok(
            asset.includes(` /${noticesFile} `),
            `Missing notice link in ${file}`,
        );
    }
}
