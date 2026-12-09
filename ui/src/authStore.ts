/**
 * The one credential this dashboard knows, and where it is allowed to live.
 *
 * The **admin password** (`[web] admin_password_hash`, checked with HTTP Basic)
 * is the only credential the daemon has. It lives in `sessionStorage` only — a
 * tab that is closed forgets it, and a shared machine's browser profile does not
 * hold a login for a radio that can put a carrier on the air. It is never written
 * to `localStorage`, never logged, and never rendered back.
 *
 * It used to have a twin: a bearer token from `[web] token`, kept in
 * `localStorage`, either credential opening `/api/*` on its own. That is gone,
 * because two credentials meant two ways to be turned away and exactly one login
 * field to offer them in — and a machine that needs to script this daemon uses the
 * same password with `curl -u admin:…`. A stale `Authorization: Bearer …` header
 * is simply not a credential here.
 *
 * A WebSocket handshake cannot set a header, so the password travels as `?auth=`
 * (the base64 `admin:<pw>` Basic token), which the daemon honours **only on an
 * upgrade request** — a URL gets logged, an `Authorization` header does not.
 *
 * The gate this store drives is the only sign-in surface: the daemon answers a
 * refusal with `401` and **no** `WWW-Authenticate`, so the browser never opens its
 * own credentials box first and leaves the page asking again (fact 47).
 */

const BASIC_KEY = "rustrepeater.auth";

/** Fired when the daemon refuses the credential this store holds. */
export const UNAUTHORIZED = "rr:unauthorized";

let basic: string | null = read(BASIC_KEY, "session");
let denied = false;
/** Bumped on every credential change, so a poll can depend on "the credential
 * this page presents" without ever holding the password itself. */
let version = 0;
/** Whether this listener asks for a credential at all: `null` until something
 * asked the daemon, then `effective.authenticated`. A daemon with no credential
 * configured (a loopback bench) must not be handed a gate it cannot satisfy —
 * the gate has no door there, and the old `!hasCredential() ||` condition put a
 * modal wall in front of every page. */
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
  /** Whether the daemon asks for a credential: `null` until measured. */
  needed: () => boolean | null;
  /** Whether a password is held; never the password itself. */
  hasPassword: boolean;
  /** Whether any credential is held at all — with one credential, the same
   * question as `hasPassword`, kept because the sign-in copy asks it. */
  hasCredential: () => boolean;
  /** Whether the daemon refused the credential we hold. */
  isDenied: () => boolean;
  /** What a page's polling depends on while it waits for a sign-in. Changes
   * whenever the presented credential changes, and carries nothing secret: a
   * password must never reach a `useMemo` key or a rendered string. */
  version: () => number;
  setPassword: (password: string) => void;
  /** Forget the credential (Logout). */
  forget: () => void;
  /** The `Authorization` value to send, or null when there is nothing to send. */
  header: () => string | null;
  /** The credential part of a WebSocket query string, without the `&`. */
  query: () => string;
  subscribe: (fn: () => void) => () => void;
}

export const auth: AuthApi = {
  get hasPassword() {
    return basic !== null;
  },
  needed: () => needed,
  hasCredential: () => basic !== null,
  isDenied: () => denied,
  version: () => version,
  setPassword: (password: string) => {
    // The daemon has exactly one account and accepts `admin` or an empty user.
    basic = password.length > 0 ? encode("admin", password) : null;
    keep(BASIC_KEY, basic, "session");
    denied = false;
    version += 1;
    notify();
  },
  forget: () => {
    basic = null;
    keep(BASIC_KEY, null, "session");
    // The next request will be refused, and the operator just asked to be
    // locked out: show the gate now rather than when a poll finds out. A
    // listener that arms no credential still will not block (`gateOpen` asks
    // `needed` first), so this cannot re-create the doorless modal.
    denied = true;
    version += 1;
    notify();
  },
  header: currentHeader,
  query: () => (basic ? `auth=${encodeURIComponent(basic)}` : ""),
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
 * of a loopback bench that configures no credential at all: the field named a
 * password that was never armed, and there was nothing honest to type into it.
 * The daemon states the fact on every `/api/config` answer, so
 * the shell asks rather than infers. `authenticated: true` keeps the gate; a
 * 200 with `false` closes it for good.
 */
export function observeNeeded(wants: boolean) {
  if (needed === wants) return;
  needed = wants;
  notify();
}

/** The shell's gate condition, in one place: **the daemon refused us.**
 *
 * It used to be "the daemon asks for a credential and this browser holds none",
 * which put a second sign-in on top of a session that was already working — a
 * browser that had cached an HTTP Basic credential answered every request, and
 * the page still blocked, because the credential was in the browser and not in
 * this store. A refusal is the fact that matters, and `noteUnauthorized` is the
 * only thing that states it: a fresh visitor to a guarded daemon gets a 401 from
 * the first poll and the gate with it, one prompt later.
 *
 * A daemon that answered `authenticated: false` never blocks — there is nothing
 * it could accept, and the modal had no door. */
export function gateOpen(api: AuthApi): boolean {
  if (api.needed() === false) return false;
  return api.isDenied();
}

/** The `Authorization` value this store would put on a request right now, or
 * null when it holds nothing. One definition, because a refusal has to be
 * compared against exactly what was sent. */
function currentHeader(): string | null {
  return basic ? `Basic ${basic}` : null;
}

/**
 * Record that the daemon said no, and let the shell know.
 *
 * `offered` is the credential the refusing request actually carried (`null` for
 * "sent none"). It matters because a refusal is a statement about *that*
 * credential: correct a wrong password and a poll already in flight still
 * carries the old one, and its late 401 used to reopen the gate the good
 * password had just closed — a page that would not unlock no matter what was
 * typed. A refusal of a credential this store no longer holds describes a dead
 * request, not this session, so it is dropped. Called with no argument (a
 * stream that cannot say what it sent), the refusal stands.
 *
 * `needed` is left alone either way: a refusal proves a credential was checked,
 * which is `true`; an ignored header (a listener with nothing armed) proves
 * nothing.
 */
export function noteUnauthorized(offered?: string | null) {
  if (offered !== undefined && offered !== currentHeader()) return;
  denied = true;
  // React learns through the subscription every other credential change uses,
  // so the gate stays a property of the store rather than of whichever component
  // happened to be listening below.
  notify();
  // The live stream needs the event too: it tears its own loop down instead of
  // retrying a handshake the daemon keeps refusing.
  window.dispatchEvent(new CustomEvent(UNAUTHORIZED));
}
