// Drives /dashboard: settles the shared auth probe, then loads usage and
// the package list from the session user API. A 401 from any call drops
// the whole page to the signed-out state (never stale account data).
import {
    type AccountPackage,
    asOutcome,
    browserFetch,
    getPackages,
    getUsage,
    packageDownloads,
    type SearchHit,
    searchPackages,
    type Usage,
} from "../lib/account.ts";
import { bootAccountShell, setText } from "../lib/accountShell";
import { ACCOUNT_URLS } from "../lib/constants";
import { debounce } from "../lib/debounce";
import { formatBytes, formatCount, formatPublished } from "../lib/format";
import { searchTerms } from "../lib/matches";
import { markTerms } from "./mark-terms";

const SEARCH_DEBOUNCE_MS = 200;
// The registry sends no more matches, and does not say that there are more.
const SEARCH_LIMIT = 20;

function setBar(
    root: HTMLElement,
    selector: string,
    used: number,
    max: number,
): void {
    const bar = root.querySelector(selector);
    if (!(bar instanceof HTMLElement) || max <= 0) {
        return;
    }
    const percent = Math.min(100, Math.round((used / max) * 100));
    bar.setAttribute("aria-valuenow", String(percent));
    const fill = bar.querySelector("[data-fill]");
    if (fill instanceof HTMLElement) {
        fill.style.width = `${percent}%`;
    }
}

function renderUsage(root: HTMLElement, usage: Usage): void {
    setText(root, "[data-usage-packages]", String(usage.package_count));
    setText(
        root,
        "[data-usage-packages-quota]",
        `of ${usage.quotas.max_packages_total} on the ${usage.quota_class} quota class`,
    );
    setBar(
        root,
        "[data-usage-packages-bar]",
        usage.package_count,
        usage.quotas.max_packages_total,
    );
    setText(root, "[data-usage-storage]", formatBytes(usage.stored_bytes));
    setText(
        root,
        "[data-usage-storage-quota]",
        `of ${formatBytes(usage.quotas.max_total_bytes_per_user)}`,
    );
    setBar(
        root,
        "[data-usage-storage-bar]",
        usage.stored_bytes,
        usage.quotas.max_total_bytes_per_user,
    );
    setText(root, "[data-usage-claims]", String(usage.scope_claims));
    setText(
        root,
        "[data-usage-claims-quota]",
        `of ${usage.quotas.max_scope_claims_total} lifetime claims`,
    );
    setBar(
        root,
        "[data-usage-claims-bar]",
        usage.scope_claims,
        usage.quotas.max_scope_claims_total,
    );
    setText(root, "[data-usage-uploads]", String(usage.uploads_today.count));
    setText(
        root,
        "[data-usage-uploads-quota]",
        `of ${usage.quotas.max_uploads_per_day}`,
    );
    setBar(
        root,
        "[data-usage-uploads-bar]",
        usage.uploads_today.count,
        usage.quotas.max_uploads_per_day,
    );
    setText(
        root,
        "[data-usage-upload-bytes]",
        formatBytes(usage.uploads_today.bytes),
    );
    setText(
        root,
        "[data-usage-upload-bytes-quota]",
        `of ${formatBytes(usage.quotas.max_upload_bytes_per_day)}`,
    );
    setBar(
        root,
        "[data-usage-upload-bytes-bar]",
        usage.uploads_today.bytes,
        usage.quotas.max_upload_bytes_per_day,
    );
    setText(root, "[data-usage-verified]", String(usage.versions.verified));
    setText(
        root,
        "[data-usage-pending]",
        `${usage.versions.pending} of ${usage.quotas.max_pending_uploads}`,
    );
    setText(root, "[data-usage-rejected]", String(usage.versions.rejected));
}

// The usage payload carries no download figure; the packages payload is
// complete (unpaginated), so the dashboard total is summed client-side.
// That payload lists the packages you created in scopes you still belong
// to - unlike the published_by-keyed usage figures, a version a scope-mate
// published into your package counts here, not there.
function renderDownloadTotal(
    root: HTMLElement,
    packages: AccountPackage[],
): void {
    const total = packages.reduce((sum, pkg) => sum + packageDownloads(pkg), 0);
    setText(root, "[data-usage-downloads]", formatCount(total));
}

