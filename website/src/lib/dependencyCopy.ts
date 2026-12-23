export function enableDependencyCopy(
    button: EventTarget & Pick<HTMLElement, "hidden">,
    line: string,
    status: Pick<Element, "textContent">,
    clipboard: Pick<Clipboard, "writeText"> | undefined,
) {
    if (!clipboard) return;

    button.hidden = false;
    button.addEventListener("click", async () => {
        status.textContent = "";
        try {
            await clipboard.writeText(line);
            status.textContent = "Dependency copied.";
        } catch {
            status.textContent =
                "Copy failed. Select and copy the line manually.";
        }
    });
}
