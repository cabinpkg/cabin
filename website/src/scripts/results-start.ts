/**
 * Go to the start of the results that were just rendered, if they are for
 * another search, all fit on the first screen, or end above the window, as a
 * hidden empty list does.  Otherwise stay, for Back.
 */
export function showResultsFromStart(
    results: HTMLElement | null,
    isNew: boolean,
): void {
    const end = results?.getBoundingClientRect().bottom ?? 0;
    const { innerHeight, scrollY } = window;
    if (scrollY > 0 && (isNew || end <= Math.max(0, innerHeight - scrollY))) {
        window.scrollTo({ top: 0, behavior: "instant" });
        // With large text, the search field can be below the first screen.
        document.activeElement?.scrollIntoView({
            block: "nearest",
            behavior: "instant",
        });
    }
}
