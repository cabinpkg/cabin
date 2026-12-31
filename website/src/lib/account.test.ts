// node:test suite for the account API client (`npm test`). Runs on
// plain Node (>= 22.18 strips the type annotations natively), so the
// module under test stays dependency-free and fetch is mocked by hand.
import assert from "node:assert/strict";
import { test } from "node:test";
import {
    type ApiResult,
    asOutcome,
    type FetchLike,
    getUser,
    PACKAGE_NAME_PATTERN,
    packageDownloads,
    signOut,
} from "./account.ts";

interface Call {
    input: string;
    init: RequestInit | undefined;
}

function jsonResponse(status: number, body: unknown): Response {
    return new Response(JSON.stringify(body), {
        status,
        headers: { "Content-Type": "application/json" },
    });
}

// A fetch double that serves the queued responses in order and records
// every call for assertions.
function mockFetch(...responses: Array<Response | Error>): {
    fetch: FetchLike;
    calls: Call[];
} {
    const calls: Call[] = [];
    const fetch: FetchLike = (input, init) => {
        calls.push({ input, init });
        const next = responses.shift();
        if (next === undefined) {
            throw new Error("mockFetch ran out of responses");
        }
        return next instanceof Error
            ? Promise.reject(next)
            : Promise.resolve(next);
    };
    return { fetch, calls };
}

const envelope = (detail: string) => ({ errors: [{ detail }] });

test("the auth probe settles done on a 200 user payload", async () => {
    const user = { github_id: 1, login: "octocat", quota_class: "default" };
    const { fetch, calls } = mockFetch(jsonResponse(200, user));

    assert.deepEqual(asOutcome(await getUser(fetch)), {
        state: "done",
        data: user,
    });
    // The session cookie must ride along.
    assert.equal(calls[0]?.input, "/api/v1/user");
    assert.equal(calls[0]?.init?.credentials, "same-origin");
});

test("the auth probe settles signed-out on 401", async () => {
    const { fetch } = mockFetch(
        jsonResponse(401, envelope("authentication required")),
    );

    assert.deepEqual(asOutcome(await getUser(fetch)), {
        state: "signed-out",
    });
});

test("the auth probe settles failed on a non-401 failure, reusing the detail", async () => {
    const { fetch } = mockFetch(jsonResponse(500, envelope("internal error")));

    assert.deepEqual(asOutcome(await getUser(fetch)), {
        state: "failed",
        message: "internal error",
    });
});

test("the auth probe settles failed when the registry is unreachable", async () => {
    const { fetch } = mockFetch(new TypeError("fetch failed"));

    assert.deepEqual(asOutcome(await getUser(fetch)), {
        state: "failed",
        message: "the registry could not be reached",
    });
});

test("a failure without the error envelope falls back to the status", async () => {
    const { fetch } = mockFetch(
        new Response("<html>bad gateway</html>", { status: 502 }),
    );

    const result = await getUser(fetch);
    assert.deepEqual(result, {
        ok: false,
        status: 502,
        message: "the registry answered 502",
    });
});

test("quota refusals keep the API's detail and code-carrying envelope", async () => {
    const detail =
        "publish rate limit exceeded; retry after the token bucket refills";
    const { fetch } = mockFetch(
        jsonResponse(429, {
            errors: [{ detail, code: "rate_limited" }],
        }),
    );

    const result: ApiResult<unknown> = await getUser(fetch);
    assert.deepEqual(result, { ok: false, status: 429, message: detail });
});

test("signOut posts the logout mutation with the CSRF pair", async () => {
    const { fetch, calls } = mockFetch(jsonResponse(200, { ok: true }));

    const result = await signOut(fetch);
    assert.deepEqual(result, { ok: true, data: { ok: true } });
    assert.equal(calls[0]?.input, "/api/v1/user/logout");
    assert.equal(calls[0]?.init?.method, "POST");
    assert.equal(calls[0]?.init?.credentials, "same-origin");
    assert.equal(calls[0]?.init?.body, "{}");
    assert.deepEqual(calls[0]?.init?.headers, {
        "Content-Type": "application/json",
        "X-CSRF-Protection": "1",
    });
});

test("a mutation's outcome settles done, signed-out, or failed", async () => {
    // Success carries the payload through to the page...
    let { fetch } = mockFetch(jsonResponse(200, { ok: true }));
    assert.deepEqual(asOutcome(await signOut(fetch)), {
        state: "done",
        data: { ok: true },
    });

    // ...a 401 mid-operation sends the whole page signed-out...
    ({ fetch } = mockFetch(
        jsonResponse(401, envelope("authentication required")),
    ));
    assert.deepEqual(asOutcome(await signOut(fetch)), {
        state: "signed-out",
    });

    // ...and any other refusal surfaces the API's detail as the notice.
    ({ fetch } = mockFetch(jsonResponse(403, envelope("csrf detail"))));
    assert.deepEqual(asOutcome(await signOut(fetch)), {
        state: "failed",
        message: "csrf detail",
    });
});

test("packageDownloads counts each version once across its revisions", () => {
    const version = (
        version: string,
        revision: string,
        current: boolean,
        verification: "pending" | "verified" | "rejected",
        downloads: number,
    ) => ({
        version,
        revision,
        current,
        verification,
        yanked: false,
        published_at: "2026-07-01T00:00:00.000Z",
        downloads,
    });
    // A verified version with a pending respin repeats its
    // version-level count on both rows; the total must not double it.
    const pkg = {
        name: "acme/demo",
        versions: [
            version("1.0.0", "aa00000000000000", true, "verified", 100),
            version("1.0.0", "bb00000000000000", false, "pending", 100),
            version("0.9.0", "cc00000000000000", true, "verified", 7),
        ],
    };
    assert.equal(packageDownloads(pkg), 107);
});

test("PACKAGE_NAME_PATTERN admits exactly the registry's scoped names", () => {
    const scope39 = `a${"-".repeat(37)}b`;
    for (const name of [
        "cabin-ports/zlib",
        "a/b",
        "0x/fmt_lib-2",
        `${scope39}/x`,
    ]) {
        assert.ok(PACKAGE_NAME_PATTERN.test(name), name);
    }
    for (const name of [
        "zlib",
        "a/",
        "/b",
        "a/b/c",
        "Cabin/zlib",
        "cabin/Zlib",
        "-a/b",
        "a-/b",
        "a_b/c",
        `${scope39}c/x`,
        "a/_b",
        "a/-b",
        "a/b.c",
    ]) {
        assert.ok(!PACKAGE_NAME_PATTERN.test(name), name);
    }
});
