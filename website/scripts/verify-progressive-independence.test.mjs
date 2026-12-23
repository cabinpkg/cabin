// Fixtures for the progressive-independence matcher: functional /api/
// references must be caught, and prose or look-alike attributes must not
// (the docs legitimately document the API in text).
import assert from "node:assert/strict";
import { test } from "node:test";
import { apiReferences } from "./verify-progressive-independence.mjs";

test("functional /api/ references are caught", () => {
    assert.deepEqual(apiReferences('<a href="/api/v1/user">x</a>'), [
        "href=/api/v1/user",
    ]);
    assert.deepEqual(apiReferences("<form action='/api/v1/user/tokens'>"), [
        "action=/api/v1/user/tokens",
    ]);
    // Legal unquoted attribute values count too.
    assert.deepEqual(apiReferences("<a href=/api/v1/user>x</a>"), [
        "href=/api/v1/user",
    ]);
    assert.deepEqual(apiReferences('<img SRC="/api/v1/blob">'), [
        "src=/api/v1/blob",
    ]);
    // A `>` inside a quoted attribute value must not end the tag scan
    // early and let the reference evade.
    assert.deepEqual(apiReferences('<a title="a > b" href="/api/user">'), [
        "href=/api/user",
    ]);
    assert.deepEqual(apiReferences('<a href="/api/user?q=a>b">'), [
        "href=/api/user?q=a>b",
    ]);
    // Spelling out the origin does not make a resource independent.
    assert.deepEqual(
        apiReferences('<img src="https://cabinpkg.com/api/v1/blob">'),
        ["src=https://cabinpkg.com/api/v1/blob"],
    );
    assert.deepEqual(apiReferences('<form action="//cabinpkg.com/api/v1">'), [
        "action=//cabinpkg.com/api/v1",
    ]);
    assert.deepEqual(
        apiReferences('<link rel="preload" href="https://cabinpkg.com/api/">'),
        ["href=https://cabinpkg.com/api/"],
    );
    assert.deepEqual(apiReferences('<img src="https://example.org/api/">'), []);
    // A noscript fallback renders exactly when scripts do not, so a
    // functional reference inside one must register (the parser runs
    // script-less; with scripting on this is an unwalkable text node).
    assert.deepEqual(
        apiReferences(
            '<body><noscript><a href="/api/v1/user">x</a></noscript></body>',
        ),
        ["href=/api/v1/user"],
    );
});

test("the sign-in link is the one functional exception", () => {
    assert.deepEqual(
        apiReferences('<a href="/api/auth/login">Sign in</a>'),
        [],
    );
    // Only as a link the visitor follows, and only that exact route.
    assert.deepEqual(apiReferences('<form action="/api/auth/login">'), [
        "action=/api/auth/login",
    ]);
    assert.deepEqual(
        apiReferences('<link rel="prefetch" href="/api/auth/login">'),
        ["href=/api/auth/login"],
    );
    assert.deepEqual(apiReferences('<a href="/api/auth/claim/fmtlib">x</a>'), [
        "href=/api/auth/claim/fmtlib",
    ]);
});

test("packages may be named api and link to any https address", () => {
    for (const href of [
        "/packages/acme/api/1.0.0",
        "/packages/api/widget",
        "https://example.org/docs/api/",
        "https://cabinpkg.com/api/v1/user",
    ]) {
        assert.deepEqual(apiReferences(`<a href="${href}">x</a>`), [], href);
    }
});

test("prose and look-alike attributes are exempt", () => {
    for (const html of [
        // Documentation prose (angle brackets in rendered prose arrive
        // HTML-escaped, so raw text never looks like a tag).
        "<p>the PUT /api/v1/packages route</p>",
        "<p>Use href=/api/user to link.</p>",
        "<code>&lt;a href=&quot;/api/v1/user&quot;&gt;</code>",
        // Non-target attributes, including ones embedding href= text.
        '<div data-href="/api/v1/user">x</div>',
        '<span title="href=/api/user">x</span>',
        // Ordinary asset references.
        '<script src="/_astro/account.js"></script>',
        // Commented-out markup.
        '<!-- <a href="/api/v1/user">x</a> -->',
    ]) {
        assert.deepEqual(apiReferences(html), [], html);
    }
});
