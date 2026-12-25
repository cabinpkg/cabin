import { defineConfig, devices } from "@playwright/test";

export default defineConfig({
    testDir: "browser-tests",
    outputDir: "node_modules/.cache/browser-tests",
    fullyParallel: true,
    forbidOnly: true,
    // Also ends a run whose server never answers.
    globalTimeout: 10 * 60_000,
    reporter: "list",
    globalSetup: "./browser-tests/serve.ts",
    use: {
        baseURL: process.env.SITE_AVAILABLE,
        ignoreHTTPSErrors: true,
        contextOptions: { reducedMotion: "reduce" },
    },
    projects: [
        {
            name: "chromium",
            use: {
                ...devices["Desktop Chrome"],
                // Without it the server logs each certificate it presents.
                launchOptions: { args: ["--ignore-certificate-errors"] },
            },
        },
        { name: "firefox", use: devices["Desktop Firefox"] },
        { name: "webkit", use: devices["Desktop Safari"] },
    ],
});
