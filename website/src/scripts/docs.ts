// Progressive enhancement for docs pages, bundled so it satisfies the CSP
// `script-src 'self'`.

import { DOCS_HIGHLIGHT_PARAM } from "../lib/constants";
import { copy, enableCopyButton } from "../lib/copy";
import {
    findQuery,
    searchTerms,
    termPattern,
    titleAnswers,
} from "../lib/matches";

setupHeadingAnchors();
setupTocScrollSpy();
revealCurrent();
window.addEventListener("resize", () => {
    revealCurrent();
    setupScrollableTables();
});
setupScrollableTables();
setupCodeCopyButtons();
setupSearchHighlight();

function setupHeadingAnchors(): void {
    const anchors =
        document.querySelectorAll<HTMLAnchorElement>("a.heading-anchor");
    for (const anchor of anchors) {
        // The build labels anchors as plain section links (they also render
        // on pages without this script); claim the copy affordance only
        // where the handler below actually provides it.
        if (navigator.clipboard) {
            anchor.setAttribute("aria-label", "Copy link to this section");
        }
        anchor.addEventListener("click", (event) => {
            const href = anchor.getAttribute("href");
            if (!href || !navigator.clipboard) {
                return; // Fall back to normal in-page navigation.
            }
            event.preventDefault();
            const url = new URL(href, window.location.href).href;
            window.history.replaceState(null, "", href);
            void copy(
                anchor,
                url,
                "Link",
                "The address bar has the link to this section.",
            );
        });
    }
}

// The side navigations scroll by themselves, so bring the entry that says where
// the reader is into their view.  `scrollIntoView` would move the page as well.
function reveal(link: Element): void {
    const rail = link.closest("[data-rail]");
    // Never scroll the entry away that holds the keyboard focus.
    if (!rail || rail.querySelector(":focus-visible")) {
        return;
    }
    const { top, bottom } = link.getBoundingClientRect();
    const view = rail.getBoundingClientRect();
    if (top < view.top || bottom > view.bottom) {
        rail.scrollTop += top - view.top - view.height / 3;
    }
}

function revealCurrent(): void {
    for (const link of document.querySelectorAll(
        "[data-rail] [aria-current]",
    )) {
        reveal(link);
    }
}

function setupTocScrollSpy(): void {
    // The list beside the article and the one above it, by section.
    const tocLinks = new Map<string, HTMLAnchorElement[]>();
    for (const link of document.querySelectorAll<HTMLAnchorElement>(
        "[data-toc-link]",
    )) {
        const id = link.dataset.tocLink;
        if (id) {
            tocLinks.set(id, [...(tocLinks.get(id) ?? []), link]);
        }
    }
    if (tocLinks.size === 0) {
        return;
    }

    const headings: HTMLElement[] = [];
    for (const id of tocLinks.keys()) {
        const heading = document.getElementById(id);
        if (heading) {
            headings.push(heading);
        }
    }
    if (headings.length === 0) {
        return;
    }

    const setActive = (id: string): void => {
        for (const [linkId, links] of tocLinks) {
            for (const link of links) {
                if (linkId !== id) {
                    link.removeAttribute("aria-current");
                } else if (!link.hasAttribute("aria-current")) {
                    link.setAttribute("aria-current", "location");
                    // The list must not move under the pointer.
                    if (!link.matches("[data-rail]:hover *")) {
                        reveal(link);
                    }
                }
            }
        }
    };

    const header = document.querySelector(".site-header");
    let ticking = false;
    const update = (): void => {
        ticking = false;
        // The active section is the last heading that has come as far up as a
        // link to it brings it, 1.5rem below the header.
        const covered = Math.max(
            0,
            header?.getBoundingClientRect().bottom ?? 0,
        );
        const { fontSize } = getComputedStyle(document.documentElement);
        const line = covered + 2 * parseFloat(fontSize);
        let activeId = "";
        for (const heading of headings) {
            if (heading.getBoundingClientRect().top <= line) {
                activeId = heading.id;
            } else {
                break;
            }
        }
        // The last sections of a page may be too short to get there.  At its
        // end the one in the address counts while it shows, else the last.
        if (
            window.innerHeight + window.scrollY >=
            document.documentElement.scrollHeight - 1
        ) {
            const linked = headings.find(
                ({ id }) => tocLinks.get(id)?.[0].hash === window.location.hash,
            );
            const top = linked?.getBoundingClientRect().top ?? -1;
            activeId =
                linked && top >= covered && top < window.innerHeight
                    ? linked.id
                    : headings[headings.length - 1].id;
        }
        setActive(activeId);
    };
    const onScroll = (): void => {
        if (!ticking) {
            ticking = true;
            window.requestAnimationFrame(update);
        }
    };

    window.addEventListener("scroll", onScroll, { passive: true });
    window.addEventListener("resize", onScroll, { passive: true });
    // Either may name another section in the address without a scroll.
    window.addEventListener("hashchange", onScroll);
    document.addEventListener("click", onScroll);
    update();
}

// On small screens wide tables become horizontally scrollable (see the
// `.prose table` rule in global.css).  A scroll region with clipped content must
// be keyboard-focusable to be reachable (WCAG 2.1.1), so mark the ones that
// overflow.  They keep the table role, which another one would replace along
// with the row and column semantics.
function setupScrollableTables(): void {
    const tables = document.querySelectorAll<HTMLTableElement>(".prose table");
    for (const table of tables) {
        if (table.scrollWidth > table.clientWidth) {
            table.setAttribute("tabindex", "0");
        } else {
            table.removeAttribute("tabindex");
        }
    }
}

