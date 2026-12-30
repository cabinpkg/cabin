type ClassValue = string | false | null | undefined;

export function joinClasses(...classes: ClassValue[]): string {
    return classes.filter(Boolean).join(" ");
}

export const surfaceClass = "border border-line bg-surface";
export const interactiveSurfaceClass =
    "transition-colors hover:border-accent/60 hover:bg-surface-raised";

// What opens below its trigger and floats above the page.
export const popoverClass =
    "absolute top-full z-40 mt-2 rounded-sm border border-line-strong bg-surface py-2 shadow-popover";

export const buttonBaseClass =
    "inline-flex items-center justify-center gap-2 rounded-sm text-ui font-semibold transition-colors";
export const buttonVariantClasses = {
    primary:
        "border border-transparent bg-accent px-5 py-3 text-on-accent hover:bg-accent-strong",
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
