// The copy buttons that a page ships, hidden until this script finds them
// usable: each names the element whose text it copies.
import { enableCopyButton } from "../lib/copy";

for (const button of document.querySelectorAll<HTMLButtonElement>(
    "button[data-copy-from]",
)) {
    const source = document.getElementById(button.dataset.copyFrom ?? "");
    if (source) {
        enableCopyButton(
            button,
            source,
            source.textContent.trim(),
            button.dataset.copyName ?? "Text",
        );
    }
}
