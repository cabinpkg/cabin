import { unstable_startWorker } from "wrangler";

/**
 * Serves one of the fixture builds and puts its address into the
 * environment of the tests. Cloudflare's own asset server applies
 * `_headers`, `_redirects` and wrangler.jsonc as production does. HTTPS,
 * because the site's CSP upgrades every request. Port 0 lets several
 * checkouts test at once.
 */
async function serve(state: string) {
    const worker = await unstable_startWorker({
        config: "wrangler.jsonc",
        assets: `dist-fixtures/${state}`,
        dev: {
            server: { port: 0, secure: true },
            inspector: false,
            watch: false,
            // The two servers would lock each other's database.
            persist: false,
            logLevel: "error",
        },
        sendMetrics: false,
    });
    // Without a runtime, the address never comes.
    const failed = new Promise<never>((_, reject) =>
        worker.raw.once("error", (event) => reject(event.cause ?? event)),
    );
    const { origin } = await Promise.race([worker.url, failed]);
    process.env[`SITE_${state.toUpperCase()}`] = origin;
    return worker;
}

/**
 * Not Playwright's `webServer`, whose servers get process groups of their
 * own and can outlive a cancelled `cargo ci`.
 */
export default async () => {
    process.env.CLOUDFLARE_CF_FETCH_ENABLED = "false";
    const workers = [await serve("available"), await serve("unavailable")];
    return () => Promise.all(workers.map((worker) => worker.dispose()));
};
