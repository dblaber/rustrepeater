#!/usr/bin/env node
/**
 * Copy lint for the 2026-12-09 wording sweep (docs/ui-audit.md).
 *
 * Objective counts over `ui/src/components/*.tsx` so a copy trim is measurable
 * rather than a matter of taste:
 *   footers  — `<p className="page-foot">` elements, which the contract deletes
 *   long     — user-visible string chunks of > LONG_WORDS words (the same
 *              strings a reader has to finish before acting)
 *
 * String detection is deliberately crude: JSX text between tags plus quoted
 * literals in `title=`/`summary=`/`help=`/`label=` props and module-level COPY
 * constants. It over-counts comments never (they are stripped) and under-counts
 * computed prose; the number is only useful as a before/after on the same tool.
 *
 * Usage: node tools/ui-copy-lint.mjs [dir]   (default ui/src/components)
 */
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const dir = process.argv[2] ?? "ui/src/components";
const LONG_WORDS = 25;

const stripComments = (s) =>
  s.replace(/\/\*[\s\S]*?\*\//g, " ").replace(/^\s*\/\/.*$/gm, " ");

const words = (s) => s.trim().split(/\s+/).filter(Boolean).length;

const rows = [];
for (const name of readdirSync(dir).filter((f) => f.endsWith(".tsx"))) {
  const src = stripComments(readFileSync(join(dir, name), "utf8"));
  const footers = (src.match(/className=["'][^"']*page-foot[^"']*["']/g) ?? []).length;

  /** @type {string[]} */
  const long = [];
  // JSX text nodes: >...<
  for (const m of src.matchAll(/>([^<>{}]+)</g)) {
    const t = m[1].replace(/\s+/g, " ");
    if (words(t) > LONG_WORDS) long.push(t.trim());
  }
  // Prose props and COPY constants: quoted literals
  for (const m of src.matchAll(/(?:title|summary|help|label|placeholder)=\{?"([^"]{60,})"?/g)) {
    if (words(m[1]) > LONG_WORDS) long.push(m[1]);
  }
  for (const m of src.matchAll(/"[^"\n]{120,}"/g)) {
    const t = m[0].slice(1, -1);
    if (words(t) > LONG_WORDS && !long.includes(t)) long.push(t);
  }
  rows.push({ file: name, footers, long: long.length, words: long });
}

rows.sort((a, b) => b.footers * 100 + b.long - (a.footers * 100 + a.long));
const totF = rows.reduce((n, r) => n + r.footers, 0);
const totL = rows.reduce((n, r) => n + r.long, 0);
for (const r of rows) {
  if (r.footers || r.long) console.log(`${r.file.padEnd(26)} footers=${r.footers} long=${r.long}`);
}
console.log(`\nTOTAL footers=${totF} long-strings(>${LONG_WORDS}w)=${totL}`);
if (process.env.UI_LINT_DETAIL) {
  for (const r of rows) for (const s of r.words) console.log(`\n[${r.file}] ${words(s)}w: ${s.slice(0, 200)}`);
}
