type ClassValue = string | false | null | undefined;

export function joinClasses(...classes: ClassValue[]): string {
    return classes.filter(Boolean).join(" ");
}

// What opens below its trigger and floats above the page.
export const popoverClass =
    "absolute top-full z-40 mt-2 rounded-sm border border-line-strong bg-surface py-2 shadow-popover";

// A page of search results.  The footer starts below the first screen, so that
// it does not jump into view, under a finger, when few results replace the
// list that was there while the index loaded.  See also results-start.ts.
export const resultsClass = "min-h-[calc(100svh-4rem)]";

// Navigation beside a long page: it stays in view and scrolls by itself.
export const railClass =
    "sticky top-[calc(var(--header-height)+2rem)] max-h-[calc(100dvh-8rem)] overflow-y-auto";

// A list that opens above a long text.
export const drawerClass = "group/drawer border-b border-line";
export const drawerSummaryClass =
    "flex min-h-11 cursor-pointer list-none items-center gap-2 text-ui font-semibold text-ink hover:text-link [&::-webkit-details-marker]:hidden";

export const buttonBaseClass =
    "inline-flex items-center justify-center gap-2 rounded-sm text-ui font-semibold transition-colors";
export const buttonVariantClasses = {
    primary:
        "border border-transparent bg-accent px-5 py-3 text-on-accent hover:bg-accent-strong print:border-line-strong print:bg-transparent print:text-ink",
    secondary:
        "border border-line-strong px-5 py-3 text-ink hover:border-accent",
    ghost: "border border-transparent px-3 py-2 text-ink-muted hover:border-line hover:bg-surface-raised hover:text-ink",
} as const;
export const iconButtonClass = "h-10 w-10 p-0!";

export const badgeToneClasses = {
    default: "border-accent/35 bg-accent/10 text-accent-strong",
    success: "border-success/35 bg-success/10 text-success",
    warning: "border-warning/35 bg-warning/10 text-warning",
    danger: "border-danger/35 bg-danger/10 text-danger",
    muted: "border-line bg-surface-raised text-ink-muted",
} as const;