function renderPackages(root: HTMLElement, packages: AccountPackage[]): void {
    const list = root.querySelector("[data-packages-list]");
    const empty = root.querySelector("[data-packages-empty]");
    const packageTemplate = document.getElementById("package-template");
    const versionTemplate = document.getElementById("version-template");
    if (
        !(list instanceof HTMLElement) ||
        !(packageTemplate instanceof HTMLTemplateElement) ||
        !(versionTemplate instanceof HTMLTemplateElement)
    ) {
        return;
    }
    if (empty instanceof HTMLElement) {
        empty.hidden = packages.length > 0;
    }
    list.replaceChildren();
    for (const pkg of packages) {
        const item = packageTemplate.content.cloneNode(
            true,
        ) as DocumentFragment;
        const name = item.querySelector('[data-slot="name"]');
        if (name instanceof HTMLAnchorElement) {
            name.textContent = pkg.name;
            // The package page shows served versions, so without one there is
            // no page to link to.
            if (pkg.versions.some((version) => version.current)) {
                name.href = `${ACCOUNT_URLS.package}?name=${encodeURIComponent(pkg.name)}`;
                name.className =
                    "text-link underline underline-offset-4 hover:text-ink";
            }
        }
        const total = item.querySelector('[data-slot="package-downloads"]');
        if (total instanceof HTMLElement) {
            total.textContent = `${formatCount(packageDownloads(pkg))} downloads`;
        }
        const versions = item.querySelector('[data-slot="versions"]');
        if (versions instanceof HTMLElement) {
            for (const version of pkg.versions) {
                const row = versionTemplate.content.cloneNode(
                    true,
                ) as DocumentFragment;
                const number = row.querySelector('[data-slot="version"]');
                if (number instanceof HTMLElement) {
                    number.textContent = version.version;
                }
                const revision = row.querySelector('[data-slot="revision"]');
                if (revision instanceof HTMLElement) {
                    revision.textContent = version.revision;
                }
                const badge = row.querySelector(
                    `[data-slot="${version.verification}"]`,
                );
                if (badge instanceof HTMLElement) {
                    badge.hidden = false;
                }
                // The listing carries one row per revision; mark the
                // one the read plane currently serves so a pending
                // respin is distinguishable from what consumers get.
                const current = row.querySelector('[data-slot="current"]');
                if (current instanceof HTMLElement) {
                    current.hidden = !version.current;
                }
                const yanked = row.querySelector('[data-slot="yanked"]');
                if (yanked instanceof HTMLElement) {
                    yanked.hidden = !version.yanked;
                }
                const downloads = row.querySelector('[data-slot="downloads"]');
                // Pending and rejected versions were never downloadable;
                // a "0 downloads" there would read as a lifetime figure.
                // The count is version-level, so a superseded revision
                // row repeating it would claim downloads it never
                // served - only the current row shows it.
                if (
                    downloads instanceof HTMLElement &&
                    version.verification === "verified" &&
                    version.current
                ) {
                    downloads.textContent = `${formatCount(version.downloads)} downloads`;
                }
                const source = row.querySelector('[data-slot="source"]');
                // Only verified versions are browsable (the source route
                // gates on verified exactly like the artifact route),
                // and the route resolves name+version through the
                // served revision - a superseded row's link would show
                // the current revision's bytes under the wrong label,
                // so only the current row links.
                if (
                    source instanceof HTMLAnchorElement &&
                    version.verification === "verified" &&
                    version.current
                ) {
                    source.href =
                        `${ACCOUNT_URLS.source}?name=${encodeURIComponent(pkg.name)}` +
                        `&version=${encodeURIComponent(version.version)}`;
                    source.hidden = false;
                }
                const published = row.querySelector('[data-slot="published"]');
                if (published instanceof HTMLElement) {
                    published.textContent = formatPublished(
                        version.published_at,
                    );
                }
                versions.append(row);
            }
        }
        list.append(item);
    }
}

function renderSearchHits(
    list: HTMLElement,
    hits: SearchHit[],
    query: string,
): void {
    const template = document.getElementById("search-hit-template");
    if (!(template instanceof HTMLTemplateElement)) {
        return;
    }
    list.replaceChildren();
    for (const hit of hits) {
        const item = template.content.cloneNode(true) as DocumentFragment;
        const full = `${hit.scope}/${hit.name}`;
        const link = item.querySelector('[data-slot="link"]');
        if (link instanceof HTMLAnchorElement) {
            link.href = `${ACCOUNT_URLS.package}?name=${encodeURIComponent(full)}`;
        }
        const name = item.querySelector('[data-slot="name"]');
        if (name instanceof HTMLElement) {
            markTerms(name, full, searchTerms(query));
        }
        const version = item.querySelector('[data-slot="version"]');
        if (version instanceof HTMLElement) {
            version.textContent = hit.version;
        }
        const yanked = item.querySelector('[data-slot="yanked"]');
        if (yanked instanceof HTMLElement) {
            yanked.hidden = !hit.yanked;
        }
        const downloads = item.querySelector('[data-slot="downloads"]');
        if (downloads instanceof HTMLElement) {
            downloads.textContent = `${formatCount(hit.downloads)} downloads`;
        }
        list.append(item);
    }
}