// When the reader arrives from a docs search result (`?highlight=<query>`),
// scroll the first matching term into view and highlight every occurrence.
// Search results are whole pages, so each query term is matched separately
// in every text node, including inside inline code and formatting.
function setupSearchHighlight(): void {
    const raw = new URLSearchParams(window.location.search).get(
        DOCS_HIGHLIGHT_PARAM,
    );
    if (!raw) {
        return;
    }
    const container = document.querySelector<HTMLElement>(".docs-prose");
    if (!container) {
        return;
    }
    const terms = searchTerms(raw);
    if (terms.length === 0) {
        return;
    }

    const { text, rangeOf } = readText(container);
    const ranges = Array.from(text.matchAll(termPattern(terms)), rangeOf);
    if (ranges.length === 0) {
        return;
    }
    // Lead to the passage that the results page has quoted, or stay at the top
    // of a page whose title is the answer.
    const heading = container.querySelector("h1");
    const start = heading ? readText(heading).text.length : 0;
    const passage = titleAnswers(container.dataset.title ?? "", raw)
        ? null
        : findQuery(text, raw, start);
    const target = passage ? rangeOf(passage) : ranges[0];
    applyHighlight(ranges, target);
    if (passage) {
        scrollRangeIntoView(target);
    }
}

// The article's text without injected UI like the copy buttons, and the Range
// of a match in it, which may begin in one element and end in another.
function readText(container: HTMLElement) {
    const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT, {
        acceptNode: (node) =>
            node.parentElement?.closest("button, script, style")
                ? NodeFilter.FILTER_REJECT
                : NodeFilter.FILTER_ACCEPT,
    });
    const nodes: Node[] = [];
    const starts: number[] = [];
    let text = "";
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        nodes.push(node);
        starts.push(text.length);
        text += node.nodeValue ?? "";
    }

    // Matches come in order, so go on from the node of the last one.
    let at = 0;
    const place = (offset: number): [Node, number] => {
        if (starts[at] > offset) {
            at = 0;
        }
        while (starts[at + 1] <= offset) {
            at++;
        }
        return [nodes[at], offset - starts[at]];
    };
    const rangeOf = (match: RegExpExecArray): Range => {
        const range = document.createRange();
        range.setStart(...place(match.index));
        const [node, last] = place(match.index + match[0].length - 1);
        range.setEnd(node, last + 1);
        return range;
    };
    return { text, rangeOf };
}

interface HighlightRegistry {
    set(name: string, highlight: object): void;
}
type HighlightConstructor = new (...ranges: Range[]) => object;

// Prefer the CSS Custom Highlight API (no DOM mutation, styled via
// `::highlight(docs-search)` in global.css); fall back to wrapping the target
// in a <mark> on browsers that lack it.
function applyHighlight(ranges: Range[], target: Range): void {
    const registry = (CSS as unknown as { highlights?: HighlightRegistry })
        .highlights;
    const HighlightCtor = (
        window as unknown as { Highlight?: HighlightConstructor }
    ).Highlight;
    if (registry && HighlightCtor) {
        registry.set("docs-search", new HighlightCtor(...ranges));
        return;
    }
    try {
        const mark = document.createElement("mark");
        mark.className = "search-highlight";
        target.surroundContents(mark);
    } catch {
        // The range spans element boundaries; skip the inline fallback.
    }
}

function scrollRangeIntoView(range: Range): void {
    // The match itself, since its element can be taller or wider than a phone,
    // and above all its first box: the match can go on in the next line.
    const { right } = range.getBoundingClientRect();
    const { top, bottom, left } = range.getClientRects()[0];
    window.scrollBy({
        behavior: "instant",
        top: (top + bottom - window.innerHeight) / 2,
    });
    // Code and tables scroll sideways in a frame of their own.
    const frame = range.startContainer.parentElement?.closest("pre, table");
    if (frame) {
        const edge = frame.getBoundingClientRect();
        // As far as needed, but not past the start of a long match.
        const hidden = Math.min(right + 16 - edge.right, left - edge.left);
        frame.scrollBy({ behavior: "instant", left: Math.max(0, hidden) });
    }
}

// Fill the bar above every code block: the language and a "Copy" button.  They
// live in a wrapper next to the <pre> (not inside it) so that they stay put
// while the code scrolls.
function setupCodeCopyButtons(): void {
    for (const pre of document.querySelectorAll<HTMLPreElement>(".prose pre")) {
        const code = pre.querySelector("code");
        if (!code) {
            continue;
        }
        const wrapper = document.createElement("div");
        wrapper.className = "code-block";
        const language = pre.dataset.language ?? "";
        wrapper.dataset.language = /^(plain)?text$/.test(language)
            ? ""
            : language;
        pre.replaceWith(wrapper);
        wrapper.append(pre);

        const button = document.createElement("button");
        button.type = "button";
        button.className = "copy-button";
        button.hidden = true;
        button.textContent = "Copy";
        button.setAttribute("aria-label", "Copy code");
        wrapper.append(button);

        const lines = code.querySelectorAll(".line");
        const text =
            lines.length > 0
                ? Array.from(lines, (line) => line.textContent).join("\n")
                : (code.textContent ?? "");
        enableCopyButton(button, code, text, "Code");
    }
}
