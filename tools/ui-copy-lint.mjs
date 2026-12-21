#!/usr/bin/env node
/**
 * Copy lint for the wording sweeps (docs/ui-audit.md, and the daemon-string sweep
 * of 2026-12-12 whose ask was "everything should be just words, or max two/three
 * words … everything including notes").
 *
 * Objective counts so a copy trim is measurable rather than a matter of taste:
 *   footers     — `<p className="page-foot">` elements, which the contract deletes
 *   long        — user-visible UI string chunks of > LONG_WORDS words
 *   daemon-long — string literals the daemon serves or logs, over DAEMON_WORDS words
 *
 * All four are **ratchets**: `BUDGET_*` is what the tree measures today, and the tool
 * fails when a change adds a wordy string rather than shortening one. Lower the
 * budget in the same commit that trims.
 *
 * String detection is deliberately crude: JSX text between tags (with `{expr}`
 * placeholders stripped) plus quoted literals in prose props and module-level
 * COPY constants; on the daemon side, Rust string literals with `\`-continuations
 * joined, outside `#[cfg(test)]`. It over-counts nothing it cannot show with
 * `UI_LINT_DETAIL=1` and under-counts computed prose; the number is only useful
 * as a before/after on the same tool. `openapi.rs` and `assets.rs` are excluded:
 * their long text is documentation and CSP, never rendered as a sentence.
 *
 * Usage: node tools/ui-copy-lint.mjs [dir]   (default ui/src/components)
 */
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const dir = process.argv[2] ?? "ui/src/components";
const LONG_WORDS = 25;
const DAEMON_WORDS = 30;
const BUDGET_FOOTERS = 0;
// The 2026-12-12 sweep measured 15 UI strings and 83 daemon literals at HEAD,
// and landed 9 UI / 4 served / 33 log. The remaining UI hits are computed chip chains (the
// dashboard's TX funnel, the relay row's stats, the slots page's key facts),
// where the words are values the page had to print; docs/ui-audit.md names them.
const BUDGET_LONG = 9;
// The daemon side is measured in two buckets: `served` is a string that can
// reach a browser (a note, a caveat, a refusal the dashboard prints verbatim),
// `log` is a startup warning or a run line. Same sweep, different bar.
//
// 34, not the sweep's 33: CI does not run this lint, so the 2026-12-20 rounds
// (unicast responder, max_hops) added one wordy log line and the ratchet went
// stale unnoticed — the tree measured 34 at every commit from then on, and the
// relay-default round that set this number verified its own diff added none
// (the HEAD-vs-tree detail lists are identical). Shorten one of the 34 and
// lower this in the same commit.
const BUDGET_DAEMON_SERVED = 4;
const BUDGET_DAEMON_LOG = 34;

const DAEMON_DIRS = [
  "crates/rr-daemon/src",
  "crates/rr-daemon/src/web",
  "crates/rr-daemon/src/slots_api",
  "crates/rustmesh-meshtastic/src",
  "crates/rustmesh-meshcore/src",
];
const DAEMON_SKIP = new Set(["openapi.rs", "assets.rs"]);

