// Drives the source viewer (SourceViewer.astro) on both of its pages.
// A version's public page names its archive on the registry's static
// host, read anonymously; /dashboard/source settles the shared auth
// probe, then reads through the session source route
// (api/src/source.rs). Either server only hands out bytes; everything
// zip happens here - the end-of-central-directory tail is range-read
// first, then the central directory, then one file's compressed span
// at a time, decompressed with DecompressionStream. Content renders as
// text only, always via textContent - never markup - with binary and
// oversized files replaced by a notice.
import { PACKAGE_NAME_PATTERN } from "../lib/account.ts";
import { bootAccountShell, setText } from "../lib/accountShell";
import { formatBytes } from "../lib/format";
import {
    type ArchiveEntry,
    type ArchiveLayout,
    buildTree,
    decodeText,
    inflatePrefix,
    isRequestedSpan,
    MAX_DISPLAY_BYTES,
    MAX_REQUEST_BYTES,
    matchesEntry,
    parseCentralDirectory,
    parseContentRange,
    parseEocd,
    readExactly,
    showHidden,
    TAIL_BYTES,
    type TreeDirectory,
} from "../lib/sourceArchive.ts";

// PACKAGE_NAME_PATTERN and this version pattern admit only URL-path-safe
// characters, so the session route is interpolated unencoded
// (percent-escapes would fail the server's charset checks). Registry
// versions are plain upstream versions: pre-releases are legal, and
// build metadata is refused because the packaging axis is the revision
// id (api/src/routes.rs is_valid_version).
const VERSION_PATTERN = /^[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]*)?$/;

// Where the archive is read from, set by the page's boot below. The
// static host gets no credentials at all; the session route needs the
// site's own cookie.
let source: { url: string; credentials: "omit" | "same-origin" };

interface Slice {
    bytes: Uint8Array<ArrayBuffer>;
    /** The whole archive's size, from the Content-Range total. */
    size: number;
}

type SliceResult = { ok: true; slice: Slice } | { ok: false; status: number };

// The archive's size, learned from the first read; every later response
// must report the same one.
let archiveSize: number | null = null;

// One ranged read: `length` bytes at `first`, or the archive's last
// `length` bytes when `first` is null. Anything but a 206 for exactly
// that span - or a body that disagrees with its own Content-Range -
// reports a failure; status 0 stands for "unreachable or incoherent".
async function fetchRange(
    first: number | null,
    length: number,
): Promise<SliceResult> {
    let response: Response;
    try {
        response = await fetch(source.url, {
            credentials: source.credentials,
            headers: {
                Range:
                    first === null
                        ? `bytes=-${length}`
                        : `bytes=${first}-${first + length - 1}`,
            },
        });
    } catch {
        return { ok: false, status: 0 };
    }
    const span =
        response.status === 206
            ? parseContentRange(response.headers.get("Content-Range"))
            : null;
    if (!span || !isRequestedSpan(span, first, length, archiveSize)) {
        // Not the bytes that were asked for - a 200 would be the whole
        // archive - so the body is dropped unread.
        void response.body?.cancel();
        return {
            ok: false,
            status: response.status === 206 ? 0 : response.status,
        };
    }
    // The connection can still fail while the body streams in; that is
    // the same "unreachable" outcome as a failed fetch.
    let bytes: Uint8Array<ArrayBuffer> | null;
    try {
        bytes =
            response.body &&
            (await readExactly(response.body, span.last - span.first + 1));
    } catch {
        return { ok: false, status: 0 };
    }
    if (!bytes) {
        return { ok: false, status: 0 };
    }
    archiveSize = span.size;
    return { ok: true, slice: { bytes, size: span.size } };
}

// A span larger than one request's cap arrives in chunks. A deflated
// span can exceed the cap even when its output is under the display
// cap: compression level is producer-only, so a valid stream can be
// arbitrarily inefficient.
async function fetchSpan(start: number, length: number): Promise<SliceResult> {
    const bytes = new Uint8Array(length);
    let size = 0;
    for (let at = 0; at < length; at += MAX_REQUEST_BYTES) {
        const result = await fetchRange(
            start + at,
            Math.min(MAX_REQUEST_BYTES, length - at),
        );
        if (!result.ok) {
            return result;
        }
        bytes.set(result.slice.bytes, at);
        size = result.slice.size;
    }
    return { ok: true, slice: { bytes, size } };
}

interface FileView {
    notice: string | null;
    content: string | null;
    failed?: boolean;
}

function renderFileView(root: HTMLElement, view: FileView): void {
    const notice = root.querySelector("[data-source-notice]");
    if (notice instanceof HTMLElement) {
        notice.hidden = view.notice === null;
        notice.textContent = view.notice ?? "";
        notice.toggleAttribute("data-failed", view.failed === true);
    }
    const pre = root.querySelector("[data-source-pre]");
    if (pre instanceof HTMLElement) {
        pre.hidden = view.content === null;
    }
    const content = root.querySelector("[data-source-content]");
    if (content instanceof HTMLElement) {
        content.textContent = view.content ?? "";
    }
    // The offset of a long line would hide the short ones of the next file.
    pre?.scrollTo(0, 0);
}

