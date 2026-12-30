/** Say that the index did not load, next to the button that tries again. */
export function showSearchFailure(message: string): void {
    const failure = document.getElementById("search-failure");
    const retry = document.getElementById("search-retry");
    if (!failure || !retry) {
        return;
    }
    failure.previousElementSibling?.replaceChildren();
    failure.textContent = message;
    retry.hidden = false;
}
