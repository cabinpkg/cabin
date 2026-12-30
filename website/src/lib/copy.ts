// How every copy control of the site answers.  The control itself shows the
// result (global.css), and the page's one [data-copy-status] region tells it to
// screen readers, both only once the clipboard has answered.
const COPIED_MS = 2000;
const FAILED_MS = 10_000;

// One result shows at a time: only the last text is the selected one.
let last: HTMLElement | undefined;
let timer: number | undefined;
let attempts = 0;

function show(control: HTMLElement, copied?: boolean, otherwise = ""): void {
    control.toggleAttribute("data-copied", copied === true);
    if (copied === false) control.dataset.copyFailed = otherwise;
    else delete control.dataset.copyFailed;
    if (control instanceof HTMLButtonElement) {
        control.textContent =
            copied === undefined ? "Copy" : copied ? "Copied" : "Failed";
    }
}

// The message of a failed copy must not cover what the reader goes on to.
document.addEventListener("focusin", ({ target }) => {
    if (last?.dataset.copyFailed && target !== last) show(last);
});

/**
 * `otherwise` says how else to get the text when the copy fails; `source` is
 * then selected.
 */
export async function copy(
    control: HTMLElement,
    text: string,
    name: string,
    otherwise: string,
    source?: Element,
): Promise<void> {
    const status = document.querySelector("[data-copy-status]");
    const reset = () => {
        window.clearTimeout(timer);
        if (last) show(last);
        if (status) status.textContent = "";
    };
    reset();
    attempts += 1;
    const attempt = attempts;
    let copied = true;
    try {
        await navigator.clipboard.writeText(text);
    } catch {
        copied = false;
    }
    // The reader has copied again since.
    if (attempt !== attempts) return;
    last = control;
    show(control, copied, otherwise);
    if (!copied && source) window.getSelection()?.selectAllChildren(source);
    if (status) {
        status.textContent = copied
            ? `${name} copied.`
            : `Copy failed. ${otherwise}`;
    }
    timer = window.setTimeout(reset, copied ? COPIED_MS : FAILED_MS);
}

/** Shows `button` where the page may write to the clipboard, and wires it. */
export function enableCopyButton(
    button: HTMLButtonElement,
    source: Element,
    text: string,
    name: string,
): void {
    if (!navigator.clipboard) return;
    button.hidden = false;
    button.addEventListener("click", () => {
        void copy(
            button,
            text,
            name,
            "The text is selected, so that you can copy it yourself.",
            source,
        );
    });
}
