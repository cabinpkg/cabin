export function formatBytes(bytes: number): string {
    if (!Number.isFinite(bytes) || bytes < 0) {
        return "";
    }
    const units = ["B", "KiB", "MiB", "GiB"];
    let value = bytes;
    let unit = 0;
    // By the value as it is shown: 1023.96 KiB would read "1024.0 KiB".
    while (Number(value.toFixed(1)) >= 1024 && unit < units.length - 1) {
        value /= 1024;
        unit += 1;
    }
    return `${unit === 0 ? String(value) : value.toFixed(1)} ${units[unit]}`;
}

export function formatCount(value: number): string {
    if (!Number.isFinite(value) || value < 0) {
        return "";
    }
    return new Intl.NumberFormat("en").format(value);
}

/** A registry timestamp, as in `published 2026-11-30 09:15 UTC`. */
export function formatPublished(value: string): string {
    const time = Date.parse(value);
    return Number.isFinite(time)
        ? `published ${new Date(time).toISOString().slice(0, 16).replace("T", " ")} UTC`
        : "";
}
