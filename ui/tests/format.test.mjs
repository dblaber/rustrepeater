import assert from "node:assert/strict";
import test from "node:test";

import { buildLine, shortHash, utcDateTime } from "../src/format.ts";

test("the build line shows seven-character hashes for both trees", () => {
  assert.equal(
    buildLine({
      version: "0.1.0",
      commit: "a67c7a3f0123456789abcdef0123456789abcdef01",
      libs: {
        name: "rustmesh",
        tag: "v0.1.0",
        commit: "4c3b8fc0123456789abcdef0123456789abcdef01",
      },
    }),
    "0.1.0 (a67c7a3) · rustmesh v0.1.0 (4c3b8fc)",
  );
});

test("hash shortening trims whitespace and leaves short stamps alone", () => {
  assert.equal(shortHash("  a67c7a3  "), "a67c7a3");
  assert.equal(shortHash("a67c7a3f0123456789abcdef0123456789abcdef01"), "a67c7a3");
  assert.equal(shortHash(""), null);
  assert.equal(shortHash(null), null);
});

test("unknown hashes do not leave empty clauses", () => {
  assert.equal(
    buildLine({
      version: "0.1.0",
      commit: null,
      libs: { name: "rustmesh", tag: "v0.1.0", commit: null },
    }),
    "0.1.0 · rustmesh v0.1.0",
  );
});

test("a workspace library keeps its version and drops a hash that would repeat the daemon's", () => {
  assert.equal(
    buildLine({
      version: "0.1.0",
      commit: "a67c7a3",
      libs: {
        name: "rustmesh",
        version: "0.1.0",
        source: "workspace",
        tag: null,
        commit: "a67c7a3",
      },
    }),
    "0.1.0 (a67c7a3) · rustmesh 0.1.0",
  );
});

test("the library clause leads with the version when there is no tag", () => {
  assert.equal(
    buildLine({
      version: "0.1.0",
      commit: "a67c7a3",
      libs: { name: "rustmesh", version: "0.1.0", source: "git", tag: null, commit: "4c3b8fc" },
    }),
    "0.1.0 (a67c7a3) · rustmesh 0.1.0 (4c3b8fc)",
  );
});

test("the build time renders from the daemon's epoch and never from a guess", () => {
  assert.equal(utcDateTime(1798020000), "2026-12-23 10:00:00 UTC");
  assert.equal(utcDateTime(null), null);
  assert.equal(utcDateTime(0), null);
});
