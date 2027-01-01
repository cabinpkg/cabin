import { readdir } from "node:fs/promises";
import path from "node:path";

// Every *.html file under `directory`, which must exist: a check that read no
// page would pass. A directory can have such a name too, as the page of a
// version `1.0.0-rc.html` does.
export async function findHtmlFiles(directory) {
    const entries = await readdir(directory, {
        recursive: true,
        withFileTypes: true,
    });
    return entries
        .filter((entry) => entry.isFile() && entry.name.endsWith(".html"))
        .map((entry) => path.join(entry.parentPath, entry.name));
}
