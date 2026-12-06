// No page stylesheet may carry a raw colour: a literal cannot follow the theme,
// and the light palette then has a hole exactly where a page was written by hand.
// The two allowed homes are `src/styles.css`'s `:root` / `[data-theme]` blocks
// (where a palette is defined) and TSX that hands Leaflet a literal because
// SVG attributes do not resolve `var()` — and that one reads its value from the
// computed property first, which the map's own comment records.
//
// `npm run build` runs `tsc -b && vite build`; this is the separate, cheap
// review step a change to a page sheet is expected to pass.
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const dirs = ["src/styles"];
const skip = new Set(["styles.css"]); // owns the palette, by definition
const pattern = /#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?)\(/g;

let bad = 0;
for (const dir of dirs) {
  for (const name of readdirSync(dir)) {
    if (skip.has(name) || !name.endsWith(".css")) continue;
    const text = readFileSync(join(dir, name), "utf8").split("\n");
    text.forEach((line, i) => {
      // A comment may name a colour to explain it; only a declaration counts.
      if (/^\s*(\/\/|\*|\/\*)/.test(line)) return;
      const hit = line.match(pattern);
      if (!hit) return;
      bad += Number(hit.length);
      console.error(`${dir}/${name}:${i + 1}: ${hit.join(", ")} — ${line.trim()}`);
    });
  }
}

if (bad > 0) {
  console.error(`\n${bad} raw colour literal(s). Use a token from styles.css.`);
  process.exit(1);
}
console.log("no raw colours outside the palette");
