/**
 * Says where inline code may break across lines: short code nowhere, and
 * longer code not inside a flag such as `--target`, which a break at its
 * hyphens would garble.  A phone has no room for a longer flag in one piece.
 * A flag takes the rest of its word along, because a search highlights whole
 * words and finds none across two elements.
 *
 * Astro keeps the pages it rendered in `node_modules/.astro`, and does not
 * notice a change of this code.  Delete that directory after one.
 */

interface HtmlNode {
    type: string;
    tagName?: string;
    value?: string;
    properties?: Record<string, unknown>;
    children?: HtmlNode[];
}

const MAX_LENGTH = 24;

// A word of at most that length that starts with a slash, or has a hyphen at its
// start or after a sign, as in `--jobs`, `/utf-8` and `["-stdlib=libc++"]`, but
// not in `dev-dependencies`.
const FLAG = new RegExp(
    `((?<!\\S)(?=\\S{1,${MAX_LENGTH}}(?!\\S))(?:(?:\\S*[^\\w\\s])?-|/)\\S+)`,
);

/** `text` in pieces: those at odd positions are words with a flag in them. */
export function splitAtFlags(text: string): string[] {
    return text.split(FLAG);
}

function mark(node: HtmlNode): void {
    for (const child of node.children ?? []) {
        if (child.tagName === "code") {
            const text = child.children?.[0]?.value ?? "";
            if (text.length <= MAX_LENGTH) {
                child.properties = {
                    ...child.properties,
                    className: ["short-code"],
                };
            }
            child.children = splitAtFlags(text).map((value, at) => {
                const part = { type: "text", value };
                return at % 2 === 0
                    ? part
                    : {
                          type: "element",
                          tagName: "span",
                          properties: { className: ["flag"] },
                          children: [part],
                      };
            });
        } else if (child.tagName !== "pre") {
            mark(child);
        }
    }
}

export function rehypeCodeBreaks() {
    return mark;
}
