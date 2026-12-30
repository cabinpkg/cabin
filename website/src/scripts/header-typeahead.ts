import Combobox from "@github/combobox-nav";
import { DOCS_HIGHLIGHT_PARAM } from "../lib/constants";
import { debounce } from "../lib/debounce";
import { fetchDocsIndex } from "../lib/docsIndex";
import { createDocsSearch } from "../lib/docsSearch";
import { fetchPackageIndex } from "../lib/packageIndex";
import { createPackageSearch } from "../lib/packageSearch";

const SUGGESTION_LIMIT = 8;
const INPUT_DEBOUNCE_MS = 150;
const BLUR_HIDE_DELAY_MS = 150;

// A single header suggestion, decoupled from the package- vs docs-specific
// item shapes so the dropdown UI stays one implementation.
interface Suggestion {
    href: string;
    title: string;
    meta: string;
}

type SuggestFn = (query: string, limit: number) => Suggestion[];

initHeaderTypeahead();

function initHeaderTypeahead() {
    const inputEl = document.getElementById("site-search");
    const listEl = document.getElementById("site-search-suggestions");

    if (
        !(inputEl instanceof HTMLInputElement) ||
        !(listEl instanceof HTMLUListElement)
    ) {
        return;
    }

    const form = inputEl.closest("form");
    if (!(form instanceof HTMLFormElement)) {
        return;
    }

    // A results page (/search, /docs/search) drives this input through its own
    // script; the header typeahead defers to it.
    if (form.dataset.typeahead === "off") {
        return;
    }

    const input: HTMLInputElement = inputEl;
    const list: HTMLUListElement = listEl;
    const loadSuggest =
        form.dataset.searchMode === "docs"
            ? loadDocsSuggest
            : loadPackageSuggest;

    const combobox = new Combobox(input, list, {
        tabInsertsSuggestions: false,
        firstOptionSelectionMode: "none",
    });
    let cache: Promise<SuggestFn> | null = null;
    let started = false;
    let dismissed = false;
    let shownQuery = "";

    function suggest(): Promise<SuggestFn> {
        if (cache === null) {
            cache = loadSuggest().catch((error: Error) => {
                cache = null;
                throw error;
            });
        }
        return cache;
    }

    function show() {
        if (list.hidden) {
            list.hidden = false;
            input.setAttribute("aria-expanded", "true");
        }
        if (!started) {
            combobox.start();
            started = true;
        }
    }

    function hide() {
        if (started) {
            combobox.clearSelection();
            combobox.stop();
            started = false;
        }
        if (!list.hidden) {
            list.hidden = true;
            input.setAttribute("aria-expanded", "false");
        }
        input.removeAttribute("aria-activedescendant");
    }

    function createOption(
        suggestion: Suggestion,
        index: number,
    ): HTMLLIElement {
        const item = document.createElement("li");
        item.id = `site-search-suggestion-${index}`;
        item.setAttribute("role", "option");
        item.dataset.href = suggestion.href;
        item.className =
            "group aria-selected:bg-accent/15 hover:bg-surface-raised forced-colors:aria-selected:outline-2 -outline-offset-2";

        const link = document.createElement("a");
        link.href = suggestion.href;
        link.tabIndex = -1;
        // The link covers the whole option, its selection bar included.
        link.className =
            "block border-l-3 border-transparent px-3.5 py-2 text-ui text-ink transition-colors group-aria-selected:border-accent";

        const name = document.createElement("span");
        name.className = "block wrap-anywhere font-semibold";
        name.textContent = suggestion.title;
        link.appendChild(name);

        if (suggestion.meta) {
            const metaLine = document.createElement("span");
            metaLine.className = "block truncate text-ui text-ink-muted";
            metaLine.textContent = suggestion.meta;
            link.appendChild(metaLine);
        }

        item.appendChild(link);
        return item;
    }

    async function update() {
        const query = input.value.trim();

        if (query === "") {
            list.replaceChildren();
            hide();
            return;
        }

        let suggestFn: SuggestFn;
        try {
            suggestFn = await suggest();
        } catch {
            hide();
            return;
        }

        if (
            dismissed ||
            input.value.trim() !== query ||
            document.activeElement !== input ||
            // Rebuilding the same list would drop the selected option.
            (!list.hidden && shownQuery === query)
        ) {
            return;
        }

        const suggestions = suggestFn(query, SUGGESTION_LIMIT);

        if (suggestions.length === 0) {
            list.replaceChildren();
            hide();
            return;
        }

        combobox.clearSelection();
        list.replaceChildren(
            ...suggestions.map((suggestion, index) =>
                createOption(suggestion, index),
            ),
        );
        shownQuery = query;
        show();
    }

    const schedule = debounce(update, INPUT_DEBOUNCE_MS);
    input.addEventListener("input", () => {
        dismissed = false;
        schedule();
    });
    input.addEventListener("focus", () => {
        dismissed = false;
        void update();
    });
    if (document.activeElement === input) void update();

    input.addEventListener("blur", () => {
        window.setTimeout(() => {
            if (document.activeElement !== input) {
                hide();
            }
        }, BLUR_HIDE_DELAY_MS);
    });

    input.addEventListener("keydown", (event) => {
        if (event.key === "Escape") {
            if (!list.hidden) event.preventDefault();
            dismissed = true;
            hide();
        }
    });

    list.addEventListener("combobox-commit", (event) => {
        const target = event.target;
        if (!(target instanceof HTMLElement)) {
            return;
        }
        const href = target.dataset.href;
        if (!href) {
            return;
        }
        const originalEvent =
            event instanceof CustomEvent
                ? (event.detail as { event?: Event } | undefined)?.event
                : undefined;
        hide();
        if (isAnchorMouseCommit(originalEvent)) {
            // Let the nested <a> handle mouse navigation natively so that
            // modifier-clicks and middle-clicks behave as the user expects.
            return;
        }
        window.location.assign(href);
    });
}

async function loadPackageSuggest(): Promise<SuggestFn> {
    const search = createPackageSearch(await fetchPackageIndex());
    return (query, limit) =>
        search.suggestions(query, limit).map((pack) => ({
            href: pack.href,
            title: pack.name,
            meta: [`v${pack.version}`, pack.description]
                .filter(Boolean)
                .join(" · "),
        }));
}

async function loadDocsSuggest(): Promise<SuggestFn> {
    const search = createDocsSearch(await fetchDocsIndex());
    return (query, limit) => {
        // Carry the query so the docs page scrolls to and highlights the match
        // on arrival (consumed by src/scripts/docs.ts).
        const suffix = `?${DOCS_HIGHLIGHT_PARAM}=${encodeURIComponent(query)}`;
        return search
            .search(query)
            .slice(0, limit)
            .map((doc) => ({
                href: `${doc.href}${suffix}`,
                title: doc.title,
                meta: doc.preview,
            }));
    };
}

function isAnchorMouseCommit(event: Event | undefined): boolean {
    return (
        event instanceof MouseEvent &&
        event.target instanceof Element &&
        event.target.closest("a") instanceof HTMLAnchorElement
    );
}