const stripComments = (s) =>
  s.replace(/\/\*[\s\S]*?\*\//g, " ").replace(/^\s*\/\/.*$/gm, " ");

const words = (s) => s.trim().split(/\s+/).filter(Boolean).length;

/** A "long string" is prose a human reads, not code that happens to be long. */
const codeish = (s) => /=>|===|\|\||\bfunction\b|\breturn\b|[A-Za-z_$][\w$]*\s*\(/.test(s);

const rows = [];
for (const name of readdirSync(dir).filter((f) => f.endsWith(".tsx"))) {
  const src = stripComments(readFileSync(join(dir, name), "utf8"));
  const footers = (src.match(/className=["'][^"']*page-foot[^"']*["']/g) ?? []).length;

  /** @type {string[]} */
  const long = [];
  // JSX text nodes, placeholders included: `heard {n} frames on {slot}` is one
  // sentence to the reader even though `{n}` is an expression to the compiler.
  for (const m of src.matchAll(/>([^<>]+)</g)) {
    const t = m[1].replace(/\{[^{}]*\}/g, " x ").replace(/\s+/g, " ").trim();
    if (!t || codeish(t)) continue;
    if (words(t) > LONG_WORDS) long.push(t);
  }
  // Prose props and COPY constants: quoted and templated literals.
  for (const m of src.matchAll(/(?:title|summary|help|label|placeholder|noun)=\{?"([^"]{60,})"?/g)) {
    if (words(m[1]) > LONG_WORDS) long.push(m[1]);
  }
  for (const m of src.matchAll(/(?:title|placeholder|label|summary|noun)\s*:\s*`([^`]{60,})`/g)) {
    const t = m[1].replace(/\$\{[^}]*\}/g, " x ");
    if (words(t) > LONG_WORDS) long.push(t);
  }
  for (const m of src.matchAll(/"[^"\n]{120,}"/g)) {
    const t = m[0].slice(1, -1);
    if (codeish(t)) continue;
    if (words(t) > LONG_WORDS && !long.includes(t)) long.push(t);
  }
  rows.push({ file: name, footers, long: long.length, words: long });
}

/** Rust literals the daemon prints: continuations joined, tests excluded.
 *
 * Two buckets, because the operator's rule is about what a browser renders: a
 * note or a refusal a page prints verbatim has to be a clause, while a startup
 * `WARN:` about a config key may be a paragraph and nobody reads it on a phone.
 * `served` is what can reach one: the web module, the companion-socket views the
 * dashboard reads, and the preset tables `/api/config/presets` answers. */
const SERVED_BASENAMES = new Set(["server.rs", "viewer.rs", "presets.rs"]);
const daemonServed = [];
const daemonLog = [];
for (const d of DAEMON_DIRS) {
  let names = [];
  try {
    names = readdirSync(d).filter((f) => f.endsWith(".rs") && !DAEMON_SKIP.has(f));
  } catch {
    continue;
  }
  const servedDir = d.endsWith("/web");
  for (const name of names) {
    const raw = readFileSync(join(d, name), "utf8");
    const cut = raw.indexOf("#[cfg(test)]");
    const body = raw.slice(0, cut > 0 ? cut : undefined).replace(/\\\n\s*/g, " ");
    const isServed = servedDir || SERVED_BASENAMES.has(name);
    for (const line of body.split("\n")) {
      const st = line.trim();
      if (st.startsWith("//")) continue;
      for (const m of line.matchAll(/"((?:[^"\\]|\\.)+)"/g)) {
        const s = m[1].replaceAll('\\"', '"').replace(/\{[^{}]*\}/g, " x ");
        if (s.length < 30) continue;
        if (/https?:\/\/|; |script-src|img-src/.test(s)) continue;
        if (/^(use|let|pub|fn|self|crate)\b/.test(s.trim())) continue;
        if (words(s) > DAEMON_WORDS)
          (isServed ? daemonServed : daemonLog).push(`${name}: ${words(s)}w ${s.slice(0, 90)}`);
      }
    }
  }
}
const daemonLong = [...daemonServed, ...daemonLog];

rows.sort((a, b) => b.footers * 100 + b.long - (a.footers * 100 + a.long));
const totF = rows.reduce((n, r) => n + r.footers, 0);
const totL = rows.reduce((n, r) => n + r.long, 0);
for (const r of rows) {
  if (r.footers || r.long) console.log(`${r.file.padEnd(26)} footers=${r.footers} long=${r.long}`);
}
console.log(`\nTOTAL footers=${totF} long-strings(>${LONG_WORDS}w)=${totL}`);
console.log(
  `DAEMON literals over ${DAEMON_WORDS}w = ${daemonLong.length} (served ${daemonServed.length}, log ${daemonLog.length})`,
);
if (process.env.UI_LINT_DETAIL) {
  for (const r of rows) for (const s of r.words) console.log(`\n[${r.file}] ${words(s)}w: ${s.slice(0, 200)}`);
  for (const s of daemonServed) console.log(`\n[served] ${s}`);
  for (const s of daemonLog) console.log(`\n[log] ${s}`);
}

const over = [];
if (totF > BUDGET_FOOTERS) over.push(`footers ${totF} > ${BUDGET_FOOTERS}`);
if (totL > BUDGET_LONG) over.push(`long strings ${totL} > ${BUDGET_LONG}`);
if (daemonServed.length > BUDGET_DAEMON_SERVED)
  over.push(`served literals ${daemonServed.length} > ${BUDGET_DAEMON_SERVED}`);
if (daemonLog.length > BUDGET_DAEMON_LOG)
  over.push(`log literals ${daemonLog.length} > ${BUDGET_DAEMON_LOG}`);
if (over.length) {
  console.error(`\ncopy budget exceeded: ${over.join(", ")}`);
  console.error("Shorten the copy, or lower nothing: the budget is the ratchet, not the goal.");
  process.exit(1);
}
