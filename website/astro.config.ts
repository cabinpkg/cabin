import { unified } from "@astrojs/markdown-remark";
import sitemap from "@astrojs/sitemap";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "astro/config";
import rehypeAutolinkHeadings from "rehype-autolink-headings";
import rehypeSlug from "rehype-slug";
import { addAssetNotices, noticesFile } from "./src/lib/assetNotices";
import { SITE_URL } from "./src/lib/constants";
import { rehypeCodeBreaks } from "./src/lib/rehype-code-breaks";
import { remarkDocsLinks } from "./src/lib/remark-docs-links";

// The dev-server proxy target for the registry routes (see `vite.server`
// below). `changeOrigin` makes the upstream see the production Host so the
// Worker's hostname-role split picks the website plane.
const proxyToProduction = {
    target: SITE_URL,
    changeOrigin: true,
};

// Of the Nord colors that the docs use, the comment color and this blue have
// less than the 4.5:1 contrast of WCAG 1.4.3 on the code surface. The
// replacements are tokens of global.css.  They are a property, not a constant
// in the function: Astro keeps rendered Markdown until the serialized config
// changes, and that leaves function bodies out.
const readableColors = {
    name: "readable-colors",
    colors: {
        "#616E88": "var(--color-ink-muted)",
        "#5E81AC": "var(--color-accent)",
    } as Record<string, string>,
    tokens(lines: { color?: string }[][]) {
        for (const token of lines.flat()) {
            token.color =
                readableColors.colors[token.color ?? ""] ?? token.color;
        }
    },
};

export default defineConfig({
    site: SITE_URL,
    output: "static",
    integrations: [
        sitemap(),
        {
            name: "asset-notices",
            hooks: {
                "astro:build:done": ({ dir }) => addAssetNotices(dir),
            },
        },
    ],
    // Prefetch in-site links (on hover/tap) so docs page-to-page navigation
    // feels instant. Uses <link rel="prefetch"> with a same-origin fetch
    // fallback, and the prefetch runtime is bundled as an external script —
    // both satisfy the strict CSP (script-src 'self', connect-src 'self').
    prefetch: { prefetchAll: true },
    markdown: {
        // Cool terminal palette for code blocks, on the site's own surface
        // (pinned in global.css).
        shikiConfig: {
            theme: "nord",
            transformers: [readableColors],
        },
        // The unified (remark/rehype) pipeline from `@astrojs/markdown-remark`
        // (GFM, Shiki, heading IDs) plus: a remark step mapping the docs'
        // relative `*.md` cross-links to `/docs/<slug>/`, and rehype steps
        // that give each heading an id and append a self-link to it
        // (`src/scripts/docs.ts` turns clicking that link into "copy deep
        // link"). `processor` replaces the deprecated top-level
        // `markdown.remarkPlugins` / `markdown.rehypePlugins` options; user
        // rehype plugins run before Astro's own heading-id step, so
        // `rehype-slug` supplies the ids that `rehype-autolink-headings` needs.
        processor: unified({
            remarkPlugins: [remarkDocsLinks],
            rehypePlugins: [
                rehypeCodeBreaks,
                rehypeSlug,
                [
                    rehypeAutolinkHeadings,
                    {
                        // Append a small "#" affordance to each heading (styled
                        // in global.css). Only this anchor is the copy target —
                        // the heading text itself stays non-clickable.
                        behavior: "append",
                        content: [],
                        // The label describes the anchor's built-in behavior
                        // (fragment navigation); pages that load the docs
                        // enhancer upgrade it to the copy-link label at
                        // runtime, alongside the click handler.
                        properties: {
                            className: ["heading-anchor"],
                            ariaLabel: "Link to this section",
                        },
                    },
                ],
            ],
        }),
    },
    vite: {
        plugins: [tailwindcss()],
        build: {
            // Never inline scripts, so bundled page scripts (e.g. the docs
            // enhancer) are emitted as external files and the strict CSP
            // (`script-src 'self'`, no inline scripts) holds.
            assetsInlineLimit: 0,
            license: { fileName: noticesFile },
            rolldownOptions: {
                output: {
                    postBanner: `/*! See /${noticesFile} for third-party notices. */`,
                },
            },
        },
        // Dev-server-only (`astro dev`; Vite server options never reach the
        // static build): forward the registry routes mounted on the website
        // origin to production, so the account pages' relative fetches and
        // the host-only session cookie work from localhost.
        server: {
            proxy: {
                "^/api/": proxyToProduction,
            },
        },
    },
});
