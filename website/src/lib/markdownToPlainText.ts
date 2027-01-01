// CommonMark matches reference-link labels case-insensitively after collapsing
// internal whitespace.
function normalizeRefLabel(label: string): string {
    return label.replace(/\s+/g, " ").trim().toLowerCase();
}

/**
 * Strip Markdown to readable plain text for full-text indexing and previews.
 * The structure is lost on purpose. Prose is kept, and so is code, because
 * readers search for file paths, manifest snippets and commands.
 */
export function markdownToPlainText(markdown: string): string {
    // Code waits outside the text, where nothing takes its signs for Markdown.
    const code: string[] = [];
    const setAside = (text: string) => `\0${code.push(text) - 1}\0`;
    const prose = markdown
        .replace(
            /^[ \t]*(```|~~~)[^\n]*\n([\s\S]*?)^[ \t]*\1[^\n]*$/gm,
            (_, _fence, text) => ` ${setAside(text)} `,
        )
        .replace(/(?<!`)(`+)(?!`)([^\0]*?)(?<!`)\1(?!`)/g, (_, _run, text) =>
            setAside(text),
        );
    const withCode = (text: string) =>
        text.replace(/\0(\d+)\0/g, (_, index) => code[index]);

    // The labels that a definition names (`[shlex]: https://...`). Below, text
    // in brackets alone is a link only if it is one of them; any other keeps its
    // brackets.
    const referenceLabels = new Set<string>();
    for (const match of prose.matchAll(/^\s{0,3}\[([^\]]+)\]:\s*\S+/gm)) {
        referenceLabels.add(normalizeRefLabel(withCode(match[1])));
    }

    return withCode(
        prose
            .replace(/<!--[\s\S]*?-->/g, " ") // HTML comments
            .replace(/^\s{0,3}\[[^\]]+\]:\s*\S+(?:\s+"[^"]*")?\s*$/gm, " ") // reference link definitions
            .replace(/!\[[^\]]*\]\([^)]*\)/g, " ") // images
            .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1") // inline links -> link text
            .replace(/\[([^\]]+)\](?!\()/g, (whole, label) =>
                referenceLabels.has(normalizeRefLabel(withCode(label)))
                    ? label
                    : whole,
            )
            .replace(/^\s{0,3}#{1,6}\s+/gm, "") // ATX heading markers
            .replace(/^\s{0,3}>\s?/gm, "") // blockquote markers
            .replace(/^\s*[-*+]\s+/gm, "") // unordered list bullets
            .replace(/^\s*\d+\.\s+/gm, "") // ordered list markers
            .replace(/^[\s:|-]+$/gm, " ") // table separator rows
            .replace(/\|/g, " ") // remaining table pipes
            // Collapse whitespace *before* unwrapping emphasis so soft-wrapped
            // **bold** / *italic* spans match (these docs hard-wrap prose).
            .replace(/\s+/g, " ")
            // Unwrap emphasis / strikethrough by matching delimiter *pairs* that
            // wrap text.  `_` is never stripped; it is an identifier char, and
            // CommonMark treats intraword `_` as literal anyway.
            .replace(/\*\*([^*\s](?:[^*]*[^*\s])?)\*\*/g, "$1") // bold
            .replace(/\*([^*\s](?:[^*]*[^*\s])?)\*/g, "$1") // italic
            .replace(/~~([^~\s](?:[^~]*[^~\s])?)~~/g, "$1"), // strikethrough
    )
        .replace(/\s+/g, " ")
        .trim();
}
