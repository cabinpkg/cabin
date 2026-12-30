/*! See /third-party-notices.txt for third-party notices. */
// Shows the theme that the reader chose, and drives the control in the header.
// BaseLayout loads this file as a blocking script, because a module would run
// after the first paint, in the wrong theme.  With no choice stored the page
// follows the system on its own (`color-scheme` in global.css).

const KEY = "theme";
let theme = "system";

function read() {
    try {
        const stored = localStorage.getItem(KEY);
        theme = stored === "light" || stored === "dark" ? stored : "system";
    } catch {
        // Storage is blocked: a choice lasts as long as the page.
    }
}

function show() {
    document.documentElement.dataset.theme = theme;
    for (const input of document.querySelectorAll("input[name=theme]")) {
        input.checked = input.value === theme;
    }
    // The browser's own bars: one color per scheme, picked by its media query.
    for (const meta of document.querySelectorAll("meta[data-scheme]")) {
        const { scheme } = meta.dataset;
        meta.media =
            theme === "system"
                ? `(prefers-color-scheme: ${scheme})`
                : scheme === theme
                  ? "all"
                  : "not all";
    }
}

function refresh() {
    read();
    show();
}

refresh();
document.addEventListener("DOMContentLoaded", show);
// The reader may open the control while other scripts still load.
document.addEventListener("toggle", show, true);
// Another tab changed the choice, or Back brought an older page.
addEventListener("storage", refresh);
addEventListener("pageshow", ({ persisted }) => {
    if (persisted) refresh();
});
document.addEventListener("change", ({ target }) => {
    if (target.name !== "theme") return;
    theme = target.value;
    try {
        localStorage.setItem(KEY, theme);
    } catch {}
    show();
});
