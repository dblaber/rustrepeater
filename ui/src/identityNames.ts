/**
 * The name rules the identity surfaces share: the /identities edit form and the
 * create-identity dialog (`components/CreateIdentityDialog.tsx`). One definition
 * so the two cannot disagree about what a peer would accept.
 *
 * MeshCore's banned characters and byte cap are firmware's `isValidName` (a
 * peer strips them on air, so a name the air would rewrite can never be
 * written at all); the Meshtastic maxima are the ones `Config::validate`
 * enforces.
 */

export const ADVERT_NAME_MAX = 31;
export const BANNED_CHARS = "[]\\:,?*";
export const LONG_NAME_MAX = 24;
export const SHORT_NAME_MAX = 4;

export const utf8 = (s: string) => new TextEncoder().encode(s).length;

export function advertNameProblem(name: string): string | null {
  const trimmed = name.trim();
  if (!trimmed) return "MeshCore adverts require a name";
  const banned = [...trimmed].filter((c) => BANNED_CHARS.includes(c));
  if (banned.length) return `MeshCore forbids ${banned.join(" ")} — peers strip these characters`;
  const bytes = utf8(trimmed);
  if (bytes > ADVERT_NAME_MAX) return `at most ${ADVERT_NAME_MAX} bytes (this is ${bytes})`;
  return null;
}

/** Each Meshtastic name on its own: a write moves one or the other, and the
 * other's state is the file's, not this form's to refuse. */
export function longNameProblem(long: string): string | null {
  const trimmed = long.trim();
  if (!trimmed) return "a long name is required";
  const bytes = utf8(trimmed);
  return bytes > LONG_NAME_MAX
    ? `long name: at most ${LONG_NAME_MAX} bytes (this is ${bytes})`
    : null;
}

export function shortNameProblem(short: string): string | null {
  const trimmed = short.trim();
  if (!trimmed) return "a short name is required";
  const bytes = utf8(trimmed);
  return bytes > SHORT_NAME_MAX
    ? `short name: at most ${SHORT_NAME_MAX} bytes (this is ${bytes})`
    : null;
}

/** The generate form's Meshtastic check. Both names are optional there — the
 * daemon falls back to `[device] name` and its first four bytes — so an empty
 * field is the default, not a problem; a filled one is still held to its
 * maximum, because the daemon would refuse it anyway. */
export function mtGenerateNameProblem(long: string, short: string): string | null {
  const l = long.trim();
  if (l) {
    const bytes = utf8(l);
    if (bytes > LONG_NAME_MAX) {
      return `long name: at most ${LONG_NAME_MAX} bytes (this is ${bytes})`;
    }
  }
  const s = short.trim();
  if (s) {
    const bytes = utf8(s);
    if (bytes > SHORT_NAME_MAX) {
      return `short name: at most ${SHORT_NAME_MAX} bytes (this is ${bytes})`;
    }
  }
  return null;
}