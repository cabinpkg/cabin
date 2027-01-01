const crypto = require("crypto");
const http = require("http");
const port = process.argv[2];
// The Actions OIDC issuer: one keypair per run, served as the JWKS the
// worker's GITHUB_JWKS_URL override points at, with a local-only mint
// endpoint in place of Actions' token URL.
// Claim defaults mirror the production VERIFIER_* pins in
// api/wrangler.jsonc so the deployed pin values are what the run
// exercises; the negative legs override individual claims.
const { publicKey, privateKey } = crypto.generateKeyPairSync("rsa", { modulusLength: 2048 });
const jwk = { ...publicKey.export({ format: "jwk" }), kid: "smoke-oidc", alg: "RS256", use: "sig" };
const b64url = (data) => Buffer.from(data).toString("base64url");
const mintJwt = (overrides) => {
  const now = Math.floor(Date.now() / 1000);
  const claims = {
    iss: "https://token.actions.githubusercontent.com",
    aud: "cabinpkg.com/verifier",
    jti: crypto.randomUUID(),
    iat: now,
    exp: now + 300,
    repository_owner_id: "35998702",
    repository_id: "119684778",
    workflow_ref: "cabinpkg/cabin/.github/workflows/registry-verify.yml@refs/heads/main",
    ref: "refs/heads/main",
    ...overrides,
  };
  const signing = `${b64url(JSON.stringify({ alg: "RS256", typ: "JWT", kid: "smoke-oidc" }))}.${b64url(JSON.stringify(claims))}`;
  const signature = crypto.sign("sha256", Buffer.from(signing), privateKey).toString("base64url");
  return `${signing}.${signature}`;
};
// The verifier's GitHub App, with a keypair of this run's own:
// GET /__app/key hands the Worker's half to the harness for .dev.vars,
// and the token endpoint takes only a JWT that verifies against the
// other. GET /__app/dispatches counts what the dispatch endpoint
// accepted and refused; POST /__app/refuse makes it refuse until
// POST /__app/accept.
const app = crypto.generateKeyPairSync("rsa", { modulusLength: 2048 });
const dispatches = { accepted: 0, refused: 0 };
let refusing = false;
const isAppJwt = (authorization) => {
  const [header, claims, signature] = (authorization || "").replace(/^Bearer /, "").split(".");
  if (!signature) return false;
  const decode = (part) => JSON.parse(Buffer.from(part, "base64url"));
  const now = Math.floor(Date.now() / 1000);
  const { iss, iat, exp } = decode(claims);
  return decode(header).alg === "RS256"
    && crypto.verify("sha256", Buffer.from(`${header}.${claims}`), app.publicKey,
      Buffer.from(signature, "base64url"))
    && iss === "4242" && iat <= now && exp > now && exp - iat <= 600;
};
const api = {
  "/user": { id: 0, login: "Smoke" },
  "/users/smoke": { id: 0, login: "smoke", type: "User" },
  "/users/smokeorg": { id: 7280970, login: "smokeorg", type: "Organization" },
  "/users/denyorg": { id: 555, login: "denyorg", type: "Organization" },
  "/users/imposterorg": { id: 666, login: "imposterorg", type: "Organization" },
  "/users/swaporg": { id: 777, login: "swaporg", type: "Organization" },
  "/orgs/smokeorg/memberships/Smoke": {
    state: "active", role: "admin",
    user: { id: 0, login: "Smoke" },
    organization: { id: 7280970, login: "smokeorg" },
  },
  "/orgs/denyorg/memberships/Smoke": {
    state: "active", role: "member",
    user: { id: 0, login: "Smoke" },
    organization: { id: 555, login: "denyorg" },
  },
  "/orgs/imposterorg/memberships/Smoke": {
    state: "active", role: "admin",
    user: { id: 999, login: "Smoke" },
    organization: { id: 666, login: "imposterorg" },
  },
  "/orgs/swaporg/memberships/Smoke": {
    state: "active", role: "admin",
    user: { id: 0, login: "Smoke" },
    organization: { id: 778, login: "swaporg" },
  },
  "/users/statedrift": { id: 888, login: "statedrift", type: "Organization" },
  "/orgs/statedrift/memberships/Smoke": {
    state: "active", role: "admin",
    user: { id: 0, login: "Smoke" },
    organization: { id: 888, login: "statedrift" },
  },
  // Fully grantable like statedrift, so their refusals can only be
  // the name-fidelity checks: 'core' is reserved vocabulary, and
  // 'sm0keorg' skeleton-folds to the claimed 'smokeorg'.
  "/users/core": { id: 900, login: "core", type: "Organization" },
  "/orgs/core/memberships/Smoke": {
    state: "active", role: "admin",
    user: { id: 0, login: "Smoke" },
    organization: { id: 900, login: "core" },
  },
  "/users/sm0keorg": { id: 901, login: "sm0keorg", type: "Organization" },
  "/orgs/sm0keorg/memberships/Smoke": {
    state: "active", role: "admin",
    user: { id: 0, login: "Smoke" },
    organization: { id: 901, login: "sm0keorg" },
  },
};
// GET /__jwks/hits reports how often the JWKS was fetched.
let jwksHits = 0;
// POST /__drift/on makes /users/smoke name a different account than
// /user, so the self-claim's id-equality refusal can be exercised and
// then reverted within one run.
let drift = false;
// POST /__signin/<mode> swaps /user between the seeded account and the
// sign-in leg's profiles; "off" restores the default. The young
// created_at is relative to now (the sign-up age gate compares against
// the clock), trimmed to GitHub's second-precision shape - the
// registry's strict parser rejects toISOString's milliseconds.
let signin = "off";
const signinUsers = () => {
  const young = new Date(Date.now() - 5 * 86400000)
    .toISOString()
    .replace(/\.\d+Z$/, "Z");
  return {
    "existing-young": { id: 0, login: "Smoke", created_at: young },
    "fresh-young": { id: 3, login: "fresh", created_at: young },
    "fresh-old": { id: 4, login: "veteran", created_at: "2008-01-14T04:33:35Z" },
    // An allowlisted new account with no creation time, and an old one
    // the allowlist does not admit.
    "fresh-undated": { id: 3, login: "fresh" },
    "fresh-unlisted": { id: 5, login: "unlisted", created_at: "2008-01-14T04:33:35Z" },
  };
};
// GET /user/emails, which a sign-in and a session mint read for the
// account's notification address. POST /__emails/<mode> swaps the listing:
// "listed" (the default) puts the verified primary address on the
// second page, behind a full page of secondary ones; "moved" has
// another verified primary address; "unverified" has no verified
// primary one; "down" answers 500; "stalled" never answers; and
// "unscoped" is a token without user:email - the code exchange and
// check-token grant no scope, and the listing stays readable so that a
// registry which read it anyway would be caught storing it.
let emails = "listed";
const secondary = (n) => ({ email: `old${n}@example.com`, primary: false, verified: true, visibility: null });
const primary = (email, verified) => ({ email, primary: true, verified, visibility: "private" });
const listed = [
  Array.from({ length: 100 }, (_, n) => secondary(n)),
  [secondary(100), primary("smoke@example.com", true)],
];
const emailPages = {
  listed,
  unscoped: listed,
  moved: [[secondary(0), primary("moved@example.com", true)]],
  unverified: [[primary("smoke@example.com", false), secondary(0)]],
  down: null,
  stalled: null,
};
// The Cloudflare purge API, which the registry reaches through
// CLOUDFLARE_API_BASE: POST /zones/smoke-zone/purge_cache records the
// URLs it accepted and GET /__purge/urls lists them. POST /__purge/fail
// makes it report failure until POST /__purge/ok.
const purged = [];
let purgeFails = false;
http.createServer((req, res) => {
  res.setHeader("content-type", "application/json");
  if (req.method === "POST" && (req.url === "/__drift/on" || req.url === "/__drift/off")) {
    drift = req.url === "/__drift/on";
    res.end("{}");
  } else if (req.method === "POST" && req.url.startsWith("/__signin/")) {
    const mode = req.url.slice("/__signin/".length);
    if (mode !== "off" && !signinUsers()[mode]) {
      res.statusCode = 404;
      res.end(JSON.stringify({ message: "unknown signin mode" }));
      return;
    }
    signin = mode;
    res.end("{}");
  } else if (req.method === "POST" && req.url.startsWith("/__emails/")) {
    const mode = req.url.slice("/__emails/".length);
    if (!(mode in emailPages)) {
      res.statusCode = 404;
      res.end(JSON.stringify({ message: "unknown emails mode" }));
      return;
    }
    emails = mode;
    res.end("{}");
  } else if (req.method === "GET" && req.url === "/__app/key") {
    res.end(JSON.stringify({ pem: app.privateKey.export({ format: "pem", type: "pkcs8" }) }));
  } else if (req.method === "GET" && req.url === "/__app/dispatches") {
    res.end(JSON.stringify(dispatches));
  } else if (req.method === "POST" && (req.url === "/__app/refuse" || req.url === "/__app/accept")) {
    refusing = req.url === "/__app/refuse";
    res.end("{}");
  } else if (req.method === "POST" && req.url === "/app/installations/515151/access_tokens") {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      const narrowed = JSON.stringify({ repository_ids: [119684778], permissions: { actions: "write" } });
      if (!req.headers["user-agent"] || !isAppJwt(req.headers.authorization) || body !== narrowed) {
        res.statusCode = 401;
        res.end(JSON.stringify({ message: "Bad credentials" }));
        return;
      }
      res.statusCode = 201;
      res.end(JSON.stringify({ token: "ghs_smoke_installation" }));
    });
  } else if (req.method === "POST"
    && req.url === "/repos/cabinpkg/cabin/actions/workflows/registry-verify.yml/dispatches") {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      const authorized = req.headers.authorization === "Bearer ghs_smoke_installation";
      if (refusing || !authorized || body !== JSON.stringify({ ref: "main" })) {
        dispatches.refused += 1;
        res.statusCode = 500;
        res.end(JSON.stringify({ message: "Server Error" }));
        return;
      }
      dispatches.accepted += 1;
      res.statusCode = 204;
      res.end();
    });
  } else if (req.method === "POST" && (req.url === "/__purge/fail" || req.url === "/__purge/ok")) {
    purgeFails = req.url === "/__purge/fail";
    res.end("{}");
  } else if (req.method === "GET" && req.url === "/__purge/urls") {
    res.end(JSON.stringify({ urls: purged }));
  } else if (req.method === "POST" && req.url === "/zones/smoke-zone/purge_cache") {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      if (req.headers.authorization !== "Bearer smoke-purge-token" || purgeFails) {
        res.statusCode = purgeFails ? 500 : 403;
        res.end(JSON.stringify({ success: false, errors: [{ code: 0, message: "refused" }] }));
        return;
      }
      purged.push(...JSON.parse(body).files);
      res.end(JSON.stringify({ success: true, errors: [], messages: [], result: { id: "smoke" } }));
    });
  } else if (req.method === "GET" && req.url === "/.well-known/jwks") {
    // Unauthenticated, like GitHub's real JWKS. Counted, so the
    // admission leg can bound how many upstream fetches an
    // unknown-kid flood buys.
    jwksHits += 1;
    res.end(JSON.stringify({ keys: [jwk] }));
  } else if (req.method === "GET" && req.url === "/__jwks/hits") {
    res.end(JSON.stringify({ hits: jwksHits }));
  } else if (req.method === "POST" && req.url === "/__oidc/token") {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      res.end(JSON.stringify({ jwt: mintJwt(body ? JSON.parse(body) : {}) }));
    });
  } else if (req.method === "GET" && req.url.startsWith("/__actions/token?")) {
    // Actions' own mint, which the verification driver calls: the
    // request token as the bearer (the harness's
    // ACTIONS_REQUEST_TOKEN), the audience as a query parameter.
    if (req.headers.authorization !== "Bearer smoke-actions-request") {
      res.statusCode = 401;
      res.end(JSON.stringify({ message: "Bad credentials" }));
      return;
    }
    const aud = new URL(req.url, "http://127.0.0.1").searchParams.get("audience");
    res.end(JSON.stringify({ value: mintJwt({ aud }) }));
  } else if (req.method === "POST" && req.url === "/applications/Ov23liAgmw27EQavKC8H/token") {
    // The check-token endpoint the session mint proves identity with:
    // Basic auth with the app's own client credentials (the id is
    // wrangler.jsonc's public GITHUB_CLIENT_ID var, the secret the
    // harness's .dev.vars value), and only this app's tokens name a
    // user - anything else is GitHub's 404, like a foreign app's token
    // or a PAT. gho_outsider proves 'friend' (id 2), whom
    // ALLOWED_GITHUB_IDS does not admit.
    const basic = Buffer.from("Ov23liAgmw27EQavKC8H:smoke-client-secret").toString("base64");
    if (req.headers.authorization !== `Basic ${basic}`) {
      res.statusCode = 401;
      res.end(JSON.stringify({ message: "Bad credentials" }));
      return;
    }
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      const user = {
        gho_smoke: api["/user"],
        gho_outsider: { id: 2, login: "friend" },
      }[JSON.parse(body || "{}").access_token];
      if (user) {
        const scopes = emails === "unscoped" ? [] : ["user:email"];
        res.end(JSON.stringify({ scopes, user }));
      } else {
        res.statusCode = 404;
        res.end(JSON.stringify({ message: "Not Found" }));
      }
    });
  } else if (req.method === "POST" && req.url === "/login/oauth/access_token") {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      const redirect = new URLSearchParams(body).get("redirect_uri");
      const registered = ["https://cabinpkg.com/api/auth/callback"];
      if (!registered.includes(redirect)) {
        res.statusCode = 400;
        res.end(JSON.stringify({ error: "redirect_uri_mismatch" }));
        return;
      }
      const scope = emails === "unscoped" ? "" : "user:email";
      res.end(JSON.stringify({ access_token: "gho_smoke", token_type: "bearer", scope }));
    });
  } else if (req.method === "GET" && req.url.startsWith("/user/emails?")) {
    const query = new URL(req.url, "http://127.0.0.1").searchParams;
    const pages = emailPages[emails];
    if (req.headers.authorization !== "Bearer gho_smoke") {
      res.statusCode = 401;
      res.end(JSON.stringify({ message: "Requires authentication" }));
    } else if (emails === "stalled") {
      // Left open: the registry's own deadline ends the read.
    } else if (!pages || query.get("per_page") !== "100") {
      res.statusCode = 500;
      res.end(JSON.stringify({ message: "Server Error" }));
    } else {
      res.end(JSON.stringify(pages[Number(query.get("page")) - 1] || []));
    }
  } else if (req.method === "GET" && api[req.url]) {
    if (!/^Bearer gho_smoke$/.test(req.headers.authorization || "")) {
      res.statusCode = 401;
      res.end(JSON.stringify({ message: "Requires authentication" }));
      return;
    }
    if (req.url === "/users/smoke" && drift) {
      res.end(JSON.stringify({ id: 999, login: "smoke", type: "User" }));
      return;
    }
    if (req.url === "/user" && signin !== "off") {
      res.end(JSON.stringify(signinUsers()[signin]));
      return;
    }
    res.end(JSON.stringify(api[req.url]));
  } else {
    res.statusCode = 404;
    res.end(JSON.stringify({ message: "Not Found" }));
  }
}).listen(port, "127.0.0.1");
