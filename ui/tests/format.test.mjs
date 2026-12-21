import assert from "node:assert/strict";
import test from "node:test";

import { buildLine, shortHash } from "../src/format.ts";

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
