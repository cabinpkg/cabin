import { enableDependencyCopy } from "../lib/dependencyCopy";

const copy = document.querySelector<HTMLButtonElement>(
    "[data-copy-dependency]",
);
const line = document
    .querySelector("[data-dependency-line]")
    ?.textContent.trim();
const message = document.querySelector("[data-copy-status]");

if (copy && line && message) {
    enableDependencyCopy(copy, line, message, navigator.clipboard);
}
