/**
 * The two credentials this dashboard knows, and where each is allowed to live.
 *
 * The **bearer token** (`[web] token`) is the machine credential: it goes in
 * `localStorage` under the key this app has always used, so a page reload keeps
 * working and `curl -H "Authorization: Bearer …"` is the same credential.
 *
 * The **admin password** (`[web] admin_password_hash`, checked with HTTP Basic)
 * is the human one. It lives in `sessionStorage` only — a tab that is closed
 * forgets it, and a shared machine's browser profile does not hold a login for a
 * radio that can put a carrier on the air. It is never written to `localStorage`,
 * never logged, and never rendered back.
 *
 * Precedence when both are held: the password. It is the credential the operator
 * typed as a human, and the daemon accepts either one — so the one that says
 * "this person is here" wins over the one that may have been pasted once years
 * ago. The bearer token is still sent whenever it is the only thing stored, which
 * is every deployment that has never set an admin password.
 *
 * A WebSocket handshake cannot set a header, so the same two credentials go as
 * query parameters (`?token=`, `?auth=`), which the daemon honours **only on an
 * upgrade request** — a URL gets logged, an `Authorization` header does not.
 */

const TOKEN_KEY = "rustrepeater.token";
const BASIC_KEY = "rustrepeater.auth";

/** Fired when the daemon answers 401: the shell shows the gate. */
export const UNAUTHORIZED = "rr:unauthorized";

let token: string | null = read(TOKEN_KEY, "local");
let basic: string | null = read(BASIC_KEY, "session");
let denied = false;
/** Whether this listener asks for a credential at all: `null` until something
 * asked the daemon, then `effective.authenticated`. A daemon with neither
 * credential configured (a loopback bench) must not be handed a gate it cannot
 * satisfy — the gate has no door there, and the old `!hasCredential() ||`
 * condition put a modal wall in front of every page. */
let needed: boolean | null = null;

function read(key: string, store: "local" | "session"): string | null {
  try {
    const raw = window[store === "local" ? "localStorage" : "sessionStorage"].getItem(key);
    return raw ? raw.trim() || null : null;
  } catch {
    // A profile with storage disabled is a reason to keep working in-memory, not
    // a reason for the page to throw before it renders.
    return null;
  }
}

function keep(key: string, value: string | null, store: "local" | "session") {
  try {
    const s = window[store === "local" ? "localStorage" : "sessionStorage"];
    if (value) s.setItem(key, value);
    else s.removeItem(key);
  } catch {
    /* kept in memory for this page load only */
  }
}

/** `admin:<pw>` as the base64 HTTP Basic token the daemon's `decode_basic` wants. */
function encode(user: string, password: string): string {
  const bytes = new TextEncoder().encode(`${user}:${password}`);
  let bin = "";
  bytes.forEach((b) => {
    bin += String.fromCharCode(b);
  });
  return btoa(bin);
}

/** Listeners (the context) so React re-renders when a credential moves. */
const listeners = new Set<() => void>();
function notify() {
  listeners.forEach((l) => l());
}

export interface AuthApi {
  /** The bearer token, trimmed, or null. */
  token: string | null;
  /** Whether the daemon asks for a credential: `null` until measured. */
  needed: () => boolean | null;
  /** Forget what this browser holds and close the gate. */
  dismiss: () => void;
  /** Whether a Basic credential is held; never the password itself. */
  hasPassword: boolean;
  /** What the browser will send: `"basic"` | `"token"` | `null`. */
  kind: () => "basic" | "token" | null;
  /** Whether any credential is held at all. */
  hasCredential: () => boolean;
  /** Whether the daemon refused the credential we hold. */
  isDenied: () => boolean;
  setToken: (t: string) => void;
  setPassword: (password: string) => void;
  /** Forget both credentials. */
  forget: () => void;
  /** The `Authorization` value to send, or null when there is nothing to send. */
  header: () => string | null;
  /** The credential part of a WebSocket query string, without the `&`. */
  query: () => string;
  subscribe: (fn: () => void) => () => void;
}

export const auth: AuthApi = {
  get token() {
    return token;
  },
  get hasPassword() {
    return basic !== null;
  },
  needed: () => needed,
  dismiss: () => {
    denied = false;
    notify();
  },
  kind: () => (basic ? "basic" : token ? "token" : null),
  hasCredential: () => basic !== null || token !== null,
  isDenied: () => denied,
  setToken: (t: string) => {
    const trimmed = t.trim();
    token = trimmed.length > 0 ? trimmed : null;
    keep(TOKEN_KEY, token, "local");
    denied = false;
    notify();
  },
  setPassword: (password: string) => {
    // The daemon has exactly one account and accepts `admin` or an empty user.
    basic = password.length > 0 ? encode("admin", password) : null;
    keep(BASIC_KEY, basic, "session");
    denied = false;
    notify();
  },
  forget: () => {
    token = null;
    basic = null;
    keep(TOKEN_KEY, null, "local");
    keep(BASIC_KEY, null, "session");
    notify();
  },
  header: () => {
    if (basic) return `Basic ${basic}`;
    if (token) return `Bearer ${token}`;
    return null;
  },
  query: () => {
    if (basic) return `auth=${encodeURIComponent(basic)}`;
    if (token) return `token=${encodeURIComponent(token)}`;
    return "";
  },
  subscribe: (fn: () => void) => {
    listeners.add(fn);
    return () => listeners.delete(fn);
  },
};

/**
 * Learn whether the daemon wants a credential, from `GET /api/config/effective`'s
 * `authenticated` (the daemon's own `[web] has_credential()` answer).
 *
 * The gate's old condition was "nothing stored", which put a modal wall in front
 * of a loopback bench that configures no credential at all: the fields named a
 * password and a token that were never armed, and there was nothing honest to
 * type into them. The daemon states the fact on every `/api/config` answer, so
 * the shell asks rather than infers. `authenticated: true` keeps the gate; a
 * 200 with `false` closes it for good.
 */
export function observeNeeded(wants: boolean) {
  if (needed === wants) return;
  needed = wants;
  notify();
}

/** The shell's gate condition, in one place: the daemon asks for a credential
 * (`needed !== false`), nothing valid is held, or a stored one was refused. A
 * daemon that answered `authenticated: false` never shows the gate — there is
 * nothing it could accept. */
export function gateOpen(api: AuthApi): boolean {
  if (api.isDenied()) return true;
  const wants = api.needed();
  // Unmeasured is not "yes": the shell asks the daemon once and only then blocks.
  // A modal rendered before the answer is the wall this round removed.
  if (wants === null) return false;
  if (!wants) return false;
  return !api.hasCredential();
}

/** Record that the daemon said no, and let the shell know. `needed` is left
 * alone: a refusal proves a credential was checked, which is `true`; an ignored
 * header (a listener with nothing armed) proves nothing. */
export function noteUnauthorized() {
  denied = true;
  window.dispatchEvent(new CustomEvent(UNAUTHORIZED));
}

/** A credential was just stored: the gate closes whether or not the 401 came
 * from this tab's own request. */
export function clearUnauthorized() {
  denied = false;
}