// Serializes file loads: a click while an earlier file still streams
// must not let the slower response overwrite the newer selection.
let viewToken = 0;

async function viewFile(root: HTMLElement, entry: ArchiveEntry): Promise<void> {
    viewToken += 1;
    const token = viewToken;
    setText(root, "[data-source-file]", showHidden(entry.name));
    setText(root, "[data-source-file-size]", formatBytes(entry.usize));
    renderFileView(root, { notice: "Loading…", content: null });

    const finish = (view: FileView) => {
        if (token === viewToken) {
            renderFileView(root, view);
        }
    };
    const fail = (notice: string) =>
        finish({ notice, content: null, failed: true });
    if (
        (entry.method !== 0 && entry.method !== 8) ||
        (entry.method === 0 && entry.csize !== entry.usize)
    ) {
        fail("This entry is outside the archive profile.");
        return;
    }
    // Stored entries are their own content, so only the displayed
    // prefix is fetched; deflate must decompress from the start, so its
    // whole compressed span is fetched (bounded by the archive-size
    // cap) and decompression stops at the display cap.
    let bytes: Uint8Array;
    if (entry.method === 0) {
        const wanted = Math.min(entry.csize, MAX_DISPLAY_BYTES + 1);
        const result = await fetchSpan(entry.dataStart, wanted);
        if (!result.ok) {
            fail(fileLoadNotice(result.status));
            return;
        }
        bytes = result.slice.bytes;
    } else {
        const result = await fetchSpan(entry.dataStart, entry.csize);
        if (!result.ok) {
            fail(fileLoadNotice(result.status));
            return;
        }
        try {
            bytes = await inflatePrefix(result.slice.bytes, MAX_DISPLAY_BYTES);
        } catch {
            fail("This entry's compressed data does not decompress.");
            return;
        }
    }

    if (!matchesEntry(entry, bytes)) {
        fail("This entry's data disagrees with its declared size or checksum.");
        return;
    }
    if (bytes.length === 0) {
        finish({ notice: "This file is empty.", content: null });
        return;
    }
    const truncated = bytes.length > MAX_DISPLAY_BYTES;
    const text = decodeText(bytes.subarray(0, MAX_DISPLAY_BYTES), truncated);
    if (text === null) {
        finish({
            notice: `This is a binary file (${formatBytes(entry.usize)}); the viewer shows text only.`,
            content: null,
        });
        return;
    }
    const shown = showHidden(text);
    const notices: string[] = [];
    if (truncated) {
        notices.push(
            `Truncated: showing the first ${formatBytes(MAX_DISPLAY_BYTES)} of ${formatBytes(entry.usize)}.`,
        );
    }
    if (shown !== text) {
        notices.push(
            "Invisible or direction-changing characters are written as <U+XXXX>.",
        );
    }
    finish({
        notice: notices.length > 0 ? notices.join(" ") : null,
        content: shown,
    });
}

function fileLoadNotice(status: number): string {
    if (status === 401) {
        return "Your session expired; sign in again to keep browsing.";
    }
    return "This file could not be read from the registry.";
}

function renderDirectory(
    directory: TreeDirectory,
    templates: { directory: HTMLTemplateElement; file: HTMLTemplateElement },
    onSelect: (entry: ArchiveEntry, button: HTMLButtonElement) => void,
    fileButtons: Map<
        string,
        { entry: ArchiveEntry; button: HTMLButtonElement }
    >,
): DocumentFragment {
    const fragment = document.createDocumentFragment();
    for (const [name, child] of directory.directories) {
        const item = templates.directory.content.cloneNode(
            true,
        ) as DocumentFragment;
        const summary = item.querySelector('[data-slot="name"]');
        if (summary instanceof HTMLElement) {
            summary.textContent = `${showHidden(name)}/`;
        }
        const children = item.querySelector('[data-slot="children"]');
        if (children instanceof HTMLElement) {
            children.append(
                renderDirectory(child, templates, onSelect, fileButtons),
            );
        }
        fragment.append(item);
    }
    for (const entry of directory.files) {
        const item = templates.file.content.cloneNode(true) as DocumentFragment;
        const button = item.querySelector('[data-slot="file"]');
        if (button instanceof HTMLButtonElement) {
            button.textContent = showHidden(
                entry.name.split("/").at(-1) ?? entry.name,
            );
            button.addEventListener("click", () => onSelect(entry, button));
            fileButtons.set(entry.name, { entry, button });
        }
        fragment.append(item);
    }
    return fragment;
}

