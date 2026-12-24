import { readFile, writeFile } from "node:fs/promises";

export const noticesFile = "third-party-notices.txt";

// Vite collects the client modules. Fonts, server-rendered SVG paths and
// generated styles reach the browser without going through those chunks.
export async function addAssetNotices(dir: URL): Promise<void> {
    const file = new URL(noticesFile, dir);
    let notices = await readFile(file, "utf8");

    // Fuse's bundled module credits its author separately from its LICENSE.
    const fuse = await readFile("node_modules/fuse.js/dist/fuse.mjs", "utf8");
    const credit = fuse.match(/^ \* (Copyright .+)$/m)?.[1];
    if (!credit) throw new Error("Missing Fuse.js copyright");
    notices += `\n## Fuse.js source\n\n${credit}\n`;

    for (const name of [
        "@fontsource-variable/cabin",
        "@fontsource/ibm-plex-mono",
        "@lucide/astro",
        "@primer/octicons",
        "tailwindcss",
        "@tailwindcss/typography",
    ]) {
        const license = await readFile(`node_modules/${name}/LICENSE`, "utf8");
        notices += `\n## ${name}\n\n${license}\n`;
    }

    // Vite lists a package without a license file by its heading alone.
    for (const entry of notices.split(/^## /m).slice(1)) {
        const text = entry.trim();
        if (!text.includes("\n")) throw new Error(`No license text: ${text}`);
    }
    await writeFile(file, notices);
}
