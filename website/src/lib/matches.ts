// Where a search query occurs in a text.  Result lists and the docs pages they
// lead to mark the same terms.

/**
 * The words of a query worth marking.  A single letter would match everywhere,
 * except for the name of the language.
 */
export function searchTerms(query: string): string[] {
    return [
        ...new Set(
            query
                .toLowerCase()
                .split(/\s+/)
                .filter((term) => term.length >= 2 || term === "c"),
        ),
    ];
}

const FILLERS = new Set(
    "an and are by can do does for from how in is it my of on or the to what when where why with".split(
        " ",
    ),
);

/** The words that say what a query, perhaps a question, is looking for. */
export function tellingTerms(query: string): string[] {
    return searchTerms(query).filter((term) => !FILLERS.has(term));
}

/** Whether a title has the whole query, so that its page is the answer. */
export function titleAnswers(title: string, query: string): boolean {
    return query.trim() !== "" && termPattern([query.trim()]).test(title);
}

/**
 * The place in a text, from `start` on, that answers a query best: the whole
 * query, else the first of its telling words, that of the language last, being
 * nearly everywhere.
 */
export function findQuery(
    text: string,
    query: string,
    start = 0,
): RegExpExecArray | null {
    if (searchTerms(query).length === 0) {
        return null;
    }
    const terms = tellingTerms(query);
    for (const part of [
        query.trim(),
        ...terms.filter((term) => term !== "c"),
        ...terms.filter((term) => term === "c"),
    ]) {
        const pattern = termPattern([part]);
        pattern.lastIndex = start;
        const match = pattern.exec(text);
        if (match) {
            return match;
        }
    }
    return null;
}

/** Finds the terms in a text. */
export function termPattern(terms: string[]): RegExp {
    // The longest first, so that "cabin.toml" is not marked as "cabin".
    const pattern = terms
        .toSorted((a, b) => b.length - a.length)
        .map((term) =>
            term
                .replace(/[\\^$.*+?()[\]{}|]/g, "\\$&")
                // The pages have typographic quotes, their index has not.
                .replace(/['‘’]/g, "['‘’]")
                .replace(/["“”]/g, '["“”]')
                .replace(/\s+/g, "\\s+")
                // The language, not the end of "static" or the start of "C++".
                .replace(/(^|\\s\+)c(?=\\s|$)/gi, "$1\\bc\\b(?!\\+)"),
        )
        .join("|");
    return new RegExp(`(${pattern})`, "gi");
}

/** `text` in pieces: those at odd positions are the terms it contains. */
export function splitAtTerms(text: string, terms: string[]): string[] {
    return terms.length === 0 ? [text] : text.split(termPattern(terms));
}

// Short enough for the match to be in the first lines on a phone.
const LEAD = 32;
const LENGTH = 200;

/**
 * The part of a long text around the query, with up to `lead` characters before
 * it.  Nothing if the text does not have the query from `start` on.
 */
export function excerptAround(
    text: string,
    query: string,
    start = 0,
    lead = LEAD,
): string | null {
    const at = findQuery(text, query, start)?.index;
    if (at === undefined) {
        return null;
    }
    // From the start of a word, or from the match inside a very long one.
    const from =
        at - lead <= start
            ? start
            : at - lead + text.slice(at - lead, at).search(/(?<= )|$/);
    const before = from > start ? "… " : "";
    const end = from + LENGTH;
    if (end >= text.length) {
        return before + text.slice(from);
    }
    const space = text.lastIndexOf(" ", end);
    return `${before}${text.slice(from, space > at ? space : end)}…`;
}
