/** Lead to the other search for what stands in the search field right now. */
export function linkOtherSearch(input: HTMLInputElement): void {
    const link = document.querySelector<HTMLAnchorElement>(
        "a[data-other-search]",
    );
    if (!link) {
        return;
    }
    const update = () => {
        const query = input.value.trim();
        const url = new URL(link.href);
        url.search = query && new URLSearchParams({ q: query }).toString();
        link.href = url.href;
    };
    input.addEventListener("input", update);
    // Going back restores the field without an input event.
    window.addEventListener("pageshow", update);
    update();
}