// Wires the package search box: debounced, and generation-guarded so a
// slow response for an older query can never overwrite a newer one's
// results. The address keeps the search for Back and for a page that loads
// again. A 401 mid-search loads the page without it: it then says in the
// header, too, that nobody is signed in, and cannot be refused once more.
function wireSearch(root: HTMLElement): void {
    const input = root.querySelector("[data-search-input]");
    const list = root.querySelector("[data-search-results]");
    const status = root.querySelector("[data-search-status]");
    const failure = root.querySelector("[data-search-failure]");
    const retry = root.querySelector("[data-search-retry]");
    if (
        !(input instanceof HTMLInputElement) ||
        !(list instanceof HTMLElement) ||
        !(status instanceof HTMLElement) ||
        !(failure instanceof HTMLElement) ||
        !(retry instanceof HTMLElement)
    ) {
        return;
    }
    const say = (text: string, problem = "") => {
        status.textContent = text;
        failure.textContent = problem;
        retry.hidden = problem === "";
    };
    // Bumped on every keystroke - not merely when the debounced run
    // starts - so a response in flight for an older query can never
    // render into the debounce window of a newer one.
    let generation = 0;
    const run = async () => {
        const query = input.value.trim();
        const current = generation;
        if (query !== addressQuery()) {
            window.history.replaceState(
                null,
                "",
                query === ""
                    ? window.location.pathname
                    : `?${new URLSearchParams({ q: query })}#search-heading`,
            );
        }
        if (query === "") {
            list.replaceChildren();
            say("");
            return;
        }
        const outcome = asOutcome(await searchPackages(browserFetch, query));
        if (outcome.state === "signed-out") {
            window.location.replace(window.location.pathname);
            return;
        }
        if (current !== generation) {
            return;
        }
        if (outcome.state === "failed") {
            list.replaceChildren();
            say("", outcome.message);
            return;
        }
        const { results } = outcome.data;
        renderSearchHits(list, results, query);
        if (results.length === 0) {
            say(
                `No verified package has “${query}” in its name. Check the spelling. Pending versions are not searched.`,
            );
        } else if (results.length >= SEARCH_LIMIT) {
            say(
                `The first ${results.length} matches. Type more to narrow them.`,
            );
        } else {
            say(
                `${results.length} ${results.length === 1 ? "package" : "packages"}`,
            );
        }
    };
    const debouncedRun = debounce(() => {
        void run();
    }, SEARCH_DEBOUNCE_MS);
    const search = () => {
        generation += 1;
        // The old results must not pass for those of the new query.
        list.replaceChildren();
        say(input.value.trim() ? "Searching…" : "");
        debouncedRun();
    };
    input.addEventListener("input", search);
    retry.addEventListener("click", () => {
        input.focus();
        search();
    });
    const followAddress = () => {
        if (input.value.trim() !== addressQuery()) {
            input.value = addressQuery();
            search();
        }
    };
    window.addEventListener("popstate", followAddress);
    input.value = "";
    followAddress();
}

function addressQuery(): string {
    return new URLSearchParams(window.location.search).get("q") ?? "";
}

bootAccountShell(async (shell) => {
    const [usage, packages] = await Promise.all([
        getUsage(browserFetch),
        getPackages(browserFetch),
    ]);
    const usageOutcome = asOutcome(usage);
    const packagesOutcome = asOutcome(packages);
    if (
        usageOutcome.state === "signed-out" ||
        packagesOutcome.state === "signed-out"
    ) {
        shell.show("signed-out");
        return;
    }
    if (usageOutcome.state === "failed") {
        shell.show("error", usageOutcome.message);
        return;
    }
    if (packagesOutcome.state === "failed") {
        shell.show("error", packagesOutcome.message);
        return;
    }
    renderUsage(shell.root, usageOutcome.data);
    renderDownloadTotal(shell.root, packagesOutcome.data.packages);
    renderPackages(shell.root, packagesOutcome.data.packages);
    wireSearch(shell.root);
    shell.show("content");
    // The section in the address had no place until now.  Going there again also
    // moves the keyboard's place; WebKit does not finish a long smooth scroll.
    const { hash } = window.location;
    if (hash) {
        window.location.replace(hash);
        document
            .getElementById(hash.slice(1))
            ?.scrollIntoView({ behavior: "instant" });
    }
});
