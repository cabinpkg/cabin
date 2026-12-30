import { splitAtTerms } from "../lib/matches";

/** Fill an element with a text, its search terms in `<mark>`. */
export function markTerms(element: Element, text: string, terms: string[]) {
    element.replaceChildren(
        ...splitAtTerms(text, terms).map((part, index) => {
            if (index % 2 === 0) return part;
            const mark = document.createElement("mark");
            mark.textContent = part;
            return mark;
        }),
    );
}