// The central directory usually rides in the tail read; otherwise it is
// fetched by its exact span. A failed request carries the same HTTP
// status as a failure of the initial tail read.
async function centralDirectory(
    tail: Slice,
    layout: ArchiveLayout,
): Promise<Uint8Array | number> {
    const tailStart = tail.size - tail.bytes.length;
    if (layout.cdOffset >= tailStart) {
        const from = layout.cdOffset - tailStart;
        return tail.bytes.subarray(from, from + layout.cdSize);
    }
    const result = await fetchSpan(layout.cdOffset, layout.cdSize);
    return result.ok ? result.slice.bytes : result.status;
}

// What stopped an archive from opening: an HTTP status (0 for
// unreachable or incoherent), or a directory that does not parse.
type OpenFailure = number | "malformed";

// Reads the archive's directory, renders its tree into `root`, and
// opens the manifest. Resolves to what stopped it, or null.
async function openArchive(root: HTMLElement): Promise<OpenFailure | null> {
    const tail = await fetchRange(null, TAIL_BYTES);
    if (!tail.ok) {
        return tail.status;
    }
    const tree = root.querySelector("[data-source-tree]");
    const directoryTemplate = document.getElementById("source-dir-template");
    const fileTemplate = document.getElementById("source-file-template");
    if (
        !(tree instanceof HTMLElement) ||
        !(directoryTemplate instanceof HTMLTemplateElement) ||
        !(fileTemplate instanceof HTMLTemplateElement)
    ) {
        return 0;
    }

    let entries: ArchiveEntry[];
    try {
        const layout = parseEocd(tail.slice.bytes, tail.slice.size);
        const cd = await centralDirectory(tail.slice, layout);
        if (typeof cd === "number") {
            return cd;
        }
        entries = parseCentralDirectory(cd, layout);
    } catch {
        return "malformed";
    }

    let selected: HTMLButtonElement | null = null;
    const select = (entry: ArchiveEntry, button: HTMLButtonElement) => {
        const file = root.querySelector("[data-source-file]");
        if (selected && file) {
            // Low in the window, there is no room to read the file.
            const low =
                file.getBoundingClientRect().top > window.innerHeight / 2;
            file.scrollIntoView({
                behavior: "instant",
                block: low ? "start" : "nearest",
            });
            if (button.matches(":focus-visible")) {
                button.scrollIntoView({
                    behavior: "instant",
                    block: "nearest",
                });
            }
        }
        selected?.removeAttribute("aria-current");
        button.setAttribute("aria-current", "true");
        selected = button;
        void viewFile(root, entry);
    };
    const fileButtons = new Map<
        string,
        { entry: ArchiveEntry; button: HTMLButtonElement }
    >();
    tree.replaceChildren(
        renderDirectory(
            buildTree(entries),
            { directory: directoryTemplate, file: fileTemplate },
            select,
            fileButtons,
        ),
    );
    // The profile guarantees a root manifest; opening it beats an
    // empty pane.
    const manifest = fileButtons.get("cabin.toml");
    if (manifest) {
        select(manifest.entry, manifest.button);
    }
    return null;
}

function openFailureMessage(failure: OpenFailure): string {
    return failure === "malformed"
        ? "the archive does not parse as a package archive"
        : "the archive could not be read from the registry";
}

const publicViewer = document.querySelector("[data-source-archive]");
if (publicViewer instanceof HTMLElement) {
    // A version's public page: the viewer stays hidden until the
    // archive's directory has been read.
    source = {
        url: publicViewer.dataset.sourceArchive ?? "",
        credentials: "omit",
    };
    const retry = document.querySelector("[data-source-retry]");
    setText(document.body, "[data-source-status]", "Loading…");
    void openArchive(publicViewer).then((failure) => {
        publicViewer.hidden = failure !== null;
        if (retry instanceof HTMLElement) retry.hidden = failure === null;
        setText(document.body, "[data-source-status]", "");
        if (failure !== null) {
            setText(
                document.body,
                "[data-source-failure]",
                `The files cannot be shown: ${openFailureMessage(failure)}.`,
            );
        }
    });
} else {
    bootAccountShell(async (shell) => {
        const params = new URLSearchParams(window.location.search);
        const packageName = params.get("name") ?? "";
        const version = params.get("version") ?? "";
        if (
            !PACKAGE_NAME_PATTERN.test(packageName) ||
            !VERSION_PATTERN.test(version)
        ) {
            shell.show(
                "error",
                "the source viewer needs a published package and version, " +
                    "reached from a package's version list on the dashboard",
                false,
            );
            return;
        }
        source = {
            url: `/api/v1/user/source/${packageName}/${version}`,
            credentials: "same-origin",
        };
        setText(shell.root, "h1", packageName);
        setText(shell.root, "[data-source-version]", version);

        const failure = await openArchive(shell.root);
        if (failure === null) {
            shell.show("content");
        } else if (failure === 401) {
            shell.show("signed-out");
        } else if (failure === 404) {
            shell.show(
                "error",
                "this version is not browsable: only verified versions are",
            );
        } else {
            shell.show("error", openFailureMessage(failure));
        }
    });
}
