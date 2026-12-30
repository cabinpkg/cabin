// Keeps the lists beside a long text at the reader's place, and marks the
// current section there and in the list above the text.

setupTocScrollSpy();
revealCurrent();
window.addEventListener("resize", revealCurrent);

// The side navigations scroll by themselves, so bring the entry that says where
// the reader is into their view.  `scrollIntoView` would move the page as well.
function reveal(link: Element): void {
    const rail = link.closest("[data-rail]");
    // Never scroll the entry away that holds the keyboard focus.
    if (!rail || rail.querySelector(":focus-visible")) {
        return;
    }
    const { top, bottom } = link.getBoundingClientRect();
    const view = rail.getBoundingClientRect();
    if (top < view.top || bottom > view.bottom) {
        rail.scrollTop += top - view.top - view.height / 3;
    }
}

function revealCurrent(): void {
    for (const link of document.querySelectorAll(
        "[data-rail] [aria-current]",
    )) {
        reveal(link);
    }
}

function setupTocScrollSpy(): void {
    // The list beside the article and the one above it, by section.
    const tocLinks = new Map<string, HTMLAnchorElement[]>();
    for (const link of document.querySelectorAll<HTMLAnchorElement>(
        "[data-toc-link]",
    )) {
        const id = link.dataset.tocLink;
        if (id) {
            tocLinks.set(id, [...(tocLinks.get(id) ?? []), link]);
        }
    }
    if (tocLinks.size === 0) {
        return;
    }

    const headings: HTMLElement[] = [];
    for (const id of tocLinks.keys()) {
        const heading = document.getElementById(id);
        if (heading) {
            headings.push(heading);
        }
    }
    if (headings.length === 0) {
        return;
    }

    const setActive = (id: string): void => {
        for (const [linkId, links] of tocLinks) {
            for (const link of links) {
                if (linkId !== id) {
                    link.removeAttribute("aria-current");
                } else if (!link.hasAttribute("aria-current")) {
                    link.setAttribute("aria-current", "location");
                    // The list must not move under the pointer.
                    if (!link.matches("[data-rail]:hover *")) {
                        reveal(link);
                    }
                }
            }
        }
    };

    const header = document.querySelector(".site-header");
    let ticking = false;
    const update = (): void => {
        ticking = false;
        // The active section is the last heading that has come as far up as a
        // link to it brings it, 1.5rem below the header.
        const covered = Math.max(
            0,
            header?.getBoundingClientRect().bottom ?? 0,
        );
        const { fontSize } = getComputedStyle(document.documentElement);
        const line = covered + 2 * parseFloat(fontSize);
        let activeId = "";
        for (const heading of headings) {
            if (heading.getBoundingClientRect().top <= line) {
                activeId = heading.id;
            } else {
                break;
            }
        }
        // The last sections of a page may be too short to get there.  At its
        // end the one in the address counts while it shows, else the last.
        if (
            window.innerHeight + window.scrollY >=
            document.documentElement.scrollHeight - 1
        ) {
            const linked = headings.find(
                ({ id }) => tocLinks.get(id)?.[0].hash === window.location.hash,
            );
            const top = linked?.getBoundingClientRect().top ?? -1;
            activeId =
                linked && top >= covered && top < window.innerHeight
                    ? linked.id
                    : headings[headings.length - 1].id;
        }
        setActive(activeId);
    };
    const onScroll = (): void => {
        if (!ticking) {
            ticking = true;
            window.requestAnimationFrame(update);
        }
    };

    window.addEventListener("scroll", onScroll, { passive: true });
    window.addEventListener("resize", onScroll, { passive: true });
    // Either may name another section in the address without a scroll.
    window.addEventListener("hashchange", onScroll);
    document.addEventListener("click", onScroll);
    update();
}
